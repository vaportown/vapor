# Sync and device models

These models were written before the sync and device code exists. They state what the code must do, and they found places where the design must change. TLC model-checks the TLA+ models and Tamarin proves the symbolic ones. Both run in CI.

## Running them

```bash
bash specs/check.sh              # every TLA+ model, the trace validator
bash specs/tamarin/check.sh      # the Tamarin proofs (Linux x86_64)
```

`specs/check.sh` needs Java 11 or later and `tla2tools.jar` v1.8.0. Pass `TLA2TOOLS_JAR=/path/to/tla2tools.jar` or put the jar in `~/.local/share/`. In CI the script downloads the pinned release and checks its SHA-256.

`specs/tamarin/check.sh` downloads Tamarin 1.12.0 and Maude 3.5.1 into `~/.cache/vapor-tamarin` and checks their SHA-256 first. On another platform, set `TAMARIN` to a `tamarin-prover` binary and `MAUDE_DIR` to a folder holding `maude`.

Each run takes under a minute on a laptop.

A configuration whose first line reads `Expected to fail` is a counterexample kept on purpose. `check.sh` requires it to violate its named invariant and prints the trace. A change that makes one pass hides the failure: move it to the passing list only when the design adopts the fix.

## The relay, as the models see it

In the TLA+ models the relay is faulty but cannot forge sealed data. It withholds, delays, duplicates, and reorders items, and it splits a change into its fields. In the Tamarin models the relay is the network attacker: it reads, drops, replays, substitutes, and builds messages from what it knows, and it may hold any leaked key.

## TLA+ models

| Model | What it covers | Abstracted away |
| --- | --- | --- |
| `SyncMerge.tla` | The relay's row merge, field by field: fence, stale fence, fence advance, delete clock, stamps, and the larger value on a tie | Untracked columns, append-only tables, canonical JSON (values are integers) |
| `ClockSkew.tla` | Clocks ahead, the skew bound, holding, bounded adoption, the per-person flag, and released clients beside new builds | Counter and device parts of a stamp, more than one field |
| `ClockRepair.tla` | The repair stamp for stamps that already run ahead | Clocks after the repair |
| `OwnRecord.tla` | A host's own prompt, folder, and terminal session name, while the legacy record stops carrying them; the relay's scrub | The other fields of the record |
| `Removal.tla` | What a removed device can write after its removal, signatures judged at the data's stamp, the removal freeze, and old-epoch writes | Signatures themselves, more than one removal |
| `GroupMerge.tla` | Merging a fork of the signed group state over any number of heads, and epoch names | Signatures, capabilities, the recovery key, merges of merges |

### Properties

- `SyncMerge`, `Converge`: two replicas that received the same items show the same rows, in any order. Result: holds for the sealed shapes (shared rows at fence 0, owned rows with one value field).
- `SyncMerge`, `NoLostUpdate`: a field changes only to a write that sorts later.
- `ClockSkew`, `Converge`: devices that received the same writes, with nothing held, show the same value.
- `ClockSkew`, `LaterEditWins`: every write wins over each write its device had seen, so an edit made after another is never lost.
- `ClockSkew`, `ReleasedPushUnchanged`: the relay accepts every push from a released client, as it does today.
- `ClockRepair`, `RepairConverges`: replicas that repaired and received the same writes show the same value.
- `ClockRepair`, `RepairKeepsOrder`: the repair keeps the order of the writes it rewrote.
- `OwnRecord`, `OwnRecordKept`: nothing from the relay overwrites a host's own value. For a new build this holds against a relay that lies. For a released host it holds against a relay that follows its own rules, which is today's trust.
- `OwnRecord`, `ScrubHolds`: once the relay has blanked a field, it stays blank.
- `Removal`, `NoPostRemovalData`: after a removal, no member accepts data the removed device made after it.
- `Removal`, `ValidAtStamp`: data the device wrote while it was a member stays valid after its removal.
- `Removal`, `NoSilentEpochDrop`: an old-epoch write stamped past the removal is refused to the writer's face, which re-seals it; it is never stored and then dropped.
- `Removal`, `Converge`: members that received the same items show the same fields.
- `GroupMerge`, `StolenStaysOut` and `NoRevival`: a removal signed by a trusted member holds after the merge.
- `GroupMerge`, `RemovalsStick`: so does a removal by a device a trusted member added.
- `GroupMerge`, `NoAddByRemoved`: a device added by a signer removed on another branch stays out.
- `GroupMerge`, `OnlyTrustedRemove`: a trusted member leaves only through a removal a trusted device signed.
- `GroupMerge`, `SeenAddStands`: an addition that every removal of its signer had seen stays.
- `GroupMerge`, `NoSilentEpochDrop`: data sealed on one branch opens for every member left after the merge.

Bounds: `SyncMerge` explores every order of its 10 items; `ClockSkew` 3 writes, 3 devices, and 3 ticks; `Removal` 3 items, 3 ticks, and 2 fences; `GroupMerge` every tree of 3 versions over 5 devices (4 versions also pass, in 45 s).

### Counterexamples kept, and the proposed fixes

Each is a proposed design change unless the design already made it.

