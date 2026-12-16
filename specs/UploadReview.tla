--------------------------- MODULE UploadReview ----------------------------
(*
 * The desktop upload review: which queued edits a store may hand to the
 * transport, and which it must keep local.
 *
 * Records "a" and "b" belong to the sessions category and "c" to the forum
 * category. Each record has at most one queued edit. A new edit replaces it
 * under a new sequence, so a replacement carries the whole record. An edit
 * is identified by its record, sequence, and version. A repair changes the
 * version in place. A reused sequence puts another edit under a sequence
 * that was issued before.
 *
 * A preview ID binds the sequence high-water at the preview, the pinned
 * identity, the grant generation, the cutover state, and the repair
 * counter. The model keeps one ID, as the person holds it, across restarts.
 * A choice made with it is accepted when edits were queued after the
 * preview and when previewed edits left the queue. It is refused when a
 * previewed edit was repaired, a previewed sequence was reused, or the
 * identity, generation, or cutover state differs.
 *
 * An accepted choice sets the sequence ceiling to the high-water of the
 * preview. The queued set governs edits at or below it. The future set
 * governs the rest. Every record queued in a category chosen for future
 * and not for queued is held until the next decision.
 *
 * With "child" in Acts, record "b" is a child of record "a": a reply, an
 * answer, or a facet whose source is "a". A hold on the parent record holds
 * the child. A child also waits while the parent's own queued edit is not
 * chosen for the child's category: the queued set decides when the parent's
 * sequence is at or below the ceiling, and the future set decides otherwise.
 * A choice that holds a child holds its parent record too.
 *
 * A store that never adopted review sends its whole queue. Adoption is one
 * way. A moved or replaced database file authorizes nothing until restart.
 * The reopened store keeps its durable state here: another file at the same
 * path is another store, with its own choices, and outside this model.
 *
 * The helper rechecks at entry to each network operation. The send
 * transition is that handoff, not arrival at the service. A response can
 * arrive after a pause. Restart discards volatile state only.
 *
 * Acts names the optional parts a configuration turns on: "open" starts
 * the store before it adopted review, "unpinned" starts it with no pinned
 * identity, "child" makes record "b" a child of record "a", and "repair",
 * "reuse", "defer", "identity", "cut", and "move" enable the action of that
 * name. Fault names the one rule a weakened configuration leaves out.
 *
 * `want` and `violation` are history variables. `want` records what the
 * person approved, taken from the preview they looked at and not from the
 * queue at the time of the choice. The ready index is a scheduling aid and
 * is left out, except that the "retry" fault treats it as authority.
 *)
\* spec[verify sync.sealed.companion-cutover]
EXTENDS Naturals

CONSTANTS Fault, Acts, Recs, MaxSeq, MaxGen
VARIABLES row, ver, high, deferred, forced,
          adopted, grant, skip, seen,
          idn, cut, moved,
          preview, staged, progress,
          want, violation
queue == <<row, ver, high, deferred, forced>>
review == <<adopted, grant, skip, seen>>
world == <<idn, cut, moved>>
helper == <<staged, progress>>
vars == <<queue, review, world, preview, helper, want, violation>>

On(a) == a \in Acts
Cats == {"sessions", "forum"}
CatOf(r) == IF r = "c" THEN "forum" ELSE "sessions"
\* The source of a record: its parent for a child, and itself otherwise.
Src(r) == IF On("child") /\ r = "b" THEN "a" ELSE r
ASSUME On("child") => {"a", "b"} \subseteq Recs
Seqs == 1..MaxSeq
MaxChanges == 1

NoGrant == [gen |-> 0, binding |-> "none", through |-> 0, queued |-> {},
            future |-> {}, changes |-> 0]
NoPlan == [mode |-> "none", gen |-> 0, idn |-> "none", rec |-> "none",
           seq |-> 0, ver |-> 0]
NoWant == [live |-> FALSE, idn |-> "none", through |-> 0, ok |-> {},
           future |-> {}, declined |-> {}]
