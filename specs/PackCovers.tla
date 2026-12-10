----------------------------- MODULE PackCovers ------------------------------
(*
A pack writer names one row and the largest stamp it covers. A different full
replica compares both fields, including their individual stamps, byte for byte
with its local row before signing the pack identity and digest. The relay can
receive writes, either pack, and either signature in any order. It never reads
plaintext. "bad" differs in the second field only, at the same row stamp.
The two digest names stand for distinct validated file-id/digest pairs.
This model changes no retention settings or stored rows.
*)
EXTENDS Naturals
CONSTANT Mutant
VARIABLES hot, committed, signed, removed, localRow
vars == <<hot, committed, signed, removed, localRow>>
Packs == {"good", "bad"}
Devices == {"writer", "replica"}
Fields == {"title", "body"}
Row(stamp) == [f \in Fields |-> [stamp |-> IF f = "title" THEN 1 ELSE stamp,
                                bytes |-> IF f = "title" THEN 3 ELSE 10 + stamp]]
Payload(p) == IF p = "good" THEN Row(1) ELSE [Row(1) EXCEPT !["body"].bytes = 0]
Covers(p) == 1
Init == /\ hot = 1 /\ committed = "none" /\ signed = {} /\ removed = {}
        /\ localRow = [f \in Fields |-> [stamp |-> 0, bytes |-> 0]]
\* Deliver authenticated fields separately. The replica can lack either field,
\* still hold its old value or have already accepted a newer update. The
\* conflict configuration separately admits two payloads at the same stamp.
Receive(f,v) == /\ localRow[f].stamp < Row(v)[f].stamp
                /\ localRow' = [localRow EXCEPT ![f] = Row(v)[f]]
                /\ UNCHANGED <<hot, committed, signed, removed>>
Conflict == /\ Mutant = "same_stamp_conflict" /\ localRow["body"].stamp = 0
            /\ localRow' = [localRow EXCEPT !["body"] = Payload("bad")["body"]]
            /\ UNCHANGED <<hot, committed, signed, removed>>
WriteNew == /\ hot # 2 /\ 2 \notin {r.stamp : r \in removed}
            /\ hot' = 2 /\ UNCHANGED <<committed, signed, removed, localRow>>
Commit(p) == /\ p # committed /\ committed' = p /\ UNCHANGED <<hot, signed, removed, localRow>>
Sign(d,p) == /\ p = committed /\ ~\E s \in signed : s[1] = d /\ s[2] = p
             /\ (d = "writer" \/ Mutant = "skip_field_check" \/ Payload(p) = localRow)
             /\ signed' = signed \cup {<<d,p,IF d = "writer" THEN Payload(p) ELSE localRow>>}
             /\ UNCHANGED <<hot, committed, removed, localRow>>
Authorizes(d,p) == /\ (d # "writer" \/ Mutant = "self_attest")
                   /\ (p = committed \/ Mutant = "ignore_digest")
Drop == /\ hot # 0 /\ committed \in Packs
        /\ (hot <= Covers(committed) \/ Mutant = "ignore_stamp")
        /\ \E s \in signed :
              /\ Authorizes(s[1],s[2])
              /\ removed' = removed \cup {[stamp |-> hot, pack |-> committed,
                                             signer |-> s[1], signedPack |-> s[2]]}
        /\ hot' = 0 /\ UNCHANGED <<committed, signed, localRow>>
Next == WriteNew \/ Drop \/ Conflict \/ (\E f \in Fields, v \in 1..2 : Receive(f,v))
        \/ (\E p \in Packs : Commit(p) \/ (\E d \in Devices : Sign(d,p)))
Spec == Init /\ [][Next]_vars
\* A decision records the exact row stamp, pack and attestation used at that instant.
SecondReplica == \A r \in removed : r.signer = "replica"
SameDigest == \A r \in removed : r.signedPack = r.pack
EveryFieldCovered == \A r \in removed : Payload(r.pack) = Row(r.stamp)
LocalFieldsChecked == \A s \in signed : s[1] # "replica" \/ s[3] = Payload(s[2])
NewerRemains == \A r \in removed : r.stamp <= Covers(r.pack)
NeverPruned == removed = {}
==============================================================================
