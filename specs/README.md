# Vapor formal specifications (`specs/`)

This directory contains TLA+ formal specifications and a zero-dependency trace validator for Vapor's safety-critical protocols.

## Specifications

### 1. `InPlaceRotation.tla` (`InPlaceRotation.cfg`)

A replacement can time out after admission, while the wrapper checks whether the original is still limited. The model requests another harness and keeps queued prompts. A replacement that received input must become the active session or get a `ReleaseTypedReplacement` effect. Retiring it violates the action property `KeepTypedReplacement`.

The safety run uses two prompt IDs, two swap epochs and four lease tokens. It checks the last original-session decision before a stop, promotion of the pending lease, the epoch increment on commit and conservation of queued IDs. The Rust observations also check the ordered prompt bodies, including the first body for a repeated ID. The live wrapper sends host input to the original until commit. A synthetic typing event exercises the separate release path. That test cannot establish how long a detached client lives.

`InPlaceRotationProgress.cfg` uses one prompt ID, one epoch and three token slots. It recycles a failed slot so the token bound alone cannot end a walk. The serving harness is excluded. The model numbers the remaining candidates in grant order and clears the tried set only on return to running. The wrapper can end the walk early. If a request, admission, original check or final step stays enabled, its group must eventually respond. Under those assumptions every walk must commit or explicitly withdraw. Allowing a failed candidate back into the walk must produce a retry cycle. The check gives no time bound and a withdrawn session can still be limited.

### 2. `PoolLease.tla` (`PoolLease.cfg`)

The default run covers two sessions, hosts, harnesses and tiers with one tick per lease. `PoolLeaseHandoff.cfg` uses a two-tick lease and one session. It can hold a serving lease and a staged lease on separate harnesses on the same host. Both count toward usage. The roles describe the wrapper's routing decision. The ledger itself stores holdings. The model combines promotion and release into one action and leaves recovery after either lease expires to the caller.

TLC checks distinct fencing tokens, a single serving destination, expiry at the deadline, monotonic issuance and exact total and frontier counts. Two witnesses must reach a genuine deadline extension and promotion. Retaining an expired lease or keeping both serving destinations must fail. The [Rust and Lean comparison](../crates/vapor-core/tests/lean_oracle.rs) separately exercises actual handles through renewals, duplicate releases, expiry and restoration.

### 3. Mission admission and recovery

Two controllers can admit, claim, launch, lose their volatile state, and restart. The owner may pause, resume, end or wake the Mission between any two steps. TLC checks that each admitted run launches at most once, only one run holds the active slot, a cancelled reservation never launches, and the balance records each reservation and measured pass exactly once. A crash immediately after a claim may leave that run waiting for external evidence. The model checks safety across that uncertainty.

The SQLite tests exercise these transitions with real connections in `mission_pause_concurrent_with_claim_respects_transaction_order` and `mission_competing_connections_claim_once_reopen_and_reconcile`. The model uses fixed fuel so that reservations and corrections have an exact conservation law. The `mission_*refund*` tests additionally exercise accrual, grants and savings caps. The packaged `mission-lifecycle` journey runs the daemon and wrapper.

The permit tests race launch with cancellation. Two intentionally faulty configurations keep a used permit or keep a fenced permit. The [store tests](../crates/vapor-store/src/mission_effects/tests/recovery.rs) also reopen a temporary database after a receiver has applied a prompt but before its acknowledgment arrives. Requeuing the claimed row in the fixture makes the receiver count two applications. A confirmed refusal permits a fresh request.

Two models connect admission and settlement to the running session.

- `MissionFuel.tla` distinguishes reaching a budget from crossing it. It counts a receipt once and requires a stop after crossing, assuming recovery and eventual delivery. The lifecycle tests cover a complete turn after a restart and a correction during an open tool call. The wrapper stops the client in both cases. The host holds the crossing amount when the final price is unavailable. The model leaves out the time Trail needs to price a record and the time the wrapper takes to stop.
- `MissionOverlap.tla` counts a reserved launch even before acknowledgment. Three firings compete for one ordinary slot or two example slots for a kept or group Mission. The lifecycle test holds a launch reply across a second Mission wake and replays the wake after restart. Separately, `starts_without_an_acknowledgement_hold_their_slot_across_replay` counts host starts for trigger policies with one and two slots. The link from a trigger definition to a Mission remains a design check because definitions reject Mission targets.

### 4. `NotificationRecord.tla` (`NotificationRecord.cfg`)

Reports open or update notification records by key while surfaces answer, acknowledge, and resolve them in any order. TLC checks that a key names at most one unresolved record, that a record takes at most one answer, that an answer naming a version applies only to that version, and that a resolved record never changes. The `vapor-notify` property tests drive the same rules through the state machine, and the `vapor-store` tests through the table's unique index.

### 5. The mission actor (`MissionActorStep.tla`, `MissionActorSupervision.tla`, `MissionActorDecision.tla`, `MissionActorDefinition.tla`, `MissionActorMove.tla`, `MissionActorEffects.tla`, `MissionActorDecide.tla`, `MissionActorCommit.tla`)

A mission is a supervised actor: it takes one event from its mailbox at a time, commits a new state and the effects it asks for in one transaction, and the daemon carries out each effect and records its result. These models check the rules of that actor while its design is written, before the code exists.