| Configuration | Fails | Trace | Proposed fix |
| --- | --- | --- | --- |
| `SyncMergeLegacyFence.cfg` | `Converge` | A fence-2 write to field a arrives before a fence-1 write to field b, which is refused; the other order keeps both | None for sealed rows. Say that the merge is order-free only for the sealed shapes |
| `ClockSkewAlways.cfg` | `LaterEditWins` | A released client writes at a far stamp; a new build holds it, then writes below it | Holding only where the relay announced the flag (made) |
| `ClockSkewFlagWithReleased.cfg` | `LaterEditWins` | The flag turns on beside a released client; its clock jumps; a new build holds its write, then writes below it | The flag also waits until no released client of the person remains |
| `ClockRepairAsWritten.cfg` | `RepairConverges` | Replica a keeps the later far write and drops the earlier; after the repair, b gets them in the other order and the tie at R picks the earlier one | Rewrite to `R + Bound` and keep the original stamp as the next key; replicas then agree whatever they dropped |
| `OwnRecordScrubTie.cfg` | `ScrubHolds` | The scrub blanks a field; a released host's next push carries the old value at the same stamp and wins the tie | The relay records what it blanked and refuses non-blank values at or below it (made) |
| `RemovalAtStamp.cfg` | `NoPostRemovalData` | After the removal, the removed device signs a value stamped before it, and members accept it | A freeze in the removal version (made, as below) |
| `RemovalFreezeMax.cfg` | `NoPostRemovalData` | The freeze by highest stamp: the removed device signs a value at that stamp with a higher counter, or an owned-row revision with a higher fence | The removal version commits to a digest of the removed device's rows the remover holds; only those stay valid |
| `RemovalNoRejudge.cfg` | `Converge` | The relay holds back the removal; B accepts a forged value, then learns the removal and keeps it | On applying a removal, a member judges again every row the removed device signed |
| `RemovalAckThenDrop.cfg` | `NoSilentEpochDrop` | B, offline across the removal, writes under the old epoch past the bound; the relay stores it | Refuse it with `epoch_stale` (made) |
| `GroupMergeTwoHeads.cfg` | `StolenStaysOut` | Stolen Z removes B; B removes stolen R; B's version is void, so R stays | Never void a removal (made) |
| `GroupMergeTwoHeadsRevive.cfg` | `NoRevival` | Z removes R; on that branch R adds X; A removes B below it; voiding R's branch revives B | Never void a removal (made) |
| `GroupMergeEpochNumber.cfg` | `NoSilentEpochDrop` | Two branches each remove R and make two keys under epoch 1 | Name epochs by version hash and reseal branch keys at the merge (made) |
| `GroupMergeProcedure.cfg` | `OnlyTrustedRemove` | Stolen R adds X; B removes R; on R's branch X removes B. X counts because a counted version added it, so B is removed although X's own addition is void | Count a device's removals only when its own addition stands |
| `GroupMergeProcedureSeenAdd.cfg` | `SeenAddStands` | R adds X; on another branch B removes R after the fork; X is void although no member removed it on R's branch, and a linear history would keep it | Void an addition only when a removal of its signer did not descend from it |

`GroupMerge.cfg` runs the proposed rule (`Rule = "concurrent"`), which passes every property above. The design's procedure in eight steps passes every property except the last two rows.

## Tamarin models

`tamarin/join.spthy` models the join in both modes. In code mode N commits to its key and a nonce, A answers with its nonce and head, N reveals, and a person confirms on both screens only when the codes match. In QR mode A shows its key, nonce, and head in a QR code, and N answers with a MAC under A's nonce. Lemmas, all proved:

- `join_possible`, `join_possible_qr`: both modes can complete.
- `add_needs_both_confirmations`: A adds a key only after the person confirmed on A and on the device that holds that key.
- `relay_key_never_added`: every key A adds belongs to a device, never to the relay.
- `joined_agrees_with_approver`: N joins only after confirming, and then it holds A's key and head.
- `epoch_key_secret`: the epoch key sealed to the new device stays secret unless a device key leaked.

`tamarin/group.spthy` models the group chain. Devices A, B, and R start the group with a recovery key; R may be stolen. Lemmas, all proved:

- `no_member_without_a_person`: without a leaked key, every device a member accepts is one the person added.
- `removed_cannot_add`: a device does not accept a version the removed device signs on top of its removal.
- `recovery_key_not_swapped`: unless the recovery key leaked, a device takes a new recovery key only when the person made it.
- `recovery_two_changes`: the recovery key makes only its two changes.
- `removed_cannot_read_new_epoch`: the epoch key made at a removal stays secret with the removed device's key leaked.
- `no_rollback`: a device never moves its head back to a version it has left.
- `removal_possible`, `rotation_possible`, `recovery_join_possible`: each path can complete.

### The 20-bit code

The symbolic model treats the code as a full hash, so two codes match only when every input matches. The code the person compares keeps 20 bits, and a symbolic model cannot show what truncation costs. The argument for the gap, with the hash as a random oracle:

A relay in the middle plays N to A and A to N. To N it must send a nonce `rA'` before N reveals `rN`, which N committed to first. To A it must send a commitment `C'` before A reveals `rA`. So whichever side the relay completes first, the code on the other side depends on a 128-bit nonce the relay fixed its own values against before seeing. That code is uniform over 2^20 values and independent of the first, so the codes match with probability 2^-20 per attempt. Each attempt needs a person to start a new join and confirm on both screens, and a relay that tries k times succeeds with probability at most k times 2^-20. QR mode carries the whole nonce and keeps no short code.

## What the models do not cover

- Merges of merge versions, duplicate merges kept by lower hash, and capabilities.
- The co-signature an active member adds to a recovery rotation, and recovery joins that wait for a member's approval.
- Incarnations, the push counter, and the person's restore-or-copy answer.
- Watermarks, the mirror, `legacy: off`, derived-text settings beyond one row, and search.
- In Tamarin, forks: each device follows one chain, and that a removal holds on every later version is the model-checked `GroupMerge` property, not a proof.
- Liveness: the models check safety; a relay that withholds forever is out of scope.
