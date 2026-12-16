------------------------- MODULE SealedAccess -------------------------
(*
 * One paired file reader. Head 1 admits this device, head 2 removes it.
 * Both histories are signed. A pin must extend the histories named by the
 * primary database and the independent witness. Model one restore of either
 * initial file, two sign-outs, and a sign-in reply that can arrive late.
 * A generation mismatch on open retires the receipt and both counters.
 * Rolling back both files together is outside the model.
 *)
\* spec[verify sync.sealed.companion-cutover]
EXTENDS Naturals
CONSTANT Fault
VARIABLES primary, witness, active, pending, handle, restored,
          removals, signouts, staleReply
vars == <<primary, witness, active, pending, handle, restored,
          removals, signouts, staleReply>>

Idle == 4  \* Outside generations 0..3.

Init ==
    /\ primary = [head |-> 1, gen |-> 0]
    /\ witness = primary
    /\ active = TRUE
    /\ pending = Idle
    /\ handle = 0
    /\ restored = "none"
    /\ removals = 0 /\ signouts = 0 /\ staleReply = FALSE

Withdraw ==
    /\ signouts < 2
    /\ signouts' = signouts + 1
    /\ primary' = [primary EXCEPT !.gen = @ + 1]
    /\ witness' = [witness EXCEPT !.gen = @ + 1]
    /\ active' = FALSE

Suspend ==
    /\ Withdraw
    /\ UNCHANGED <<pending, handle, restored, removals, staleReply>>

\* Another connection completes a fresh sign-in before the first replies.
SignInElsewhere ==
    /\ ~active
    /\ pending # Idle /\ pending # primary.gen
    /\ active' = TRUE
    /\ UNCHANGED <<primary, witness, pending, handle, restored,
                   removals, signouts, staleReply>>

\* An identity or push response could lead to another call or an account
\* withdrawal. Both decisions belong to the generation that sent the call.
ContinueSync ==
    /\ active /\ pending # Idle
    /\ pending = primary.gen \/ Fault = "send"
    /\ staleReply' = (pending # primary.gen)
    /\ UNCHANGED <<primary, witness, active, pending, handle, restored,
                   removals, signouts>>

Deny ==
    /\ active /\ pending # Idle
    /\ pending = primary.gen \/ Fault = "deny"
    /\ Withdraw
    /\ staleReply' = (pending # primary.gen)
    /\ pending' = Idle
    /\ UNCHANGED <<handle, restored, removals>>

Begin ==
    /\ pending = Idle
    /\ pending' = primary.gen
    /\ UNCHANGED <<primary, witness, active, handle, restored,
                   removals, signouts, staleReply>>

PermitReply == pending = primary.gen \/ Fault = "reply"
Confirm ==
    /\ pending # Idle
    /\ active' = (PermitReply \/ active)
    /\ staleReply' = (pending # primary.gen /\ PermitReply)
    /\ pending' = Idle
    /\ UNCHANGED <<primary, witness, handle, restored, removals, signouts>>

Remove ==
    /\ primary.head = 1 \/ witness.head = 1
    /\ primary' = [primary EXCEPT !.head = 2]
    /\ witness' = [witness EXCEPT !.head = 2]
    /\ removals' = 1
    /\ UNCHANGED <<active, pending, handle, restored, signouts, staleReply>>

Replay ==
    /\ primary.head = 1
    /\ witness.head = 1 \/ Fault = "pin"
    /\ witness' = [witness EXCEPT !.head = 1]
    /\ UNCHANGED <<primary, active, pending, handle, restored,
                   removals, signouts, staleReply>>

Restore(file) ==
    /\ restored = "none"
    /\ restored' = file
    /\ LET lost == Fault = "restore" /\ file = "primary"
           next == IF lost \/ primary.gen = 0 THEN 0 ELSE primary.gen + 1
       IN /\ primary' = [head |-> IF file = "primary" THEN 1 ELSE primary.head,
                         gen |-> next]
          /\ witness' = [head |-> IF file = "witness" THEN 1 ELSE witness.head,
                         gen |-> next]
          /\ active' = (next = 0)
    /\ UNCHANGED <<pending, handle, removals, signouts, staleReply>>

Open ==
    /\ active /\ primary.head = 1 /\ witness.head = 1
    /\ handle' = primary.gen
    /\ UNCHANGED <<primary, witness, active, pending, restored,
                   removals, signouts, staleReply>>

Next == Suspend \/ Begin \/ Confirm \/ Remove \/ Replay \/ Open
        \/ SignInElsewhere \/ ContinueSync \/ Deny
        \/ Restore("primary") \/ Restore("witness")
Spec == Init /\ [][Next]_vars
CanRead == active /\ primary.head = 1 /\ witness.head = 1
           /\ (handle = primary.gen \/ Fault = "handle")
RemovalSticks == CanRead => removals = 0
HandleCurrent == CanRead => handle = primary.gen
WithdrawalSticks == CanRead => handle >= signouts
NoLateReply == ~staleReply
NeverReopened == ~(signouts = 2 /\ restored = "primary" /\ pending = Idle
                   /\ handle = 3 /\ CanRead)
=======================================================================