Each model has liar configurations (`*Mutant*.cfg`) that break one rule on purpose; `specs/check.sh` fails unless TLC reports the invariant the liar names. Every invariant below has at least one liar, so each is shown to catch something. `TypeOK` in each model is a type check and has none.

`MissionActorStep.tla`: the step and the journal. The daemon can crash between any two durable writes, and a target can carry out a request it received before the crash. At restart, a completed request can give an exact result or remain unknown if the receipt is unavailable. Recovery cancels queued requests and records failure. A claimed request with no visible outcome opens a Decision. A later exact observation of what the target did resolves an unknown result; no observation records failed for a request the target may yet carry out. Retrying is the person's answer, which records that the effect did not happen and carries out the same command under a new key. A result is accepted only for a started row. A target carries out each claimed request once. One external event, two effects per step, one retry per effect, one crash (two by hand, below).

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OperationOnce` | No operation is carried out twice across crashes and retries, unless the person said it did not happen and was wrong | restart records failed for a request its target has not finished; a rule answers "it did not happen"; a rule answers "retry" or repeats an applied request after losing the acknowledgment |
| `IntentBeforeEffect` | Nothing reaches a target before its row is durably started | a request sent before its row is started |
| `FailedIsFinal` | A failed result the daemon writes means the request was not carried out and can no longer be | the queued request is not cancelled when failed is written; a later observation records failed for a request the target may yet carry out |
| `RetryOnlyAfterKnownFailure` | An unknown result never turns into a retry without the person | a step retries on an unknown result |
| `DecisionOnlyForUnknown` | An outcome Decision is open only while its effect is unknown | an answer leaves its Decision open |
| `EventsHandledOnce` | Every mailbox event is handled once and in order | the cursor written after the step |
| `StateIsJournal` | The state after a restart is the state the journal implies | the snapshot written after the journal |
| `StepAllOrNothing` | A step's effects exist exactly when its state change does | the effects written after the state |

`MissionActorSupervision.tla`: a mission with a session and a child mission that has its own session, under the daemon as root. Exits, stalls, and sessions lost at a daemon restart arrive as entries. A start, first or restart, is planned by the parent's step and carried out later by the executor, so the parent can begin to end in between: beginning the end fails planned starts, and the executor checks that the parent is active. A lost session is restarted only when its old process is observed gone (the process ended, or its wrapper acknowledged the stop); fencing the old generation does not count. The model treats "observed gone" as exact. Only a kept mission restarts a child: the outer mission is kept and the inner one is not. A lost session not observed gone within 120 seconds is handed to the root, in an active mission as well as at the end. A mission ends only when no entry about its children is pending; the hand-over at the end takes children with pending entries, and their entries, to the root. Two sessions, a restart limit of one, three units of fuel (two in the fuel liar, since only one session can restart).

| Invariant | What it says | Liars |
| --- | --- | --- |
| `NoOrphan` | No child is left under an ended parent | a parent ends without handing its children to the root; a lost session recorded exited at once |
| `OneLiveGeneration` | A session never runs as two processes at once | a restart once the old generation is fenced |
| `RestartBound` | Restarts stay within the limit and fuel is never overdrawn | no restart limit; no fuel check |
| `NoStartWhileEnding` | No session is started or restarted once its parent has begun to end | a restart planned while ending; a first start planned while ending; a start planned before the end and carried out after it |
| `ExitOnce` | Each exit or loss is delivered once per generation | a generation reported lost twice |
| `NoRestartUnlessKept` | A mission that is not kept never restarts a child | a mission that is not kept restarts its session |
| `NoPendingAfterEnd` | No entry about a child waits for a mission that has ended | a mission that ends with entries about its children pending |

`MissionActorDecision.tla`: one Decision through the stages rules, program, manager, and person, with late answers from stages that timed out, a person answering from two surfaces, a deadline, and the asking mission ending at any moment.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `AnsweredOnce` | Answered at most once, its consequence carried out once | an answer written without checking that the Decision is open |
| `StageOrder` | No answer from a stage the Decision has left | a late answer from a stage that timed out |
| `PersonOnlyChoices` | Only the person makes a person-only choice; the deadline makes only a safe one | a rule makes a person-only choice |
| `WithdrawnNeverApplies` | A withdrawn Decision never applies an answer | an ended asker whose Decision stays open |
| `AskerToldOnce` | The asker hears one outcome | the deadline fires on an answered Decision |

`MissionActorDefinition.tla`: a mission pinned to one version of its definition, with a child mission and the global definition. A definition is modelled by the parts that carry authority: its grants (a set) and its evolve setting. The person writes versions for any owner and answers Decisions. A mission's agent changes its own definition: under `self`, a change that passes the checks applies at the next step boundary; under `ask`, or when a check fails, it becomes a Decision for the person. An agent's change is an effect of a step, so it is checked in the transaction that commits the step, after anything the person wrote while the step ran. An `apply` answer runs every check again against the pinned version, and a person's change waiting for the boundary is never displaced by an agent's. Two grants, two changes in `specs/check.sh`; `MissionActorDefinitionThreeActs.cfg` runs three changes by hand (below).

| Invariant | What it says | Liars |
| --- | --- | --- |
| `SelfChangeNarrows` | An agent's act never adds a grant a mission holds or changes its evolve setting, never reaches another mission or the global definition, and no answer applies a change its Decision did not list | a grant check against the head instead of the pinned version; `apply` not checked again; `apply` that checks grants but not the evolve setting; an agent's revert that skips the checks; no owner check |
| `PersonChangeKept` | A person's change waiting for the step boundary is the one that takes effect | an agent's change displacing a person's; an agent's change checked against what its step read when it started |
| `ChildWithinParent` | A child mission's grants are contained in its parent's | a child's grants stored when it starts instead of met with its parent's |
| `StepUnderPin` | Every step commits under the version it started with | a pin that moves during a step |

A child's grants are the meet of its own version with its parent's at every use, so a check at save time against the parent is not represented: an agent's change to a child checked only against the child's own pin cannot widen what the child holds here.

`MissionActorMove.tla`: a session moved from its ephemeral mission to any mission that has not ended, kept or not, with moves racing. The router follows the event log behind its cursor and routes each event about the session by the stay that covered it. A move carries the session's waiting events from the old mailbox to the new one in log order, and the new stay begins at the session's first event the router has not passed, so no mission handles an event about a session it no longer holds (`MoveCarriesEntries`) and each mailbox holds the session's events in log order (`ChildEntriesInLogOrder`); the old mission hears that the session left when the router reaches the move's own event. Liars: a move that carries nothing (`no_carry`), one that carries the waiting events in reverse order (`reversed_carry`), and `child.left` and `child.joined` written by the move itself (`direct_left`); a witness configuration shows a carried event handled by the new parent. A move fails the old parent's planned effects on the session and moves the session's fuel reservation (an ephemeral mission holds none); the executor checks, when it starts an effect, that the mission is the session's parent at that moment. Three events, two moves, two fuel units.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OneParent` | One open stay at every moment, naming the parent | a move without the parent check |
| `EventsToOneMailbox` | Every event about the session reaches exactly one mailbox, and none is dropped by an old mission that ended | "left" written to the old mailbox ahead of earlier events, or a router advancing without delivery |
| `ActsOnlyAsParent` | An effect on the session is carried out only by its parent at that moment | no parent check when an effect starts; planned effects surviving the move with no parent check |
| `FuelOnce` | At most one mission holds a reservation for the session, and each unit is charged once | the old reservation surviving a move between kept missions |

