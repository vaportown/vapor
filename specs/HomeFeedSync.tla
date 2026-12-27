-------------------------- MODULE HomeFeedSync --------------------------
(*
 * Copyright 2026 XTE Industries LLC
 * SPDX-License-Identifier: FSL-1.1-MIT
 *
 * Multi-client home feed coalescing and client state sync, modeling:
 * - Daemon `Feed` (`crates/vapord/src/home/feed.rs`): pull-based `sent: Option<Home>`,
 *   coalesced slow-reader updates via `watch::Receiver`, `HomeEvent::All` first per
 *   connection and `HomeEvent::Change` with consecutive `version` numbers thereafter,
 *   and `FORMAT` check returning HTTP 426 (`UPGRADE_REQUIRED`) on mismatch.
 * - Daemon `Lines` + `Looks` (`crates/vapord/src/home/live.rs`, `recent.rs`): viewport
 *   `look` revision counter (`View.count`) resetting `Line::sent = None` for visible
 *   rows so coalesced looks (`{a} -> {} -> {a}`) still re-send live lines dropped by
 *   the screen.
 * - Client `HomeFeedWatcher` + `HomeFeedStream` (`DaemonClient.swift`) and TUI screen
 *   (`crates/vapor-home/src/screen.rs`): per-connection `receivedSnapshot` guard so a
 *   delta from a new connection or across a sequence gap is never applied to retained
 *   state, malformed or gapped frames force reconnect, and format mismatch is never
 *   silently treated as a healthy connected feed.
 *
 * `Flaw` selects the protocol rule to break in negative-control configurations:
 * - "none": faithful model; all safety and liveness properties hold.
 * - "staleDelta": client checks only cross-connection `hasSnapshot` and omits the
 *   per-connection `receivedSnapshot` guard on reconnect.
 * - "seqGap": client accepts a `Change` whose version skips ahead of `clientVer + 1`.
 * - "droppedLook": `Lines::look` ignores `View.count` and keeps prior `sent` values
 *   when two viewport changes coalesce back to the same visible row.
 * - "silentMismatch": format check is skipped, allowing a client on an incompatible
 *   format to stay connected.
 * - "lostCoalesce": a daemon state mutation arriving while the reader still holds an
 *   unconsumed frame fails to keep `feedWake` set, losing the coalesced update.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    Rows,           \* Finite set of session rows (e.g., {"a"})
    MaxState,       \* Upper bound on daemon Home state revisions
    MaxLive,        \* Upper bound on live-line revisions per row
    MaxLooks,       \* Upper bound on voluntary viewport changes
    MaxConns,       \* Upper bound on accepted feed connections
    Flaw            \* "none" | "staleDelta" | "seqGap" | "droppedLook" | "silentMismatch" | "lostCoalesce"

ClientFormat == 1
Formats == {1, 2}
Statuses == {"connecting", "connected", "offline", "format_mismatch"}
MaxRev == MaxLooks + 1
MaxVer == 1 + MaxState + Cardinality(Rows) * MaxLive + MaxRev + 2

VARIABLES
    daemonState,    \* Current authoritative daemon Home state (0..MaxState)
    daemonLive,     \* [Rows -> 0..MaxLive], current live line per row
    daemonFormat,   \* Current daemon wire FORMAT (1 or 2)
    healthy,        \* TRUE when link and peer are free of injected faults
    connId,         \* Monotonic connection counter (0..MaxConns)
    connected,      \* TRUE while an HTTP NDJSON stream is open
    feedSent,       \* "none" or last Home state sent on this connection
    feedVer,        \* Last HomeEvent version sent on this connection
    feedWake,       \* TRUE when a Home mutation awaits the next Feed read
    lookView,       \* Latest viewport in daemon's watch channel
    lookRev,        \* View.count in daemon's watch channel
    linesLookRev,   \* Lines::look last processed View.count
    linesSent,      \* [Rows -> (0..MaxLive) \cup {"none"}], Line::sent per row
    wire,           \* Bounded sequence of in-flight NDJSON frames (Len <= 1)
    clientStatus,   \* One of Statuses
    clientHasSnap,  \* Retained across disconnects (HomeFeedState.hasSnapshot)
    clientConnSnap, \* Per-connection guard (HomeFeedStream.receivedSnapshot)
    snapConn,       \* Connection id that delivered the client's last All snapshot
    clientVer,      \* Last applied HomeEvent version on the client
    clientHome,     \* Client's applied Home state
    clientView,     \* Rows currently visible in the client's viewport
    clientLive,     \* [Rows -> 0..MaxLive], client's displayed live lines
    lookSteps,      \* Count of voluntary viewport changes so far
    needResendLook, \* TRUE after reconnect until client re-sends its viewport Look
    appliedBadDelta \* Witness set TRUE if a delta applied without snapshot or across a gap

vars == <<
    daemonState, daemonLive, daemonFormat, healthy,
    connId, connected, feedSent, feedVer, feedWake,
    lookView, lookRev, linesLookRev, linesSent, wire,
    clientStatus, clientHasSnap, clientConnSnap, snapConn,
    clientVer, clientHome, clientView, clientLive,
    lookSteps, needResendLook, appliedBadDelta
>>

NoVal == -1
NoLinesSent == [r \in Rows |-> NoVal]
KeepLive == [r \in Rows |-> NoVal]
ZeroLive == [r \in Rows |-> 0]

LiveDiffers ==
    \E r \in lookView : linesSent[r] # daemonLive[r]

Init ==
    /\ daemonState = 0
    /\ daemonLive = [r \in Rows |-> 1]
    /\ daemonFormat = ClientFormat
    /\ healthy = TRUE
    /\ connId = 0
    /\ connected = FALSE
    /\ feedSent = NoVal
    /\ feedVer = 0
    /\ feedWake = FALSE
    /\ lookView = {}
    /\ lookRev = 0
    /\ linesLookRev = 0
    /\ linesSent = NoLinesSent
    /\ wire = <<>>
    /\ clientStatus = "connecting"
    /\ clientHasSnap = FALSE
    /\ clientConnSnap = FALSE
    /\ snapConn = 0
    /\ clientVer = 0
    /\ clientHome = 0
    /\ clientView = Rows
    /\ clientLive = ZeroLive
    /\ lookSteps = 0
    /\ needResendLook = TRUE
    /\ appliedBadDelta = FALSE

\* Daemon authoritative Home state changes (calls `home::touch`).
\* Multiple mutations before the reader drains `wire` coalesce into one wake.
DaemonMutate ==
    /\ daemonState < MaxState
    /\ daemonState' = daemonState + 1
    /\ feedWake' = IF Flaw = "lostCoalesce" /\ Len(wire) > 0
                   THEN feedWake
                   ELSE TRUE
    /\ UNCHANGED <<
        daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer,
        lookView, lookRev, linesLookRev, linesSent, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* A visible session's live line changes on the daemon (from transcript or sight).
LiveChange(r) ==
    /\ r \in Rows
    /\ daemonLive[r] < MaxLive
    /\ daemonLive' = [daemonLive EXCEPT ![r] = @ + 1]
    /\ UNCHANGED <<
        daemonState, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Daemon upgrades or rolls back its wire FORMAT. Switching format restarts active feeds.
ToggleFormat ==
    /\ connId < MaxConns
    /\ daemonFormat' = IF daemonFormat = 1 THEN 2 ELSE 1
    /\ IF connected
       THEN /\ connected' = FALSE
            /\ wire' = <<>>
            /\ clientStatus' = "offline"
            /\ clientConnSnap' = FALSE
       ELSE UNCHANGED <<connected, wire, clientStatus, clientConnSnap>>
    /\ UNCHANGED <<
        daemonState, daemonLive, healthy,
        connId, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent,
        clientHasSnap, snapConn, clientVer, clientHome,
        clientView, clientLive, lookSteps, needResendLook, appliedBadDelta
       >>

\* Network / peer fault toggle. Only fault-free epochs satisfy `<>[](healthy /\ ...)`.
ToggleHealth ==
    /\ healthy' = ~healthy
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat,
        connId, connected, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Client opens `GET /v1/home/feed?format=ClientFormat`.
\* On HTTP 426 (`daemonFormat # ClientFormat`), a faithful server rejects the stream
\* and the client reports `format_mismatch` without marking itself connected.
OpenFeed ==
    /\ ~connected
    /\ connId < MaxConns
    /\ IF daemonFormat # ClientFormat /\ Flaw # "silentMismatch"
       THEN /\ clientStatus' = "format_mismatch"
            /\ clientConnSnap' = FALSE
            /\ clientHasSnap' = FALSE
            /\ snapConn' = 0
            /\ clientVer' = 0
            /\ clientHome' = 0
            /\ clientLive' = ZeroLive
            /\ UNCHANGED <<
                connId, connected, feedSent, feedVer, feedWake,
                lookView, lookRev, linesLookRev, linesSent, wire,
                needResendLook
               >>
       ELSE /\ connId' = connId + 1
            /\ connected' = TRUE
            /\ feedSent' = NoVal
            /\ feedVer' = 0
            /\ feedWake' = FALSE
            /\ lookView' = {}
            /\ lookRev' = 0
            /\ linesLookRev' = 0
            /\ linesSent' = NoLinesSent
            /\ wire' = <<>>
            /\ clientStatus' = IF daemonFormat # ClientFormat /\ Flaw = "silentMismatch"
                               THEN "connected"
                               ELSE "connecting"
            /\ clientConnSnap' = FALSE
            /\ needResendLook' = (clientView # {})
            /\ UNCHANGED <<clientHasSnap, snapConn, clientVer, clientHome, clientLive>>
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        clientView, lookSteps, appliedBadDelta
       >>

\* Connection drops abruptly while unhealthy; client retains last good HomeFeedState
\* but clears its per-connection `receivedSnapshot` guard.
Disconnect ==
    /\ connected
    /\ ~healthy
    /\ connId < MaxConns
    /\ connected' = FALSE
    /\ wire' = <<>>
    /\ clientStatus' = "offline"
    /\ clientConnSnap' = FALSE
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent,
        clientHasSnap, snapConn, clientVer, clientHome,
        clientView, clientLive, lookSteps, needResendLook, appliedBadDelta
       >>

\* Client changes which rows are in view (`HomeRequest::Look`).
\* Just like `Screen::send_look`, rows leaving view drop their live lines locally.
\* The daemon's `Looks::update` writes to the watch channel and bumps `View.count`.
ClientLook(newView) ==
    /\ connected
    /\ clientConnSnap
    /\ ~needResendLook
    /\ lookSteps < MaxLooks
    /\ newView \in SUBSET Rows
    /\ newView # clientView
    /\ clientView' = newView
    /\ clientLive' = [r \in Rows |-> IF r \in newView THEN clientLive[r] ELSE 0]
    /\ lookView' = newView
    /\ lookRev' = lookRev + 1
    /\ lookSteps' = lookSteps + 1
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        linesLookRev, linesSent, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, needResendLook, appliedBadDelta
       >>

\* After receiving `HomeEvent::All` on a new connection, the client re-sends its
\* current viewport so the fresh daemon `Feed` learns which rows are visible.
ResendLook ==
    /\ connected
    /\ clientConnSnap
    /\ needResendLook
    /\ lookView' = clientView
    /\ lookRev' = lookRev + 1
    /\ needResendLook' = FALSE
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        linesLookRev, linesSent, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, appliedBadDelta
       >>

\* Daemon `Eyes::due` observes a changed `View.count` and calls `Lines::look(&view)`.
\* Faithful implementation resets `sent = None` for every visible row so coalesced
\* looks (`{a} -> {} -> {a}`) always re-transmit dropped live lines.
ApplyLook ==
    /\ connected
    /\ linesLookRev # lookRev
    /\ linesLookRev' = lookRev
    /\ linesSent' = IF Flaw = "droppedLook"
                    THEN [r \in Rows |-> IF r \in lookView THEN linesSent[r] ELSE NoVal]
                    ELSE NoLinesSent
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        lookView, lookRev, wire,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Daemon `Feed::next` emits the initial `HomeEvent::All` snapshot on a new feed.
DaemonEmitAll ==
    /\ connected
    /\ Len(wire) = 0
    /\ feedSent = NoVal
    /\ feedVer < MaxVer
    /\ LET nextVer == feedVer + 1
           livePayload == [r \in Rows |-> IF r \in lookView THEN daemonLive[r] ELSE NoVal]
       IN /\ feedSent' = daemonState
          /\ feedVer' = nextVer
          /\ feedWake' = FALSE
          /\ linesSent' = [r \in Rows |-> IF r \in lookView THEN daemonLive[r] ELSE NoVal]
          /\ wire' = Append(wire, [kind |-> "all", ver |-> nextVer,
                                   home |-> daemonState, live |-> livePayload,
                                   conn |-> connId])
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, lookView, lookRev, linesLookRev,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Daemon `Feed::next` emits a coalesced `HomeEvent::Change` (or a midstream
\* `HomeEvent::All` when a chapter is withdrawn) when the wake channel saw a Home
\* mutation or visible live lines differ.
DaemonEmitChange ==
    /\ connected
    /\ Len(wire) = 0
    /\ feedSent # NoVal
    /\ linesLookRev = lookRev
    /\ (feedWake \/ LiveDiffers)
    /\ feedVer < MaxVer
    /\ IF feedSent = daemonState /\ ~LiveDiffers
       THEN /\ feedWake' = FALSE
            /\ UNCHANGED <<feedSent, feedVer, linesSent, wire>>
       ELSE \E kind \in (IF feedWake /\ feedSent # daemonState THEN {"change", "all"} ELSE {"change"}) :
            LET nextVer == feedVer + 1
                homeDiff == IF kind = "all" THEN daemonState
                            ELSE IF feedWake /\ feedSent # daemonState THEN daemonState
                            ELSE NoVal
                livePayload ==
                    IF kind = "all"
                    THEN [r \in Rows |-> IF r \in lookView THEN daemonLive[r] ELSE NoVal]
                    ELSE [r \in Rows |->
                        IF r \in lookView /\ linesSent[r] # daemonLive[r]
                        THEN daemonLive[r]
                        ELSE NoVal]
            IN /\ feedSent' = IF homeDiff = NoVal THEN feedSent ELSE daemonState
               /\ feedVer' = nextVer
               /\ feedWake' = FALSE
               /\ linesSent' = [r \in Rows |->
                    IF r \in lookView THEN daemonLive[r] ELSE linesSent[r]]
               /\ wire' = Append(wire, [kind |-> kind, ver |-> nextVer,
                                        home |-> homeDiff, live |-> livePayload,
                                        conn |-> connId])
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, lookView, lookRev, linesLookRev,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Fault: while unhealthy, a newly opened connection delivers a delta matching
\* `clientVer + 1` BEFORE any `All` snapshot (as in `testReconnectCannotApplyADelta...`).
InjectStaleFirstDelta ==
    /\ connected
    /\ ~healthy
    /\ connId < MaxConns
    /\ Len(wire) = 0
    /\ feedSent = NoVal
    /\ clientHasSnap
    /\ clientVer < MaxVer
    /\ wire' = Append(wire, [kind |-> "change", ver |-> clientVer + 1,
                             home |-> daemonState, live |-> KeepLive,
                             conn |-> connId])
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Fault: while unhealthy, an in-flight frame is corrupted (malformed NDJSON) or
\* skips a sequence version (out-of-order / missing frame).
CorruptOrGapWire ==
    /\ connected
    /\ ~healthy
    /\ connId < MaxConns
    /\ Len(wire) = 1
    /\ wire[1].kind # "corrupt"
    /\ \E mode \in {"corrupt", "gap"} :
        IF mode = "corrupt"
        THEN wire' = <<[wire[1] EXCEPT !.kind = "corrupt"]>>
        ELSE /\ wire[1].kind = "change"
             /\ wire[1].ver + 1 <= MaxVer
             /\ wire' = <<[wire[1] EXCEPT !.ver = @ + 1]>>
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, connected, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent,
        clientStatus, clientHasSnap, clientConnSnap, snapConn,
        clientVer, clientHome, clientView, clientLive,
        lookSteps, needResendLook, appliedBadDelta
       >>

