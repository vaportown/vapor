# Check the session and notification rules

Run the model checks from the repository root with Java and Python 3 installed. The first run downloads the pinned TLC package. The installer verifies its digest before use.

```sh
bash specs/check.sh
python3 -B specs/rotation-replay.py
```

[The runner](check.sh) checks each model and then runs configurations that must fail. It looks for the expected property and the steps that expose the fault. A crash or an unrelated counterexample fails the check.

## Switching at a limit

[InPlaceRotation](InPlaceRotation.tla) follows the original client and a replacement from admission through the last limit check. The safety run checks that queued prompts survive and that a replacement which received input becomes active or gets released with its input. Retiring that replacement must violate `KeepTypedReplacement`.

[The progress run](InPlaceRotationProgress.cfg) lets a failed slot be reused. With a finite set of candidates and a response to each enabled operation, the search must commit or withdraw. Letting the same failed candidate back in exposes a retry cycle. This gives no bound on elapsed time.

[The replay](rotation-replay.py) compares the model with the Rust transitions. Keep the inputs fixed when changing the implementation and report the first differing step.

## Taking and returning a login

[PoolLease](PoolLease.tla) tracks lease tokens, deadlines, and how many sessions hold each login. During a switch the caller can hold a serving lease and a staged one. Promotion must release the old destination. A lease that reaches its deadline must stop counting.

The witness configurations force TLC to find a renewal that extends a deadline and a promotion that changes the serving lease. The faulty configurations keep both leases or retain an expired one. See also the [Rust and Lean comparison](../crates/vapor-core/tests/lean_oracle.rs).

## Answering a question once

[NotificationRecord](NotificationRecord.tla) interleaves reports, retries, answers, and resolution. A request ID belongs to one writer. An answer must match the record version it names, and a resolved record cannot change. The faulty configuration lets a second writer take the same request ID.

The checks cover the states reachable under the bounds in the configuration files. Use the Rust tests for parsing, storage, process failures, and interaction with Rex.