`MissionActorEffects.tla`: effects on one session while an earlier effect's outcome is unknown. A step plans a prompt, a start that continues the session, or a stop (only the stop is repeat-safe). An effect's key is `<claim>:<step>.<index>`. The executor starts an effect in one transaction that writes the started row and the request, after checking that the session is the mission's child, that the mission is active if the command starts something (here the continuing start), and that no row on the session that blocks the command is unknown: a prompt row blocks a prompt, and a prompt or continuing-start row blocks a continuing start. Nothing blocks a stop, and a paused or ending mission may stop its session. The same refusal runs when a step plans the effect. A lost outcome makes the row unknown with an outcome Decision; a later exact observation resolves it. Answering "leave it unknown" closes the Decision and keeps the refusal. Three steps.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `UnknownPendingRefused` | No effect starts while a row on the same session that blocks it is unknown, whether or not its Decision is open; a stop is never refused | no refusal; the refusal follows open Decisions, so "leave it unknown" lifts it; an unknown prompt not blocking a continuing start |
| `DidNotByPerson` | For a command that is not repeat-safe, only the person says an unknown effect did not happen, or retries it | a rule answers "it did not happen" for a prompt |
| `StartRechecked` | An effect starts only while its session is the mission's child, and an effect that starts something only while the mission is active | no parent check at start; no active check for a start |
| `RequestWithStart` | A started row always has its request written with it | the row and the request written apart |

`MissionActorDecide.tla`: the `decide` grant and a Decision about a session racing that session's move. Two missions under the root and a child of one; each pinned version lists the kinds of Decision its mission may answer without the person and says who wrote it. A mission holds its version's kinds met with its parent's. A Decision about the session is asked in the session's mission; the rules stage runs in the asking transaction, the program's answer arrives later, and the person answers last. A stage runs only while its mission holds `decide` for the kind, and the answer's conditional write checks the grant again. Moving the session withdraws its open Decision in the mission it left and opens the successor in the mission it joined, in the same transaction, from the first stage; a late answer from the old mission changes nothing. A self-change may list only kinds its mission holds. It may carry the person's grant to answer approvals forward unchanged (the same author and the same rules) but may not add it, change its rules, or write it as its own; the same rule covers uncertain outcomes, and one kind stands for both. Two kinds, two versions written, one Decision asked in `specs/check.sh`; `MissionActorDecideTwoAsks.cfg` asks two by hand (below).

| Invariant | What it says | Liars |
| --- | --- | --- |
| `DecideGranted` | A stage other than the person's answers only while its mission holds `decide` for the kind | a rule answers without the grant; a program's answer written after the person removed the grant |
| `DecisionFollowsMove` | An answer to a Decision about the session comes only from the session's mission when it is written | a move that leaves the Decision with the old mission |
| `AskSurvivesMove` | A Decision withdrawn by a move has its successor in the new mission, opened in the same transaction | a move that withdraws without a successor |
| `NoAnswerAcrossMove` | No answer computed under the old mission applies to the successor | the old mission's late answer written to the successor |
| `DecideWithinParent` | The kinds a child is taken to hold are contained in its parent's | a child's kinds stored at its save |
| `SelfNeverAddsDecide` | A self-change never adds a kind any mission holds | a self-change listing kinds its mission does not hold |
| `ApprovalCarriedUnchanged` | A grant to answer approvals is always the person's, with the rules the person last wrote | an agent's proposal to add it, applied by the person; a self-change that changes its rules; a self-change that writes it as the agent's |