\* Client reads and processes the head frame from `wire` (`HomeFeedStream::receive`).
ClientReceive ==
    /\ connected
    /\ Len(wire) > 0
    /\ LET f == Head(wire)
           rest == Tail(wire)
       IN
       IF f.kind = "corrupt"
       THEN \* Malformed frame forces immediate reconnect; last good state stays intact.
            /\ connected' = FALSE
            /\ wire' = <<>>
            /\ clientStatus' = "offline"
            /\ clientConnSnap' = FALSE
            /\ UNCHANGED <<clientHasSnap, snapConn, clientVer, clientHome, clientLive, appliedBadDelta>>
       ELSE IF f.kind = "all"
       THEN /\ wire' = rest
            /\ clientStatus' = "connected"
            /\ clientHasSnap' = TRUE
            /\ clientConnSnap' = TRUE
            /\ snapConn' = f.conn
            /\ clientVer' = f.ver
            /\ clientHome' = f.home
            /\ clientLive' = [r \in Rows |->
                IF r \in clientView /\ f.live[r] # NoVal THEN f.live[r] ELSE 0]
            /\ UNCHANGED <<connected, appliedBadDelta>>
       ELSE \* f.kind = "change"
            LET canApply ==
                IF Flaw = "staleDelta"
                THEN clientHasSnap /\ f.ver = clientVer + 1
                ELSE IF Flaw = "seqGap"
                THEN clientConnSnap /\ f.ver >= clientVer + 1
                ELSE clientConnSnap /\ f.ver = clientVer + 1
            IN
            IF canApply
            THEN /\ wire' = rest
                 /\ clientStatus' = "connected"
                 /\ clientVer' = f.ver
                 /\ clientHome' = IF f.home = NoVal THEN clientHome ELSE f.home
                 /\ clientLive' = [r \in Rows |->
                      IF r \in clientView /\ f.live[r] # NoVal
                      THEN f.live[r]
                      ELSE clientLive[r]]
                 /\ appliedBadDelta' = (appliedBadDelta \/ ~clientConnSnap
                                        \/ snapConn # connId \/ f.ver # clientVer + 1)
                 /\ UNCHANGED <<connected, clientHasSnap, clientConnSnap, snapConn>>
            ELSE \* Rejected stale or gapped delta: preserve last good state and force reconnect.
                 /\ connected' = FALSE
                 /\ wire' = <<>>
                 /\ clientStatus' = "offline"
                 /\ clientConnSnap' = FALSE
                 /\ UNCHANGED <<clientHasSnap, snapConn, clientVer, clientHome, clientLive, appliedBadDelta>>
    /\ UNCHANGED <<
        daemonState, daemonLive, daemonFormat, healthy,
        connId, feedSent, feedVer, feedWake,
        lookView, lookRev, linesLookRev, linesSent,
        clientView, lookSteps, needResendLook
       >>