Token(t) == [through |-> t, idn |-> idn, gen |-> grant.gen, cut |-> cut,
             changes |-> grant.changes]
NoPreview == [live |-> FALSE,
              tok |-> [through |-> 0, idn |-> "none", gen |-> 0,
                       cut |-> FALSE, changes |-> 0],
              rows |-> [r \in Recs |-> <<0, 0>>]]

\* Bounds. A change of identity, the cutover, and a moved file matter to a
\* handoff or a choice that is pending, so each happens only then. Past the
\* cutover or a moved file nothing leaves, and the model follows only what
\* was pending. Past a change of identity it also follows a new review of
\* the queue as it stands.
Live == ~cut /\ ~moved
Calm == Live /\ idn # "B"
Pending == progress \in {"put", "post"} \/ preview.live

Init ==
    /\ row = [r \in Recs |-> 0]
    /\ ver = [r \in Recs |-> 0]
    /\ high = 0
    /\ deferred = {}
    /\ forced = {}
    /\ adopted = ~On("open")
    /\ grant = NoGrant
    /\ skip = {}
    /\ seen = 0
    /\ idn = IF On("unpinned") THEN "none" ELSE "A"
    /\ cut = FALSE
    /\ moved = FALSE
    /\ preview = NoPreview
    /\ staged = NoPlan
    /\ progress = "idle"
    /\ want = NoWant
    /\ violation = "none"

(* The queue. *)

\* A new edit takes the next sequence and replaces the queued edit of its
\* record. Flags of the replaced edit go with it.
Edit(r) ==
    /\ Calm /\ high < MaxSeq
    /\ high' = high + 1
    /\ row' = [row EXCEPT ![r] = high + 1]
    /\ ver' = [ver EXCEPT ![r] = 0]
    /\ deferred' = deferred \ {r}
    /\ forced' = forced \ {r}
    /\ UNCHANGED <<review, world, preview, helper, want, violation>>

\* A repair at or below the highest previewed sequence invalidates every
\* preview ID. A repair at or below the ceiling holds the record.
Repair(r) ==
    /\ Calm /\ On("repair")
    /\ row[r] # 0 /\ ver[r] = 0 /\ grant.changes < MaxChanges
    /\ ver' = [ver EXCEPT ![r] = 1]
    /\ grant' = IF adopted /\ row[r] <= seen /\ Fault # "repair"
                THEN [grant EXCEPT !.changes = @ + 1] ELSE grant
    /\ skip' = IF adopted /\ row[r] <= grant.through /\ Fault # "rehold"
               THEN skip \cup {r} ELSE skip
    /\ UNCHANGED <<row, high, deferred, forced, adopted, seen, world,
                   preview, helper, want, violation>>

\* An edit appears under a sequence that was issued before.
Reuse(r, s) ==
    /\ Calm /\ On("reuse")
    /\ row[r] = 0 /\ s <= high /\ grant.changes < MaxChanges
    /\ \A o \in Recs: row[o] # s
    /\ row' = [row EXCEPT ![r] = s]
    /\ ver' = [ver EXCEPT ![r] = 0]
    /\ grant' = IF adopted /\ s <= seen /\ Fault # "reuse"
                THEN [grant EXCEPT !.changes = @ + 1] ELSE grant
    /\ skip' = IF adopted /\ s <= grant.through THEN skip \cup {r} ELSE skip
    /\ UNCHANGED <<high, deferred, forced, adopted, seen, world, preview,
                   helper, want, violation>>

\* One sync loop sets an edit aside after its exchange ends. An unreviewed
\* handoff does not read the queue again, so it relies on that order.
Defer(r) ==
    /\ Calm /\ On("defer")
    /\ row[r] # 0 /\ r \notin deferred
    /\ ~(staged.mode = "open" /\ staged.rec = r /\ progress \in {"put", "post"})
    /\ deferred' = deferred \cup {r}
    /\ UNCHANGED <<row, ver, high, forced, review, world, preview, helper,
                   want, violation>>

