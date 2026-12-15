---------------------------- MODULE SealedSync ----------------------------
(*
 * Two replicas of one register. A's first item is durable locally before
 * delivery. A may receive the exact push receipt before pulling position 1.
 * B signs a future field b1, its terminal b2, and a backdated tail b3.
 * fork is a different digest at b2's stamp, signed over the same predecessor.
 * A verified removal pins (B, 2, b2). Signatures, links, head verification,
 * and opening historical epochs are symbolic inputs. Reader authentication
 * alone does not establish that all clients received the same sequence.
 *)
\* spec[verify crypto.sync.column-sealed]
\* spec[verify sync.sealed.companion-cutover]
EXTENDS Naturals, Sequences

CONSTANT Fault
VARIABLES stream, replica, ack, ads, cutoff, path
vars == <<stream, replica, ack, ads, cutoff, path>>

Clients == {"A", "P"}
Devices == Clients \cup {"B"}
Exact == <<"b1", "a", "b2", "b3">>
Alternatives == {Exact, <<"a", "b1", "b2", "b3">>,
                 <<"b1", "a", "fork">>, <<"b1", "b2", "b3">>}
Items(s) == {s[i] : i \in DOMAIN s}
BItems == {"b1", "b2", "fork", "b3"}
Invalid == {"unsigned", "foreign", "inactive", "unlisted", "legacy"}
CurrentHead == IF replica["A"].cut THEN 2 ELSE 1
Active(h) == IF h = 1 THEN Devices ELSE Clients

Init ==
    /\ stream \in [Clients -> Alternatives]
    /\ stream["A"] = Exact
    /\ (Fault = "witness" => stream["P"] = Exact)
    /\ replica = [c \in Clients |->
         [cursor |-> 0, stored |-> <<>>, staged |-> "", held |-> FALSE,
          released |-> FALSE, cut |-> FALSE]]
    /\ ack = ""
    /\ ads = [d \in Devices |-> 0]
    /\ cutoff = 0
    /\ path = 0

\* A witness monitor. No action reads its value to decide admission.
Observe(k, event) ==
    path' = IF Fault = "witness" /\ path = k /\ event THEN k+1 ELSE path