Next ==
    \/ DaemonMutate
    \/ \E r \in Rows : LiveChange(r)
    \/ ToggleFormat
    \/ ToggleHealth
    \/ OpenFeed
    \/ Disconnect
    \/ \E v \in SUBSET Rows : ClientLook(v)
    \/ ResendLook
    \/ ApplyLook
    \/ DaemonEmitAll
    \/ DaemonEmitChange
    \/ InjectStaleFirstDelta
    \/ CorruptOrGapWire
    \/ ClientReceive

Spec ==
    /\ Init
    /\ [][Next]_vars
    /\ WF_vars(OpenFeed)
    /\ WF_vars(ResendLook)
    /\ WF_vars(ApplyLook)
    /\ WF_vars(DaemonEmitAll)
    /\ WF_vars(DaemonEmitChange)
    /\ WF_vars(ClientReceive)

\* ---- Invariants ----

TypeOK ==
    /\ daemonState \in 0..MaxState
    /\ daemonLive \in [Rows -> 0..MaxLive]
    /\ daemonFormat \in Formats
    /\ healthy \in BOOLEAN
    /\ connId \in 0..MaxConns
    /\ connected \in BOOLEAN
    /\ feedSent \in NoVal..MaxState
    /\ feedVer \in 0..MaxVer
    /\ feedWake \in BOOLEAN
    /\ lookView \subseteq Rows
    /\ lookRev \in 0..MaxRev
    /\ linesLookRev \in 0..MaxRev
    /\ linesSent \in [Rows -> NoVal..MaxLive]
    /\ Len(wire) <= 1
    /\ clientStatus \in Statuses
    /\ clientHasSnap \in BOOLEAN
    /\ clientConnSnap \in BOOLEAN
    /\ snapConn \in 0..MaxConns
    /\ clientVer \in 0..MaxVer
    /\ clientHome \in 0..MaxState
    /\ clientView \subseteq Rows
    /\ clientLive \in [Rows -> 0..MaxLive]
    /\ lookSteps \in 0..MaxLooks
    /\ needResendLook \in BOOLEAN
    /\ appliedBadDelta \in BOOLEAN