Retry(r) ==
    /\ Calm /\ r \in deferred
    /\ deferred' = deferred \ {r}
    /\ forced' = IF Fault = "retry" THEN forced \cup {r} ELSE forced
    /\ UNCHANGED <<row, ver, high, review, world, preview, helper, want,
                   violation>>

(* The review. *)

Adopt ==
    /\ Calm /\ ~adopted
    /\ adopted' = TRUE
    /\ UNCHANGED <<queue, grant, skip, seen, world, preview, helper, want,
                   violation>>

ReadPreview ==
    /\ Live /\ adopted
    /\ preview' = [live |-> TRUE, tok |-> Token(high),
                   rows |-> [r \in Recs |-> <<row[r], ver[r]>>]]
    /\ seen' = high
    /\ UNCHANGED <<queue, adopted, grant, skip, world, helper, want,
                   violation>>

InSet(c, set) == IF Fault = "category" THEN set # {} ELSE c \in set

Decide(q, f) ==
    LET tok == preview.tok
        fresh == tok = Token(tok.through)
        through == IF Fault = "through" THEN high ELSE tok.through
        held == {r \in Recs: /\ row[r] # 0
                             /\ CatOf(r) \in f \ q
                             /\ (Fault = "holdseen" => row[r] <= through)}
    IN
    /\ adopted /\ ~moved /\ preview.live /\ grant.gen < MaxGen
    /\ (Fault = "stale" \/ fresh)
    /\ (q \cup f = {} \/ (~cut /\ idn # "none"))
    /\ grant' = [gen |-> grant.gen + 1, binding |-> idn, through |-> through,
                 queued |-> q, future |-> f, changes |-> 0]
    /\ skip' = IF Fault = "skip" THEN {} ELSE held \cup {Src(r): r \in held}
    /\ forced' = {}
    /\ want' = [live |-> TRUE, idn |-> tok.idn, through |-> tok.through,
                ok |-> {<<r, preview.rows[r][1], preview.rows[r][2]>>:
                        r \in {x \in Recs: /\ preview.rows[x][1] # 0
                                           /\ CatOf(x) \in q}},
                future |-> f,
                declined |-> {r \in Recs: /\ preview.rows[r][1] # 0
                                          /\ row[r] # 0
                                          /\ CatOf(r) \notin q}]
    /\ violation' = IF fresh THEN violation ELSE "stale"
    /\ preview' = NoPreview
    /\ UNCHANGED <<row, ver, high, deferred, adopted, seen, world, helper>>

\* Withdrawal needs no preview and adopts review.
Pause ==
    /\ Calm /\ grant.gen < MaxGen
    /\ adopted' = (Fault # "unadopt")
    /\ grant' = [grant EXCEPT !.gen = @ + 1, !.binding = "none",
                              !.queued = {}, !.future = {}, !.changes = 0]
    /\ skip' = {}
    /\ forced' = {}
    /\ want' = [want EXCEPT !.live = FALSE]
    /\ UNCHANGED <<row, ver, high, deferred, seen, world, preview, helper,
                   violation>>

(* The world around the store. *)

ChangeIdentity ==
    /\ On("identity") /\ Live /\ Pending
    /\ idn = "A"
    /\ idn' = "B"
    /\ UNCHANGED <<queue, review, cut, moved, preview, helper, want,
                   violation>>

EndLegacy ==
    /\ On("cut") /\ Live /\ Pending
    /\ ~cut
    /\ cut' = TRUE
    /\ UNCHANGED <<queue, review, idn, moved, preview, helper, want,
                   violation>>

MoveFile ==
    /\ On("move") /\ Live /\ Pending
    /\ ~moved
    /\ moved' = TRUE
    /\ UNCHANGED <<queue, review, idn, cut, preview, helper, want, violation>>

(* The sender. *)