`MissionActorCommit.tla`: a step's prepare and commit, with every other transaction between them. Two missions each have a revision and one pending entry about a session that starts under the first. A step prepares outside any transaction, reading its mission's revision and the session's row (parent, generation, status, and the wrapper's report-owned process id), and computes the change its entry makes: a lost entry marks a starting or running row of its generation lost, a resumed entry marks a lost row running. The commit is one transaction, conditional on the revision being the one the step read; it writes only the columns it changes and raises the revision. On a mismatch it writes nothing and the step is prepared again. Between prepare and commit the person moves the session to the other mission, the person answers the fence (the generation rises and the row waits for the old process to be observed gone), the restart is planned and the executor starts it, the wrapper writes its process id (which raises no revision), the other mission steps, and the daemon may crash. A move raises both missions' revisions; every other kernel write raises its mission's. One move, one fence answer, one start, one report, one crash.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OneParent` | The session has a child row in exactly one mission | the commit checks only that its entry is pending; a move that raises no revision |
| `GenerationMonotonic` | A commit never lowers a generation, so a fence is never undone | the commit checks only its entry and writes back every column it read |
| `NoStaleWriteBack` | A commit never writes a column that changed since its step read it | the executor's start raises no revision; the commit writes back every column it read, including the process id |
| `FenceRestartHappens` | Once the fence is answered, the session runs only as a generation started after it | the fence answer raises no revision |

Not modelled: liveness (every entry eventually consumed), mailbox lanes and bounds, keeping a session as a mission (it changes no parent), and the program's confinement.

### 6. One running host for a kept mission (`MissionClaimLease.tla`, `MissionClaimChain.tla`)

These models check that a kept mission runs unattended on one host at a time. Each module lists the assumptions it relies on in its header, every one marked as assumed and not proved.

`MissionClaimLease.tla`: host A holds the mission's claim and the person may force it to host B once. Time is integer ticks of real time. A has a continuous clock that counts sleep and a calendar clock; each of A's clocks may run slow, independently, and B's may run fast, by a bounded drift; the relay's two servers may disagree. A asks the relay to confirm its claim; each request carries both clocks' readings at the send, the lease it asks for, and A's park epoch. The relay answers in any order and records the largest lease end it has granted, with the drift allowance. A commits an unattended step only if its claim is held and its lease is valid at the commit. A lease is valid only while both clocks show less than the lease since the send and their two elapsed times agree within a tolerance. An outside effect lands within the act bound of a lease check, or is abandoned. On the will-sleep notice A voids its claim and raises its park epoch in one transaction, then sends a park message; no act starts after the notice, and an act checked before it may land up to the act bound later. A force makes the relay stamp a delay: the act bound plus the servers' disagreement if A parked, otherwise enough to cover every lease it granted plus both; B waits the delay plus the drift allowance on its own clock before it acts. Bounds: five ticks, leases of one and three ticks, one request, one sleep; `MissionClaimLeaseTwoRequests.cfg` checks two requests at three ticks, where the liar that keeps the last lease end fails.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OneHolder` | A never acts after B has started, unless the person chose "start now" | no lock delay; no delay for a parked holder; the stamp without the act bound; the stamp without the servers' disagreement; the relay's bound without the drift; B's wait without the drift; the park sent before the void; the relay withholds the force and keeps confirming A; both clocks stop with no notice; the calendar clock corrected but the lease reading only the continuous clock; the calendar clock set by hand and the lease reading only the calendar clock |
| `DelayCoversEveryLease` | A force's delay covers every lease the relay granted, plus the act bound | the relay keeps the last lease end, not the largest |
| `ConfirmAfterVoid` | No answer to a request sent before the latest void makes the claim held again | an old answer accepted |
| `NoStaleStep` | No unattended step commits while the lease is not valid | the lease checked when the step is computed |
| `OverlapBound` | When every clock of A stops with no notice, A acts after B's start only until the lease it had left at its resume plus the act bound | an effect landing past the act bound (it fails through a run with no stop, so it shows the act bound is needed) |

Further configurations:

- `MissionClaimLeaseDeltaTwo.cfg` and `MissionClaimLeaseEpsTwo.cfg` set the act bound, and the servers' disagreement, at two ticks. Each must pass, and its liar shows the term is needed.
- `MissionClaimLeaseTwoClockCorrected.cfg` stops both of A's clocks during a suspend with no notice, with the lease capped at the act bound. The calendar clock is corrected after the resume, before A acts. The two-clock check then voids the lease, so `OneHolder` holds. It runs at four ticks; its one-clock liar fails at three.
- `MissionClaimLeaseAssumesA2b.cfg` is the same trace with no correction. It must fail `OneHolder`: no lease protects against every clock stopping without a notice, so that is an assumption (A2b). Its companions must pass `OverlapBound`: `MissionClaimLeaseAssumesA2bBound.cfg` with the lease capped, and `MissionClaimLeaseAssumesA2bBoundUncapped.cfg` with leases of one and three ticks, as on a host marked suspend-safe. The overlap is the lease remaining after the resume plus the act bound. That counts the larger of the lease held at the resume and one from an answer that arrives after it, so it is up to twice the act bound on a host that is not suspend-safe.
- `MissionClaimLeaseCalendarJumps.cfg` sets the calendar clock forward or back by up to two ticks, once, and `MissionClaimLeaseMarginsAtTwo.cfg` sets the act bound, the drift, and the servers' disagreement all at two ticks. Both must pass.