\* 1. No client ever applies a delta from a preceding connection or across a sequence gap
\* without first receiving an initial All snapshot on the active connection.
SnapshotBeforeDelta ==
    /\ ~appliedBadDelta
    /\ (clientStatus = "connected" /\ daemonFormat = ClientFormat) =>
        (clientConnSnap /\ snapConn = connId /\ clientHasSnap)

\* 2. A format mismatch (HTTP 426 UPGRADE_REQUIRED) never leaves a client connected
\* or silently accepting data from an incompatible wire format.
FormatMismatchSafe ==
    /\ (daemonFormat # ClientFormat) => (~connected /\ clientStatus # "connected")
    /\ (clientStatus = "connected") => (daemonFormat = ClientFormat)
    /\ (clientStatus = "format_mismatch") => (~clientHasSnap /\ clientLive = ZeroLive)

\* 3. Every Home state mutation on an open feed is accounted for by either matching
\* `feedSent`, a pending `feedWake`, or an initial snapshot still awaiting emission.
WakeAccountedFor ==
    (~connected \/ feedSent = NoVal \/ feedSent = daemonState \/ feedWake)

\* 4. When the connection stays healthy and format matches, fair reads and looks bring
\* the client's Home snapshot and visible live lines to exact equivalence with the daemon,
\* even after slow-reader coalescing and coalesced viewport looks.
EventualStateEquivalence ==
    (<>[](healthy /\ daemonFormat = ClientFormat)) =>
        <>[]( /\ clientStatus = "connected"
              /\ clientHome = daemonState
              /\ \A r \in clientView : clientLive[r] = daemonLive[r] )

=============================================================================
