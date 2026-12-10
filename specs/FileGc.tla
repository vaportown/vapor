------------------------------- MODULE FileGc -------------------------------
(*
One tracked file, two versions of one holder field. "old" names the file.
A different field may acquire a live reference while the signed deletion is
in flight. Receiver is the full replica that holds that field. A day counter
is abstracted at the 30-day trash and 7-day notice boundaries. A burst
abstracts crossing the configured count or byte threshold in one day.

The "copies" configuration separates eviction and honest relay collection.
The relay can advertise either generation, withhold, or return corrupt bytes.
A matching read-back authenticates the bytes and the address for that
generation. The model checks the evidence at eviction time. A dishonest
relay can withhold a copy later; this is not a promise of future availability.
*)
EXTENDS Naturals
CONSTANT Mode, Mutant
VARIABLES file, copies
vars == <<file, copies>>
FileInit == [phase |-> "live", holder |-> "old", otherRef |-> FALSE,
             ack |-> FALSE, cause |-> "none", signer |-> "none", actor |-> "none", aged |-> FALSE,
             notice |-> 0, paused |-> FALSE, purgeOK |-> TRUE, cycle |-> 0, noticeFor |-> 0]
Blocks == {"first","last"}
CopiesInit == [advertised |-> [b \in Blocks |-> 0], readBack |-> [b \in Blocks |-> 0], phoneOK |-> FALSE,
               retained |-> TRUE, evicted |-> FALSE, evidence |-> TRUE,
               ref |-> TRUE, grace |-> FALSE, collected |-> FALSE, collectionOK |-> TRUE]
Init == /\ file = FileInit /\ copies = CopiesInit
ChangeField == /\ file.holder = "old" /\ file.phase = "live"
               /\ file' = [file EXCEPT !.holder = "new"]
AckField == /\ file.holder = "new" /\ ~file.ack
            /\ file' = [file EXCEPT !.ack = TRUE]
CanTrash(why) == CASE why = "superseded" -> file.holder = "new" /\ (file.ack \/ Mutant = "early_release")
                   [] why \in {"person","retention"} -> TRUE
                   [] OTHER -> Mutant = "quota_deletes"
Members == {"local","peer"}
Trash(why, signer, actor) ==
    /\ file.phase = "live" /\ ~file.otherRef /\ CanTrash(why)
    /\ (signer \in Members /\ signer = actor) \/ Mutant = "accept_unsigned"
    /\ file' = [file EXCEPT !.phase = "trash", !.cause = why, !.signer = signer, !.actor = actor,
                           !.holder = IF @ = "old" THEN "deleted" ELSE @,
                           !.cycle = 1 - @,
                           !.aged = FALSE, !.notice = 0]
PostNotice == /\ file.phase = "trash" /\ file.notice = 0 /\ file' = [file EXCEPT !.notice = 1, !.noticeFor = file.cycle]
AgeNotice == /\ file.notice = 1 /\ file' = [file EXCEPT !.notice = 2]
AgeTrash == /\ file.phase = "trash" /\ ~file.aged /\ file' = [file EXCEPT !.aged = TRUE]
Burst == /\ ~file.paused /\ file' = [file EXCEPT !.paused = TRUE]
PersonConfirm == /\ file.paused /\ file' = [file EXCEPT !.paused = FALSE]
ReleaseRef == /\ file.otherRef /\ file' = [file EXCEPT !.otherRef = FALSE]
Restore == /\ file.phase = "trash"
           /\ file' = [file EXCEPT !.phase = "live", !.cause = "none", !.paused = FALSE,
                                   !.otherRef = TRUE, !.aged = FALSE, !.notice = 0]
\* A live reference seen while handling the deletion revives its file. A new
\* reference presented after purge needs to supply bytes again, outside this model.
ReceiveRef == /\ file.phase # "removed" /\ ~file.otherRef
              /\ file' = [file EXCEPT !.otherRef = TRUE,
                             !.phase = IF Mutant = "ignore_holder" THEN @ ELSE "live"]
CanPurge == file.phase = "trash" /\ file.aged /\ file.notice = 2 /\ file.noticeFor = file.cycle
            /\ ~file.paused /\ ~file.otherRef