The tolerance between the two clocks decides no run of this model. Either clock inside the lease, running within its rate bound, already bounds the lease in real time, so a loosened tolerance would pass. It detects a clock that breaks its rate bound, which A2b excludes.

`MissionClaimChain.tla`: the claim chain at the relay. Hosts A (where the mission was made), B, and X, and the person's phone. The app keys are a capability the phone holds and A may be granted, and either may lose it. Removing a device also removes the devices it added, and A itself may be removed. Each version is a conditional append on the head it names, and authority is checked when a version is appended or a request is used, against the group as it is then:

- the first version is signed by A;
- a release is signed by the holder, caused by the person's "move now" or by a move request;
- a claim is signed by the host the release names or by the releaser;
- a force is signed by an active member holding the app keys.

A move request names a target and the chain length the person saw. The holder uses it only at that length, before it is cancelled or expires, only once, and only while its signer is an active member with the app keys. The relay accepts an owned row only from the head's holder, at the head, while it is an active member. A requirement a session wrote never causes a move. Bounds: three versions (four by hand, below), one move request; the liars run at four.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `ChainOrder` | Each version number is taken once | an append not conditional on the head |
| `CreateByOrigin` | The first version is signed by the host where the mission was made | any host may create |
| `ForceByKeyHolder` | Every force was signed by an active member holding the app keys when it was appended | the app keys not checked at a force |
| `HoldersByRule` | Every holder after the first follows from the rules: a claim by the host its release names or the releaser, or a force by a key holder | any member claims after a release; a member claims over any head |
| `RequestOnce` | A move request causes at most one release, only at the length it names, never after a cancel or its expiry, and only while its signer holds the app keys | the length not checked; a cancelled or expired request used; the signer checked only when it signed |
| `NoSelfMove` | No move is caused by a requirement a session wrote | a session's requirement moves the mission |
| `RemovedHoldsNothing` | The relay accepts no owned row from a removed device | rows accepted from a removed device |
| `RowsOnlyAtHead` | Every owned row the relay accepts is pushed at the head claim | rows accepted at a stale claim |

Not modelled:

- other suspicions that void a lease (a late tick, a wake notice, a network change), which can only stop acts;
- effects carried across a forced move;
- a second force or a host's return after a force;
- restoring a store from a backup;
- root's later acts;
- a device kept out of a removal's cascade, a replaced device, and re-founding (carrying claims across a re-founding is not settled);
- liveness.

### 7. The carry across a forced move (`MissionCarry.tla`)

Host A holds a kept mission. The person forces it to host B, and may force it again, from B to host C, before the first move has settled. A forced-away host does not know of the force at once. It may go on acting until it learns of the force or its lease ends; after that it only reports. The model checks one part at a time: a timer whose firing plans an outside effect, or one question the person answers. The two parts share no guard except a clean park, so checking each alone is sound, and running them together multiplies the states.

**What crosses.** The holder pushes carries (snapshots of the timer, the effect rows, and the question) and intents (one per started effect, with its one result) to the relay. The relay accepts an owned row only from the head's holder; at a stale claim it accepts only result reports and late reports. A force names the newest carry the relay holds, and the new holder imports it with the intents of every claim from that carry's claim to the forced claim:
- an intent with a result gives that result;
- an intent without a result gives `unknown`;
- a carried planned row with no intent gives `unknown`, unless a clean park by the forced host, recorded after the carry, says nothing changed since. A planned row kept that way is re-keyed to the new holder's claim.

**On the new holder.**
- Until every earlier holder's lease has ended, the new holder takes only answers and the person's acts. A park ends the parked holder's own lease term, and no other.
- A timer that came due while another holder's lease ran, up to the latest lease end of every holder since the fenced carry, may have fired there. The new holder fires it only after the person's `run_now`.
- A carried open answer is put to the person only when the relay served it to an earlier holder during that holder's lease, and the step on it would start an outside effect or reach a child. Otherwise it is applied without asking: the old holder's local state is thrown away, so a second application changes nothing outside. The relay serves no new entry to a forced-away host.
- An unknown row is resolved by its intent's result under any claim, or by the person. While a row is unknown, no other row for the same effect starts.

The header lists the assumptions; each is assumed, not proved. The one tying the model to the lease model is one holder: a forced-away host stops acting by its lease end, and the new holder starts unattended work only after that end. That needs clocks that do not stop unannounced. With a clock that froze and was not corrected, a double run within the lease model's stated overlap remains possible. For two forces, the model also assumes that the second force's stamp covers the first holder's lease.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `NoDoubleEffect` | The effect is carried out at most once, plus the person's explicit retries and `run_now` confirmations | a carried timer fired inside another holder's window without asking; a carried planned row kept planned without a park; an effect started while another row for it is unknown; a forced-away host acting after its lease end; a parked holder's stamp replacing every earlier holder's lease term; a timer window ending at the last holder's lease end; a clean park speaking for every holder's tenure |
| `NothingLostSilently` | An import never drops a row an old holder planned, started, or recorded at the relay | a carried planned row dropped; only the forced claim's intents read after a second force |
| `ResultNotLost` | A result a host observed stays at the relay, or with a host that will report it | a forced-away host's late reports thrown away |
| `NoStaleWrite` | The relay accepts nothing a forced-away host writes after the force, except result and late reports | a carry accepted from a forced-away host; an intent accepted at a stale claim |
| `NoStaleEffect` | No effect starts under a key of another claim | a re-kept planned row keeping the old holder's key |
| `AnswerOnce` | An outward step on the answer runs at most once, plus the person's confirmations | the answer applied to a question that is not open; the new holder never asking; asking only about an answer served after the fenced carry; the relay serving a forced-away host |
| `ImportAsFenced` | The new holder imports exactly the carry the force names, no newer and no older | a late carry accepted and imported; an older carry imported |

