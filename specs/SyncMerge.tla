----------------------------- MODULE SyncMerge -----------------------------
(*
 * The row merge that every replica and the relay run on synced rows, and
 * whether it converges when the relay delivers sealed fields in any order.
 *
 * The merge follows the relay's entity merge field by field: a row fence that
 * only rises, a stale fence refused whole, a fence advance that lets every
 * carried field win, a row delete clock, per-field hybrid clock stamps, and the
 * larger canonical value on equal stamps. Each item is one sealed field. The
 * relay cannot forge or alter one (a changed item does not open and counts as
 * dropped), but it can withhold, delay, duplicate, reorder, and split a change
 * into its fields, so a replica receives any sequence drawn from `Items`.
 *
 * Abstracted away: untracked legacy columns, append-only tables, the row-level
 * stamp, and canonical JSON (values are integers compared numerically). Stamps
 * are integers; two items with one stamp model two copies of one store.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS
    Replicas,   \* Devices that apply what the relay serves
    Universe,   \* Which writes exist: "sealed" or "legacy_fence"
    Tie         \* Equal stamps: "larger" value wins (the rule), or the
                \* "incoming" write wins (a mutant)

Cols == {"a", "b"}

I(id, row, op, col, f, h, v) ==
    [id |-> id, row |-> row, op |-> op, col |-> col, f |-> f, h |-> h, v |-> v]

\* Sealed shapes. Row "s" is a shared row: fence 0, any member writes a field,
\* and a delete leaves a tombstone. Items 2 and 3 share a stamp, as two copies
\* of one store would. Row "o" is an owned row: one writer, one sealed value
\* field, revisions with rising fences, a delete, and a copy that writes the
\* same revision with another value, once with the same stamp (item 9) and once
\* from a clock restored from a backup (item 10).
SealedItems ==
    { I(1, "s", "upsert", "a", 0, 1, 1), I(2, "s", "upsert", "a", 0, 3, 2),
      I(3, "s", "upsert", "a", 0, 3, 1), I(4, "s", "upsert", "b", 0, 4, 1),
      I(5, "s", "delete", "a", 0, 2, 0),
      I(6, "o", "upsert", "a", 1, 1, 1), I(7, "o", "delete", "a", 2, 2, 0),
      I(8, "o", "upsert", "a", 3, 3, 1), I(9, "o", "upsert", "a", 3, 3, 2),
      I(10, "o", "upsert", "a", 3, 1, 3) }

\* The legacy session record: "a" is a claim field (fenced), "b" the title.
\* A device renames offline at fence 1 while another claims at fence 2.
LegacyItems ==
    { I(1, "t", "upsert", "b", 1, 5, 2), I(2, "t", "upsert", "a", 2, 3, 1) }

Items == IF Universe = "sealed" THEN SealedItems ELSE LegacyItems
Rows == {it.row : it \in Items}

VARIABLES
    state,      \* [Replicas -> [Rows -> Row]]
    recv,       \* [Replicas -> SUBSET Items], what each replica has received
    src         \* Ghost: [Replicas -> [Rows -> [Cols -> item id or 0]]]

vars == <<state, recv, src>>

Empty == [exists |-> FALSE, F |-> 0, del |-> 0,
          st |-> [c \in Cols |-> 0], val |-> [c \in Cols |-> 0]]

Max(a, b) == IF a >= b THEN a ELSE b

\* Deleted when a delete clock is set and no field is stamped after it.
IsDeleted(st, d) ==
    /\ d # 0
    /\ \A c \in Cols : st[c] <= d

Settle(F, st, val, d) ==
    LET gone == IsDeleted(st, d)
    IN [exists |-> TRUE, F |-> F, del |-> d, st |-> st,
        val |-> [c \in Cols |-> IF gone THEN 0 ELSE val[c]]]

Stale(cur, it) == cur.exists /\ it.f < cur.F
Adv(cur, it) == cur.exists /\ it.f > cur.F

\* winsLww: later stamp, or equal stamp and a value at least as large.
WinsLww(h, v, curH, curV) ==
    \/ curH = 0
    \/ h > curH
    \/ (h = curH /\ (Tie = "incoming" \/ v >= curV))

MergeDelete(cur, it) ==
    LET adv == Adv(cur, it)
        d == IF adv \/ cur.del = 0 \/ it.h >= cur.del THEN it.h ELSE cur.del
        keep(c) == ~adv /\ cur.st[c] > d
    IN Settle(Max(cur.F, it.f), [c \in Cols |-> IF keep(c) THEN cur.st[c] ELSE 0],
              [c \in Cols |-> IF keep(c) THEN cur.val[c] ELSE 0], d)

MergeUpsert(cur, it) ==
    LET adv == Adv(cur, it)
        d == IF adv /\ cur.del # 0 /\ it.h <= cur.del THEN 0 ELSE cur.del
        c == it.col
        skip == ~adv /\ d # 0 /\ it.h <= d
        win == ~skip /\ (adv \/ WinsLww(it.h, it.v, cur.st[c], cur.val[c]))
    IN Settle(Max(cur.F, it.f),
              IF win THEN [cur.st EXCEPT ![c] = it.h] ELSE cur.st,
              IF win THEN [cur.val EXCEPT ![c] = it.v] ELSE cur.val, d)

Merge(cur, it) ==
    IF Stale(cur, it) THEN cur
    ELSE IF it.op = "delete" THEN MergeDelete(cur, it) ELSE MergeUpsert(cur, it)

Init ==
    /\ state = [r \in Replicas |-> [w \in Rows |-> Empty]]
    /\ recv = [r \in Replicas |-> {}]
    /\ src = [r \in Replicas |-> [w \in Rows |-> [c \in Cols |-> 0]]]

\* The relay serves any item a member wrote, at any time, any number of times.
Deliver(r, it) ==
    LET cur == state[r][it.row]
        nxt == Merge(cur, it)
        newSrc == [c \in Cols |->
                     IF nxt.val[c] = 0 THEN 0
                     ELSE IF nxt.st[c] = cur.st[c] /\ nxt.val[c] = cur.val[c]
                          THEN src[r][it.row][c]
                          ELSE it.id]
    IN /\ state' = [state EXCEPT ![r][it.row] = nxt]
       /\ recv' = [recv EXCEPT ![r] = @ \cup {it}]
       /\ src' = [src EXCEPT ![r][it.row] = newSrc]

Next == \E r \in Replicas, it \in Items : Deliver(r, it)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
ItemById(i) == CHOOSE it \in Items : it.id = i
Key(it) == <<it.f, it.h, it.v>>
LexGreater(a, b) ==
    \/ a[1] > b[1]
    \/ (a[1] = b[1] /\ a[2] > b[2])
    \/ (a[1] = b[1] /\ a[2] = b[2] /\ a[3] > b[3])

TypeOK ==
    /\ \A r \in Replicas : recv[r] \subseteq Items
    /\ \A r \in Replicas, w \in Rows : state[r][w].F \in Nat

\* Fold a set of items in one fixed order (by id), each once.
RECURSIVE Fold(_, _)
Fold(S, rows) ==
    IF S = {} THEN rows
    ELSE LET it == CHOOSE x \in S : \A y \in S : x.id <= y.id
         IN Fold(S \ {it}, [rows EXCEPT ![it.row] = Merge(rows[it.row], it)])

\* Replicas that have received the same set of sealed fields hold the same rows.
\* Stated per replica: whatever order and repetition the relay chose, the rows
\* equal one fixed fold of the set received, so any two replicas with one set
\* agree on what they show.
\* What a person sees: whether each row is live, and its field values. The
\* delete clock and stamps are internal and may differ while this agrees.
Visible(rows) ==
    [w \in Rows |-> [live |-> rows[w].exists /\ ~IsDeleted(rows[w].st, rows[w].del),
                     val |-> rows[w].val]]

Converge ==
    \A r \in Replicas :
        Visible(state[r]) = Visible(Fold(recv[r], [w \in Rows |-> Empty]))

\* A field's value is replaced only by a write with a higher fence, or the
\* same fence and a later stamp, or the same fence and stamp and a larger value.
NoLostUpdate ==
    [][\A r \in Replicas, w \in Rows, c \in Cols :
         (src[r][w][c] # 0 /\ src'[r][w][c] # 0 /\ src'[r][w][c] # src[r][w][c])
            => LexGreater(Key(ItemById(src'[r][w][c])), Key(ItemById(src[r][w][c])))]_vars
=============================================================================