Purge(signature) ==
    /\ file.phase = "trash" \/ (Mutant = "skip_trash" /\ file.phase = "live")
    /\ file.aged \/ Mutant \in {"skip_age","skip_trash"}
    /\ file.notice = 2 \/ Mutant \in {"skip_notice","skip_trash"}
                    \/ (Mutant = "reuse_notice" /\ file.noticeFor # file.cycle /\ file.noticeFor = 1)
    /\ ~file.paused \/ Mutant = "ignore_pause"
    /\ ~file.otherRef /\ (signature \/ Mutant = "unsigned_tombstone")
    /\ file' = [file EXCEPT !.phase = "removed", !.purgeOK = CanPurge /\ signature]
FileNext == /\ Mode = "files" /\ UNCHANGED copies
            /\ (ChangeField \/ AckField \/ PostNotice \/ AgeNotice \/ AgeTrash \/ Burst \/
                PersonConfirm \/ Restore \/ ReceiveRef \/ ReleaseRef \/ (\E s \in BOOLEAN : Purge(s))
                \/ (\E why \in {"person","retention","superseded","quota"}, signer \in Members \cup {"unsigned"},
                       actor \in Members : Trash(why,signer,actor)))
\* A signed response from a full replica is a separate prerequisite on the phone.
Advertise(b,g) == copies' = [copies EXCEPT !.advertised[b] = g]
Read(b,g,good) == copies' = [copies EXCEPT !.readBack[b] = IF good THEN g ELSE 0]
ConfirmFull == copies' = [copies EXCEPT !.phoneOK = TRUE]
\* Token 1 = (generation 1, digest A), 2 = (generation 1, digest B),
\* 3 = (generation 2, digest A), and zero is missing evidence.
Generation(token) == CASE token = 0 -> 0 [] token = 3 -> 2 [] OTHER -> 1
Digest(token) == CASE token = 0 -> 0 [] token = 2 -> 2 [] OTHER -> 1
Proven(b) == copies.advertised[b] # 0 /\ copies.readBack[b] = copies.advertised[b]
Evidence(phone) == (\A b \in Blocks : Proven(b))
                   /\ (~phone \/ copies.phoneOK)
Evict(phone) == /\ ~copies.evicted
                /\ \A b \in Blocks :
                      Proven(b) \/ (Mutant = "trust_have" /\ copies.advertised[b] # 0)
                                \/ (Mutant = "first_only" /\ b = "last")
                                \/ (Mutant = "generation_only" /\ copies.readBack[b] # 0 /\ Generation(copies.readBack[b]) = Generation(copies.advertised[b]))
                                \/ (Mutant = "digest_only" /\ copies.readBack[b] # 0 /\ Digest(copies.readBack[b]) = Digest(copies.advertised[b]))
                /\ ~phone \/ copies.phoneOK \/ Mutant = "phone_without_replica"
                /\ copies' = [copies EXCEPT !.evicted = TRUE, !.evidence = Evidence(phone)]
DropLastRef == /\ copies.ref /\ copies' = [copies EXCEPT !.ref = FALSE, !.grace = FALSE]
RestoreRef == /\ ~copies.ref /\ copies.retained
              /\ copies' = [copies EXCEPT !.ref = TRUE, !.grace = FALSE]
AgeUnreferenced == /\ ~copies.ref /\ copies' = [copies EXCEPT !.grace = TRUE]
Collect == /\ copies.retained /\ (~copies.ref \/ Mutant = "collect_referenced")
           /\ (copies.grace \/ Mutant \in {"skip_grace","collect_referenced"})
           /\ copies' = [copies EXCEPT !.retained = FALSE, !.collected = TRUE,
                           !.collectionOK = ~copies.ref /\ copies.grace]
CopyNext == /\ Mode = "copies" /\ UNCHANGED file
            /\ ((\E b \in Blocks, g \in 0..3 : Advertise(b,g)) \/ (\E b \in Blocks, g \in 1..3, good \in BOOLEAN : Read(b,g,good))
                \/ ConfirmFull \/ (\E phone \in BOOLEAN : Evict(phone)) \/
                DropLastRef \/ RestoreRef \/ AgeUnreferenced \/ Collect)
Spec == Init /\ [][FileNext \/ CopyNext]_vars
NamedDeleter == file.cause \in {"none","person","retention","superseded"}
SignedTrash == file.phase # "trash" \/ (file.signer \in Members /\ file.signer = file.actor)
AcknowledgedVersion == file.cause # "superseded" \/ file.ack
ReferencedHeld == (~file.otherRef /\ file.holder # "old") \/ file.phase = "live"
PurgeAuthorized == file.purgeOK
EvictionProven == copies.evidence
RelayRetains == copies.collectionOK
NeverPurged == file.phase # "removed"
NeverEvicted == ~copies.evicted
=============================================================================
