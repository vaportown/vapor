-------------------------- MODULE QuestionRecovery --------------------------
(*
 * [queue.changed] One local session, one queue reader. 0 is an empty queue,
 * 1 a question, 2 its replacement, and 3 its withdrawal. A run may stop
 * reporting at any version. Distinguish a successful empty read from an
 * error. The screen must catch up even if the session never reports again.
 *
 * Report and Commit serialize on the daemon's report lock. Claim runs
 * outside that lock. It removes the key from the retry set. The version
 * at claim time is a witness only, never data to replay.
 *)
EXTENDS Naturals
CONSTANT Flaw
VARIABLES latest, stored, visible, pending, claimed, wake, missed, online, healthy
vars == <<latest, stored, visible, pending, claimed, wake, missed, online, healthy>>

Init == /\ latest = 0 /\ stored = 0 /\ visible = 0
        /\ pending = FALSE /\ claimed = 0 /\ wake = FALSE /\ missed = FALSE
        /\ online = TRUE /\ healthy = TRUE

Report == /\ latest < 3
          /\ latest' = latest + 1
          /\ stored' = IF healthy THEN latest' ELSE stored
          /\ pending' = (pending \/ (~healthy /\ Flaw # "dropWrite"))
          /\ wake' = (wake \/ healthy)
          /\ UNCHANGED <<claimed, visible, missed, online, healthy>>

Claim == /\ pending /\ claimed = 0
         /\ claimed' = latest /\ pending' = FALSE
         /\ UNCHANGED <<latest, stored, visible, wake, missed, online, healthy>>

Commit == /\ claimed # 0
          /\ claimed' = 0
          /\ stored' = IF ~healthy THEN stored
                       ELSE IF Flaw = "stale" THEN claimed ELSE latest
          /\ pending' = (pending \/ ~healthy)
          /\ wake' = (wake \/ healthy)
          /\ UNCHANGED <<latest, visible, missed, online, healthy>>

Read == /\ online /\ wake
        /\ wake' = FALSE
        /\ visible' = IF healthy THEN stored ELSE visible
        /\ missed' = (missed \/ (~healthy /\ Flaw # "dropRead"))
        /\ UNCHANGED <<latest, stored, pending, claimed, online, healthy>>

RetryRead == /\ missed /\ missed' = FALSE /\ wake' = TRUE
             /\ UNCHANGED <<latest, stored, visible, pending, claimed, online, healthy>>

Link == /\ online' = ~online
        /\ wake' = online'
        /\ UNCHANGED <<latest, stored, visible, pending, claimed, missed, healthy>>

Storage == /\ healthy' = ~healthy
           /\ UNCHANGED <<latest, stored, visible, pending, claimed, wake, missed, online>>

Next == Report \/ Claim \/ Commit \/ Read \/ RetryRead \/ Link \/ Storage
Spec == Init /\ [][Next]_vars
             /\ WF_vars(Claim) /\ WF_vars(Commit)
             /\ WF_vars(Read) /\ WF_vars(RetryRead)

WriteAccountedFor == stored = latest \/ pending \/ claimed # 0
ReadAccountedFor == ~online \/ visible = stored \/ wake \/ missed
NeverRewind == [][stored' >= stored /\ visible' >= visible]_vars

\* Progress needs storage and a connection to recover and stay available.
\* No fairness assumption forces a new Report. No OS delivery is assumed.
CatchesUp == (<>[](healthy /\ online)) => <>[](visible = latest)
=============================================================================