Mode == IF adopted THEN "reviewed" ELSE "open"
FileOk == Fault = "moved" \/ ~moved
Bound == Fault = "identity" \/ (idn # "none" /\ grant.binding = idn)

\* The set that governs sequence s names category c.
Chosen(s, c) ==
    IF Fault = "merged" THEN InSet(c, grant.queued \cup grant.future)
    ELSE IF s <= grant.through THEN InSet(c, grant.queued)
    ELSE InSet(c, grant.future)

\* A child waits while its parent record is held, and while the parent's
\* own queued edit is not chosen for the child's category.
ParentReady(r) ==
    LET p == Src(r) IN
    p # r =>
        /\ Fault = "source" \/ p \notin skip
        /\ Fault = "parent" \/ (row[p] # 0 => Chosen(row[p], CatOf(r)))

Selected(r) ==
    /\ row[r] # 0 /\ r \notin skip
    /\ Chosen(row[r], CatOf(r))
    /\ ParentReady(r)

Dispatch(r) ==
    /\ row[r] # 0
    /\ Selected(r) \/ r \in forced
    /\ Fault = "deferred" \/ r \notin deferred

Prepare(r) ==
    /\ progress = "idle" /\ FileOk /\ ~cut
    /\ IF adopted THEN Bound /\ Dispatch(r)
       ELSE row[r] # 0 /\ r \notin deferred
    /\ staged' = [mode |-> Mode, gen |-> grant.gen, idn |-> idn, rec |-> r,
                  seq |-> row[r], ver |-> ver[r]]
    /\ progress' = "put"
    /\ UNCHANGED <<queue, review, world, preview, want, violation>>

SameRow == row[staged.rec] = staged.seq /\ ver[staged.rec] = staged.ver

Current ==
    /\ FileOk
    /\ Fault = "cut" \/ ~cut
    /\ Fault = "identity" \/ staged.idn = idn
    /\ Fault = "adopt" \/ staged.mode = Mode
    /\ staged.mode = "reviewed" =>
        /\ Bound
        /\ Fault = "generation" \/ staged.gen = grant.gen
        /\ Fault = "replacement" \/ SameRow
        /\ Dispatch(staged.rec)

\* What the person approved covers the staged edit.
Legit ==
    /\ want.live
    /\ IF staged.seq <= want.through
       THEN <<staged.rec, staged.seq, staged.ver>> \in want.ok
       ELSE CatOf(staged.rec) \in want.future

\* The staged edit is a child, and its parent's queued edit is held.
Orphaned ==
    LET p == Src(staged.rec) IN
    p # staged.rec /\ row[p] # 0 /\ ~Selected(p)

Verdict ==
    CASE cut -> "cut"
      [] moved -> "moved"
      [] staged.mode = "open" /\ adopted -> "unreviewed"
      [] staged.mode = "open" /\ staged.idn # idn -> "identity"
      [] staged.mode = "open" -> violation
      [] want.live /\ want.idn # idn -> "identity"
      [] staged.rec \in deferred /\ row[staged.rec] = staged.seq -> "deferred"
      [] ~SameRow -> "replacement"
      [] staged.gen # grant.gen -> "generation"
      [] ~Legit -> "unapproved"
      [] staged.rec \in want.declined -> "declined"
      [] Orphaned -> "parent"
      [] OTHER -> violation

HandOff ==
    /\ progress \in {"put", "post"}
    /\ Fault = progress \/ Current
    /\ violation' = Verdict
    /\ progress' = IF progress = "put" THEN "post" ELSE "sent"
    /\ UNCHANGED <<queue, review, world, preview, staged, want>>

\* An exact receipt removes the edit. A lost receipt leaves it queued.
Ack ==
    /\ Live /\ progress = "sent"
    /\ row' = IF SameRow THEN [row EXCEPT ![staged.rec] = 0] ELSE row
    /\ ver' = IF SameRow THEN [ver EXCEPT ![staged.rec] = 0] ELSE ver
    /\ deferred' = IF SameRow THEN deferred \ {staged.rec} ELSE deferred
    /\ forced' = IF SameRow THEN forced \ {staged.rec} ELSE forced
    /\ staged' = NoPlan /\ progress' = "idle"
    /\ UNCHANGED <<high, review, world, preview, want, violation>>

Abandon ==
    /\ Live /\ progress # "idle"
    /\ staged' = NoPlan /\ progress' = "idle"
    /\ UNCHANGED <<queue, review, world, preview, want, violation>>

Restart ==
    /\ moved
    /\ staged' = NoPlan /\ progress' = "idle" /\ moved' = FALSE
    /\ UNCHANGED <<queue, review, idn, cut, preview, want, violation>>

Next ==
    \/ \E r \in Recs: Edit(r) \/ Repair(r) \/ Defer(r) \/ Retry(r) \/ Prepare(r)
    \/ \E r \in Recs, s \in Seqs: Reuse(r, s)
    \/ Adopt \/ ReadPreview \/ Pause
    \/ \E q, f \in SUBSET Cats: Decide(q, f)
    \/ ChangeIdentity \/ EndLegacy \/ MoveFile
    \/ HandOff \/ Ack \/ Abandon \/ Restart

Spec == Init /\ [][Next]_vars

(* Safety. *)

\* An accepted choice came with an ID that matches the store.
FreshChoice == violation # "stale"
\* A sent edit was previewed at or below the approved high-water with its
\* category chosen as queued, or arrived later with its category chosen as
\* future, and no pause came since.
OnlyApproved == violation # "unapproved"
\* A record whose previewed edit the person left out is not sent as a
\* future edit before the next decision.
DeclinedStaysLocal == violation # "declined"
\* The handoff carries the edit that is in the queue, not one it replaced.
ExactRow == violation # "replacement"
\* The destination is the one in the approved preview.
SameIdentity == violation # "identity"
\* A batch staged under one grant is not sent under another.
SameGrant == violation # "generation"
\* Nothing is sent after the cutover.
CutoverStops == violation # "cut"
\* A deferred edit is not sent.
DeferredWaits == violation # "deferred"
\* A store that adopted review sends nothing as unreviewed.
ReviewedOnceAdopted == violation # "unreviewed"
\* Nothing is sent from a moved or replaced file.
FileStops == violation # "moved"
\* A child is not sent while its parent's queued edit is held.
ParentFirst == violation # "parent"
\* The ceiling never passes the highest previewed sequence.
CeilingSeen == grant.through <= seen /\ seen <= high
\* Adoption is one way.
ReviewStays == [][adopted => adopted']_vars

(* Witnesses: each must fail, so the passing run reaches the state. *)

NeverDelivered == ~(progress = "sent" /\ staged.mode = "reviewed")
NeverOpenDelivered == ~(progress = "sent" /\ staged.mode = "open")
NeverFutureDelivered ==
    ~(progress = "sent" /\ staged.mode = "reviewed"
      /\ staged.seq > grant.through)
\* A previewed edit goes out while an edit queued after the preview waits.
NeverSplitDelivery ==
    ~(/\ progress = "sent" /\ staged.mode = "reviewed"
      /\ staged.seq <= grant.through
      /\ \E r \in Recs: row[r] > grant.through /\ ~Selected(r) /\ r \notin skip)
\* A choice holds a record queued after the preview.
NeverHeldLate == ~(\E r \in skip: row[r] > grant.through)
\* A sequence above the highest previewed one is reused while the ID of a
\* preview that counted an edit is outstanding.
NeverReusedLate ==
    [][~(/\ preview.live /\ seen > 0
         /\ \E r \in Recs, s \in Seqs: s > seen /\ Reuse(r, s))]_vars
\* A child whose own category is chosen waits for its parent's queued edit.
NeverChildWaits ==
    ~(\E r \in Recs: /\ row[r] # 0 /\ r \notin skip
                     /\ Chosen(row[r], CatOf(r))
                     /\ Src(r) \notin skip /\ ~ParentReady(r))
\* A child goes out while its parent's queued edit is chosen.
NeverChildDelivered ==
    ~(/\ progress = "sent" /\ staged.mode = "reviewed"
      /\ Src(staged.rec) # staged.rec /\ Selected(Src(staged.rec)))
=============================================================================