\* A staged item has no effect before its transaction commits. A lost
\* response permits replay. The signed identity includes its routing.
Offer(c, item) ==
    LET r == replica[c] IN
    /\ r.staged = ""
    /\ r.cursor < Len(stream[c])
    /\ item \in ({stream[c][r.cursor+1]} \cup Invalid)
    /\ (item # "unsigned" \/ Fault = "noSignature")
    /\ (item # "foreign" \/ Fault = "noScope")
    /\ (item # "inactive" \/ Fault = "noMember")
    /\ (item # "unlisted" \/ Fault = "noList")
    /\ (item # "legacy" \/ Fault = "bridge")
    /\ ~(r.cut /\ item = "fork")
    /\ replica' = [replica EXCEPT ![c].staged = item]
    /\ UNCHANGED <<stream, ack, ads, cutoff, path>>

Commit(c) ==
    LET r == replica[c]
        x == r.staged
        future == x = "b1" /\ ~r.released
    IN
    /\ x # ""
    /\ replica' = [replica EXCEPT
          ![c].cursor = @+1, ![c].stored = Append(@,x), ![c].staged = "",
          ![c].held = @ \/ (future /\ Fault # "publishHeld")]
    /\ ack' = IF c = "A" /\ x = "a" THEN "a" ELSE ack
    /\ IF x = "b1" THEN Observe(2, c = "A" /\ future)
                    ELSE Observe(5, c = "A" /\ x = "b2" /\ r.held)
    /\ UNCHANGED <<stream, ads, cutoff>>

Crash(c) ==
    LET r == replica[c] IN
    /\ r.staged # ""
    /\ replica' = [replica EXCEPT ![c].staged = "",
         ![c].cursor = IF Fault = "split" /\ r.staged = "b1" /\ ~r.released
                        THEN @+1 ELSE @]
    /\ Observe(1, c = "A" /\ r.staged = "b1")
    /\ UNCHANGED <<stream, ack, ads, cutoff>>

\* Acknowledging a push at position 2 must never skip the preceding item.
Receipt(digest) ==
    /\ ack = ""
    /\ digest = "a" \/ Fault = "wrongAck"
    /\ ack' = digest
    /\ replica' = [replica EXCEPT !["A"].cursor =
                       IF Fault = "ackAdvances" THEN 2 ELSE @]
    /\ Observe(0, replica["A"].cursor = 0)
    /\ UNCHANGED <<stream, ads, cutoff>>

Replay(c, digest) ==
    LET r == replica[c] IN
    /\ r.cursor > 0
    /\ r.staged = ""
    /\ (digest = "same" \/ (Fault = "rewrite" /\ c = "A" /\ r.cursor >= 3))
    /\ replica' = IF digest = "same" THEN replica
                  ELSE [replica EXCEPT ![c].stored[3] = digest]
    /\ Observe(3, c = "A" /\ r.held)
    /\ UNCHANGED <<stream, ack, ads, cutoff>>

\* The cap can reach b1 on an empty poll. A fresh receiver can reach the
\* same cap before seeing b1. Removal invalidates a stale staged page.
Poll(c) ==
    /\ ~replica[c].released
    /\ replica' = [replica EXCEPT ![c].released = TRUE,
                    ![c].held = IF Fault = "skipRelease" THEN @ ELSE FALSE]
    /\ Observe(6, c = "A" /\ replica[c].held)
    /\ UNCHANGED <<stream, ack, ads, cutoff>>

PinRemoval(c) ==
    /\ ~replica[c].cut
    /\ replica' = [replica EXCEPT ![c].cut = TRUE, ![c].staged = ""]
    /\ Observe(4, c = "A" /\ replica[c].cursor = 1 /\ replica[c].held)
    /\ UNCHANGED <<stream, ack, ads, cutoff>>

\* The local proposer's advertisements are signed for a specific head.
\* P can be idle even when the other devices have given their consent.
Advertise(d) ==
    /\ cutoff = 0 /\ d \in Active(CurrentHead) /\ ads[d] # CurrentHead
    /\ ads' = [ads EXCEPT ![d] = CurrentHead]
    /\ UNCHANGED <<stream, replica, ack, cutoff, path>>

Cutover ==
    /\ cutoff = 0
    /\ \A d \in Active(CurrentHead) :
          ads[d] = CurrentHead \/ (Fault = "skipIdle" /\ d = "P")
                        \/ (Fault = "oldHead" /\ ads[d] # 0)
    /\ cutoff' = CurrentHead
    /\ UNCHANGED <<stream, replica, ack, ads, path>>

Next ==
    \/ \E c \in Clients :
         \/ \E x \in BItems \cup {"a"} \cup Invalid : Offer(c,x)
         \/ Commit(c) \/ Crash(c) \/ Poll(c) \/ PinRemoval(c)
         \/ \E x \in {"same","fork"} : Replay(c,x)
    \/ \E d \in {"a", "other"} : Receipt(d)
    \/ \E d \in Devices : Advertise(d)
    \/ Cutover
Spec == Init /\ [][Next]_vars

\* The journal retains all candidates and computes visibility at the
\* current pin. A's own item is locally visible before its pull echo.
Stored(c) == Items(replica[c].stored)
Local(c) == IF c = "A" THEN {"a"} ELSE {}
Known(c) == Stored(c) \cup Local(c)
Visible(c) ==
    LET r == replica[c]
        seen == Stored(c)
        terminal == "b2" \in seen \/ Fault = "missingTerminal"
                    \/ (Fault = "counterOnly" /\ "fork" \in seen)
        mask == IF ~r.cut THEN {}
                ELSE IF ~terminal THEN BItems
                ELSE IF Fault = "backdate" THEN {} ELSE {"b3"}
    IN Known(c) \ (mask \cup (IF r.held THEN {"b1"} ELSE {}))

\* An independent replay of the served prefix, with no persisted hold bit.
Reference(c) ==
    LET r == replica[c]
        prefix == Items(SubSeq(stream[c],1,r.cursor))
        valid == IF ~r.cut THEN prefix
                 ELSE IF "b2" \in prefix THEN prefix \cap {"a", "b1", "b2"}
                 ELSE prefix \cap {"a"}
    IN Local(c) \cup {i \in valid : i # "b1" \/ r.released}

NoWatermarkSkip == \A c \in Clients : Len(replica[c].stored) = replica[c].cursor
ReceiptExact == ack \in {"", "a"}
ReplayStable == \A c \in Clients : replica[c].stored = SubSeq(stream[c],1,replica[c].cursor)
RelayCannotForge == \A c \in Clients : Stored(c) \cap {"unsigned", "foreign"} = {}
ValidAtStamp == \A c \in Clients : "inactive" \notin Stored(c)
NoUnlistedTables == \A c \in Clients : "unlisted" \notin Stored(c)
LegacyNeverGroup == \A c \in Clients : "legacy" \notin Stored(c)
CutoverConsented == cutoff = 0 \/ (\A d \in Active(cutoff) : ads[d] = cutoff)
RemovedExcluded == \A c \in Clients :
    (replica[c].cut /\ "b2" \notin Stored(c)) => Visible(c) \cap BItems = {}
NoBackdateAfterRemoval == \A c \in Clients : replica[c].cut => "b3" \notin Visible(c)
ClientRelayAgree == \A c \in Clients : Visible(c) = Reference(c)
SameView == /\ replica["A"].cut = replica["P"].cut
            /\ replica["A"].released = replica["P"].released
ConvergeWithHeld ==
    (SameView /\ Known("A") = Known("P"))
    => Visible("A") = Visible("P")

\* Counterexample and witness. Neither assertion belongs to the passing set.
EqualCursorEnough ==
    (SameView /\ replica["A"].cut /\ replica["A"].cursor = 3 /\ replica["P"].cursor = 3
     /\ stream["P"] = <<"b1","b2","b3">>) => Visible("A") = Visible("P")
NeverCompleted == ~(path = 7 /\ replica["A"].cursor = 4
                    /\ "b1" \in Visible("A") /\ cutoff = 2)
=============================================================================