`ResultNotLost` checks that a result is kept until the relay holds it. That the holder then resolves its unknown row from it is liveness, which only the witness for a late report shows.

Each `MissionCarryWitness*.cfg` names a run that must be reachable, so each must fail its witness:
- a second force after which the last holder carries the effect out;
- an imported unknown resolved by the old holder's late report;
- the effect carried out twice, the second time on the person's `run_now`;
- the new holder firing the timer without asking;
- a carried planned row imported unknown;
- a carried planned row kept by a clean park, re-keyed, and carried out by the new holder;
- a forced-away host's intent refused and kept for a late report;
- the import of a carry the old holder pushed;
- the answer applied on the old holder before it learned of the force;
- the answer applied on the new holder after the person confirmed it;
- an old holder that never pulled the answer, and the new holder applying it without asking;
- an old holder that pulled the answer whose step is not outward, and the new holder applying it without asking;
- an old holder that was served the answer and parked clean, and the new holder applying it without asking.

Bounds:

| Configuration | Part | Forced moves | Carries pushed |
| --- | --- | --- | --- |
| `MissionCarry.cfg` | the timer | one | two |
| `MissionCarrySecondForce.cfg` | the timer | two | none |
| `MissionCarrySecondForcePush.cfg` (by hand; CI runs its park liar at these bounds) | the timer | two | one |
| `MissionCarryAnswer.cfg` | the question | two | two |

Not modelled: an orderly move, a host's return, crashes (they are in the step model), more than one effect or question, and liveness. A person at the old host's keyboard may act there after its lease; that is the person's own double act, and the model blocks it. A displaced holder's late reports applied as one batch, so that a step depending on an earlier result waits for the batch to end, and a child's start in flight on the old host, are checked in section 8.

### 8. The late batch of a displaced holder (`MissionLateBatch.tla`)

Host A holds a kept mission, and its newest carry holds two planned starts: an outside effect x, and the start of a child session named k. The person forces the mission to host B, and may force it again, to host C, while A's batch is incomplete. A is cut off. Until a relay route answers it with the notice, A may go on: it starts x, steps on x's result (which starts a dependent effect y), and starts the child, whose start is in flight until the session wrapper starts it or refuses. Before the force, A may also push x's result, and it may park.

**The batch.** When A receives the notice, it stops stepping and builds its late batch in the same transaction. The batch has one item per effect A started whose result the relay lacks, and y's item names x as the result its step consumed. An act in flight gets an item without a result. A sends the end mark, with the count, when the batch is built, and the items in any order; it may be cut off part-way and resume. The item set is fixed at the mark. An item sent without a result may get its result once afterwards; otherwise it is imported as unknown. The relay checks this: it accepts one update per item, from the device that held the claim. The relay marks the batch complete only when the number of items it holds matches the count, and serves it to the head's holder only then, as a whole. A lone report at the stale claim is refused with the notice.

**On the new holder.** It imports the carry, with x and the child start as unknown, or x as ok when A pushed its result. It applies a complete batch in one transaction: each item resolves its row or, when the person resolved the row already, is listed in `claim_fork`. A later result update does the same. On x's result its mission takes an outward step (it plans y) and an inward step (it changes only the mission's own state). The rules:
- On a result that did not come in the batch (one reported before the force, or the person's `it_happened`), while the batch is incomplete, the outward step waits for the complete batch or asks the person; the inward step proceeds. The wait is released only when every holder displaced since the fenced carry has parked clean or delivered its complete batch; after two forces, one clean park is not enough. If a displaced holder never returns, the person is asked, so nothing waits for ever; that is liveness, which the model does not check.
- What stops y being planned twice is the batch's record of the step that consumed x's result. y's own row is a second line of defence, as strong as the kernel's refusal, which holds only while the row is unknown.
- The child k starts again only when no row for that name is unknown.

**On the forced-away host.** Every relay route it can call answers it with the notice only: a sync pull or wake frame, a row, entry or blob fetch, an answer delivery, a lease renewal, a park, and an owned-row push.

The model is tied to the carry model by assumption, not by composing the two state spaces. Each assumption is named in the header, with a liar that drops it:
- the carry model's import rules, which the carry model checks;
- the set of items is fixed when the batch is built, because the displaced holder steps nothing after it;
- the relay accepts a batch, or a result update, only from the device that held the claim.

The lease model's one-holder assumption is not needed here: every outward step the new holder takes on what the old holder may have done waits for its complete batch, a clean park, or the person.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `BatchAtomic` | No step of the new holder sees part of a displaced holder's batch | a complete batch applied item by item; a lone report at the stale claim accepted |
| `DependentNoDuplicate` | The new holder does not carry out y again without the person | an outward step on a result from outside the batch without waiting; any park releasing the wait; after two forces, the first holder's clean park releasing it; the consumed mark ignored; the old holder stepping after it built its batch; another device's batch for the claim accepted |
| `IncompleteHeld` | No item of an incomplete batch resolves a row or reaches a step | a held, incomplete batch applied; a batch completed without checking the count |
| `ResultNotLost` | An outcome the old holder observed stays with it until it is in its batch or its result update, or is at the relay; every item of an applied batch resolved its row or is listed in `claim_fork` | after a second force, only the forced claim's batch applied; an item for a row the person resolved dropped; an act abandoned with its item sent without a result, with no update, that lands anyway |
| `ChildStartBlocked` | The child starts at most once, plus the person's `it_did_not`, and its name is not used again while a row for it is unknown | the child started while the old start is unknown; a start in flight reported failed; a second result update accepted; a result update from another device accepted |
| `NoticeOnly` | A forced-away host gets only the notice, on every route | one liar for each route class: pull, fetch, answer delivery, lease renewal, park |
| `NoAutoDuplicate` | The carry model's property, here for x | a carried planned row imported planned |

Two guards are checked only by their ghosts in this shape, and the header says why: refusing a lone report, and the notice on each route. The two `IncompleteHeld` liars also fail `ResultNotLost`. The header also lists two surviving mutants with their reasons.

Each `MissionLateBatchWitness*.cfg` names a run that must be reachable, so each must fail its witness:
- a three-item batch applied at once;
- a batch showing x not consumed, after which the new holder runs y;
- a result reported before the force, where the person is asked and y runs on `apply_here` before the batch;
- an inward step on such a result proceeding before the batch;
- a clean park releasing the outward step before the batch;
- after two forces, A's clean park and B's batch together releasing C's step;
- a batch cut off part-way, a second force, then completed and applied by C;
- an item for a row the person resolved, listed in `claim_fork`;
- a start in flight at the end mark that lands, with its result update resolving the row;
- a refused start, after which the new holder starts the child;
- the old holder learning of the force and its batch completing.

Bounds: one dependent pair and one child. `MissionLateBatch.cfg` has one forced move. `MissionLateBatchRelease.cfg` has two, with A parking first and B acting before the second force, without the child. `MissionLateBatchSecondForce.cfg` has two with the child, without the park, B's acts, and the inward step; it runs by hand, and CI runs its liar and witness. After a second force, B's batch is one step that completes, holding y when B ran it; B does not park. The end mark's hash, a prompt reference, and entries served but never consumed are not modelled, and resolving a row is liveness.

### 8. Sync and devices

`SyncMerge.tla`, `ClockSkew.tla`, `ClockRepair.tla`, `OwnRecord.tla`, `Removal.tla`, `GroupChain.tla`, and `GroupRecovery.tla` model the sync merge, clock skew and its repair, a host's own record, the removal freeze and re-judging, the device group as a chain with its re-founding, and the change of a lost recovery key that waits. `tamarin/join.spthy`, `tamarin/group.spthy`, and `tamarin/recovery.spthy` prove the device join, the group's removal and epoch, and the recovery key's change and proof session against a relay that controls the network. Configurations marked `Expected to fail` are counterexamples, mutants, and witnesses that must fail. See [`sync-models.md`](sync-models.md).

## Running locally

### Compare observations for a rule

Count how many times a receiver applies a Mission prompt after a restart. Both a single application and a duplicate can end with a successful receipt.

```bash
python3 -IB specs/observe.py plan --base origin/main
python3 -IB specs/observe.py plan --base origin/main --preserve
python3 -IB specs/observe.py run journal.unknown-no-repeat
```

Expect one application in `recovery` and two in `forced_requeue`. The second database deliberately permits a retry. Each result includes the states before and after expiry and the late receipt. The receiver counts applications by effect key without copying the prompt or key into the report.

Each file in [observations](observations/) names one statement by its filename. Keep the rule text in vapor-spec. Choose an applicable component, name the test, and record the observable answers, including a case that catches a wrong implementation. List the test and any independent models or comparators in `sources`. Describe what the comparison covers and leaves open. Keep commands in [observe.py](observe.py). A missing test, duplicate record, or different answer fails the run.

`plan` shows which statements, answers, and observer sources changed. Use `--preserve` to run the comparison that CI requires across all jobs. Each rule keeps its job and its prior answers for the same statement version. You can add cases and fields. To change an answer, show the smallest input that separates the two results and update the rule version in vapor-spec first. CI reads the comparison code from the pull request base when that revision contains the reader.

Set `max_cost` for repeatable counts, such as calls to an interpreter. The checker compares answers before costs. A count above the limit fails. A lower count asks you to record the improvement in the case file. The base comparison rejects a raised or missing limit, even across rule versions.

For `plugin.region.compose-data`, the test compares 100 session icons with individual TypeScript calls. The batch uses seven calls. Editing the renderer under the same plugin ID must change the size and use the interpreter. Record elapsed time separately with the hardware, build, and sample count.

For a saved result, use a clean checkout and write outside the tree. Use the same selection for both commands.

```bash
report="$(mktemp)"
python3 -IB specs/observe.py run --job fast --json > "$report"
python3 -IB specs/observe.py check --job fast < "$report"
```

CI saves one `observations-<job>` artifact per participating job for seven days. Each report covers that job on its integration commit. A skipped job supplies no result. To compare a downloaded report with a trusted checkout, fetch the integration commit into that repository without switching to it. Set `INTEGRATION_SHA` to its full ID from the CI run and `report` to the extracted JSON path.

```bash
python3 -IB specs/observe.py check --job fast --host x86_64-unknown-linux-gnu --commit "$INTEGRATION_SHA" < "$report"
```

This comparison reads candidate files as data. It rejects changed expectations, source digests, and rule meanings. A pin update that leaves these inputs unchanged can pass. The report must match the candidate commit, tree, and spec pin. Verify the run and artifact origin separately. A matching JSON file alone cannot establish who executed a test. For verifier changes, inspect `plan --base`, review the change, and replay the cases. Cumulus checks citations and the spec pin separately.

### Trace validator
Run the built-in self-test suite (zero external dependencies, Python 3 only):
```bash
python3 specs/validate_trace.py --self-test
```

For a rotation file, pass the producer's step count. A correct prefix alone cannot expose a missing suffix. Use one count per file. Each line must be a complete `RotationObservation` with the input, before and after state, effects, typing flag and queued prompt bodies. A bare `TraceEvent` omits required evidence. Use synthetic inputs only. Mission files identify themselves on the first line and use a separate validator.

```bash
python3 specs/validate_trace.py --expected-steps 4 commit.jsonl
python3 specs/validate_trace.py mission.jsonl
```

To generate and check the fixed Rust histories with the pinned TLC jar, run

```bash
export TLA2TOOLS_JAR="$(python3 specs/tla2tools.py)"
python3 -B specs/rotation-replay.py
```

The recorder also takes plans on standard input. Each line starts a new synthetic session. The three digits mean the original is limited, its transcript advanced, and its quota renewed, in that order.

```bash
printf '%s\n' 'limit grant timeout cross admit 010' | cargo run --locked -q -p vapor-core --example rotation_traces -- --plans
```

In this case the first replacement times out and the second comes from another provider. The original has recovered and made progress. The last effects retire the untouched replacement and keep the original active. Change `010` to `100` to commit the switch.

The Python validator checks effects, exclusions, lease identity, typing, and queue order across the generated histories. For the fixed histories, TLC checks each observed prefix against both the named action and `Next`. One reducer input can include a separate staging or finalization step. A corrupted target, disposition or retry result must stop at the expected cursor. Missing and duplicate effects fail the observation check before a normal history reaches the model.

### Combined check script (trace validator and TLC)
```bash
bash specs/check.sh
```

The definition model at three changes is too slow for every pull request (about 11 million states, about 3 minutes on a 4-core runner) and the weekly job runs only the heavy sets, so run it by hand when that model changes:
```bash
cd specs && meta="$(mktemp -d)" && java -XX:+UseParallelGC -cp ~/.local/share/tla2tools.jar \
  tlc2.TLC -deadlock -workers auto -metadir "$meta" \
  -config MissionActorDefinitionThreeActs.cfg MissionActorDefinition.tla; rm -rf "$meta"
```

The same holds for these configurations, each run the same way with its module:

| Configuration | Module | What it adds |
| --- | --- | --- |
| `MissionActorStepTwoCrashes.cfg` | `MissionActorStep.tla` | two crashes instead of one |
| `MissionClaimLeaseSixTicks.cfg` | `MissionClaimLease.tla` | the base at six ticks with two requests (about 3 minutes on a runner) |
| `MissionClaimLeaseTwoClockCorrectedTwoRequests.cfg` | `MissionClaimLease.tla` | the corrected calendar with two requests (about 8 minutes on a runner) |
| `MissionCarrySecondForcePush.cfg` | `MissionCarry.tla` | two forces with one carry pushed, every invariant (about 2 minutes on a runner); in CI its park liar runs at the same bounds |
| `MissionActorDecideTwoAsks.cfg` | `MissionActorDecide.tla` | two Decisions asked instead of one |
| `MissionLateBatchSecondForce.cfg` | `MissionLateBatch.tla` | two forces with the child, every invariant |
| `MissionClaimChainFourVersions.cfg` | `MissionClaimChain.tla` | four versions instead of three |

Install the pinned checker and run it locally with Java on your path.

```bash
jar=$(python3 specs/tla2tools.py) && TLA2TOOLS_JAR="$jar" bash specs/check.sh
```

The installer verifies the SHA-256 of the TLA+ project's versioned Open VSX package and of its `extension/tools/tla2tools.jar` before writing `~/.local/share/tla2tools.jar`. The jar matches the original upstream build at `ee917f66`. The upstream v1.8.0 prerelease replaces its assets on subsequent builds. [Original TLC build](https://github.com/tlaplus/tlaplus/actions/runs/47610177947/job/145965117398), [upstream extension publication](https://github.com/tlaplus/vscode-tlaplus/actions/runs/47614144278/job/145970371967), [versioned package](https://open-vsx.org/extension/tlaplus/vscode-ide/2026.12.60542).

## Running in CI

With `CI=true`, `specs/check.sh` verifies the cached or explicitly supplied jar on each run and installs the pinned copy on a cache miss. The regular matrix splits `main` into `main-sync`, `main-sync-guards` and `main-mission`. The last job also runs the Rust replay once. The larger sync configurations run in separate advisory jobs.

The [Tamarin runner](tamarin/check.sh) checks a complete report for each selected theory and its expected outcomes. [Lean](../proofs/check.sh) checks the protected theorem signatures as well as their dependencies and runs the Rust comparison with the built executable. The [Kani runner](../scripts/check-kani.py) checks the named proofs, successful assertions and reachable examples. A selected job that fails, is cancelled or is skipped blocks the required check.
