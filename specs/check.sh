#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The configurations that take minutes, each with the set that runs it. They
# are run by hand (TLA_SET=<set>), one set at a time, at the bounds and with
# the times in sync-models.md; CI runs "main", where a cheap expected failure
# of each stands in for them.
HEAVY=(
    "group GroupChain.tla GroupChain.cfg"
    "group-ar GroupChain.tla GroupChainAR.cfg"
    "group-puppets GroupChain.tla GroupChainPuppets.cfg"
    "liar GroupChain.tla GroupChainLiar.cfg"
    "liar-ar GroupChain.tla GroupChainLiarAR.cfg"
    "liar-split GroupChain.tla GroupChainLiarSplit.cfg"
    "removal Removal.tla Removal.cfg"
    "removal-kept Removal.tla RemovalKept.cfg"
    "removal-kept Removal.tla RemovalRejudge.cfg"
    "removal-liar Removal.tla RemovalLiarSafe.cfg"
    "removal-liar-owned Removal.tla RemovalLiarSafeOwned.cfg"
    "recovery GroupRecovery.tla GroupRecovery.cfg"
    "recovery-other GroupRecovery.tla GroupRecoveryOther.cfg"
    "recovery-liar GroupRecovery.tla GroupRecoveryLiar.cfg"
    "recovery-liar-puppet GroupRecovery.tla GroupRecoveryLiarPuppet.cfg"
    "recovery-timed GroupRecovery.tla GroupRecoveryLiarTimed.cfg"
    "recovery-timed-other GroupRecovery.tla GroupRecoveryLiarTimedOther.cfg"
    "recovery-timed-second GroupRecovery.tla GroupRecoveryLiarTimedSecond.cfg"
    "recovery-order GroupRecovery.tla GroupRecoveryLiarOrderJoin.cfg"
    "recovery-join GroupRecovery.tla GroupRecoveryJoin.cfg"
    "removal-keep0 Removal.tla RemovalKeep0.cfg"
    "group-puppet-refound GroupChain.tla GroupChainLiarPuppetRefound.cfg"
    "group-held-liar GroupChain.tla GroupChainHeldLiar.cfg"
    "sync-expected GroupChain.tla GroupChainCaps.cfg"
    "sync-expected ClockSkew.tla ClockSkew.cfg"
    "sync-expected ClockSkew.tla ClockSkewRelayTime.cfg"
    "sync-expected GroupChain.tla GroupChainLiarRefound.cfg"
    "sync-expected GroupChain.tla GroupChainHeld.cfg"
    "sync-expected GroupChain.tla GroupChainBadBox.cfg"
    "sync-expected GroupChain.tla GroupChainLiarBadBox.cfg"
    "group-caps-liar GroupChain.tla GroupChainCapsLiar.cfg"
)

# Expected failures run by hand with a heavy set, each with that set:
# set|module|config|property|pattern, as in FAIL below.
HEAVY_FAIL=(
    "removal-keep0|Removal.tla|RemovalKeep0NoAsk.cfg|RejudgeConverges|<Tick.*<GetRemoval.*<Apply"
    "removal-keep0|Removal.tla|RemovalKeep0AskEmpty.cfg|RejudgeConverges|<Tick.*<Apply"
    "removal-keep0|Removal.tla|RemovalKeep0OneTime.cfg|RejudgeConverges|<Tick.*<Apply.*<Next.*<Deliver"
    "removal-keep0|Removal.tla|RemovalKeep0Dropped.cfg|RejudgeConverges|<DropSet"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryLiarSecondPending.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch\\(\"P\"\\).*stopped = \\[P \\|-> TRUE\\]"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryConfirmReplaces.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"confirm\".*<Fetch"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryRefoundClears.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"refound\".*<Fetch"
    "recovery-liar|GroupRecovery.tla|GroupRecoveryLiarReachTwoHeld.cfg|NeverTwoHeld|<Fetch"
    "recovery-order|GroupRecovery.tla|GroupRecoveryBarredRows.cfg|EarliestHeldWins|<Join.*<Fetch\\(\"N\"\\)"
    "group-puppet-refound|GroupChain.tla|GroupChainTargetOnlyHold.cfg|RemovedGetsNoLaterKey|<ThiefSign.*<Prepare.*<PostRefound.*<FetchLiar"
    "group-puppet-refound|GroupChain.tla|GroupChainLiarPuppetReachHeld.cfg|NeverPuppetHeld|<PostRefound.*<FetchLiar"
    # The expected failures of the sync models, in a job of their own.
    "sync-expected|Removal.tla|RemovalFreezeMax.cfg|NoPostRemovalData|late \\|-> TRUE"
    "sync-expected|Removal.tla|RemovalNoLink.cfg|HonestRowsKept|<Forge.*<Write\\(\"R\".*<Remove"
    "sync-expected|Removal.tla|RemovalLiar.cfg|HonestRowsKept|<Forge"
    "sync-expected|Removal.tla|RemovalKeepReplaced.cfg|RejudgeConverges|<Apply"
    "sync-expected|GroupChain.tla|GroupChainLiarRefoundAddedRemover.cfg|AddedRemoverHolds|kind \\|-> \"remove\", sg \\|-> \"P\".*<PostRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoveryRelayTimeOnly.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Report"
    "sync-expected|GroupRecovery.tla|GroupRecoveryDnowOnly.cfg|PreviousKeyHonoured|<ClockJump.*<Report"
    "sync-expected|GroupRecovery.tla|GroupRecoveryRelayDropsPrev.cfg|FinalOnlyAfterReports|kind \\|-> \"confirm\".*<PersonRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoverySecondPending.cfg|PreviousKeyHonoured|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<Fetch"
    "sync-expected|GroupRecovery.tla|GroupRecoverySecondPendingRelay.cfg|FinalOnlyAfterReports|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<PersonRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoverySecondPendingLocked.cfg|NeverLockedOut|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<PersonRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoveryRemovedStopsCounting.cfg|FinalOnlyAfterReports|kind \\|-> \"(remove|refound)\".*kind \\|-> \"final\".*<PersonRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoverySecondPendingSigner.cfg|RecoverySignerEntitled|kind \\|-> \"propose\".*kind \\|-> \"confirm\".*kind \\|-> \"propose\""
    "sync-expected|GroupRecovery.tla|GroupRecoveryJoinAnyRow.cfg|RecoverySignerEntitled|<Join.*<Fetch"
    "sync-expected|Removal.tla|RemovalCounter.cfg|NoPostRemovalData|forged \\|-> TRUE"
    "sync-expected|Removal.tla|RemovalNoDescend.cfg|HonestRowsKept|<Remove"
    "sync-expected|GroupChain.tla|GroupChainPuppetRecovery.cfg|AlwaysRecoverable|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"X\""
    "sync-expected|GroupChain.tla|GroupChainReplay.cfg|RefoundNotReplayed|<PostRefound.*<HonestSign\\(\"P\"\\).*<FetchLiar.*<FetchLiar"
    "sync-expected|GroupChain.tla|GroupChainSoleRset.cfg|AlwaysRecoverable|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"R\""
    "sync-expected|GroupChain.tla|GroupChainRace.cfg|AlwaysRecoverable|<Prepare.*<(HonestSign|ThiefSign).*<PostRefound"
    "sync-expected|GroupRecovery.tla|GroupRecoveryOldFinalRefound.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch\\(\"P\"\\).*stopped = \\[P \\|-> TRUE\\]"
    "sync-expected|GroupRecovery.tla|GroupRecoveryOldFinalSecond.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch\\(\"P\"\\).*stopped = \\[P \\|-> TRUE\\]"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryOldFinalSecondPrefix.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch\\(\"P\"\\).*stopped = \\[P \\|-> TRUE\\]"
    "sync-expected|Removal.tla|RemovalReach.cfg|NeverForgedDelivered|forged \\|-> TRUE"
    "sync-expected|GroupRecovery.tla|GroupRecoveryReachConfirmed.cfg|NeverConfirmed|kind \\|-> \"confirm\""
    "sync-expected|GroupRecovery.tla|GroupRecoveryReachFinal.cfg|NeverFinal|kind \\|-> \"final\""
    "sync-expected|GroupRecovery.tla|GroupRecoveryLiarReachStated.cfg|NeverStatedLieOnChain|<ThiefSign"
    "sync-expected|GroupRecovery.tla|GroupRecoveryReachPrevRefound.cfg|NeverPrevRefound|<PersonRefound.*<Fetch"
    "sync-expected|GroupChain.tla|GroupChainReachRefound.cfg|NeverRefounded|<PostRefound"
    "sync-expected|GroupChain.tla|GroupChainReachThiefFirst.cfg|NeverThiefFirst|<ThiefSign"
    "sync-expected|GroupChain.tla|GroupChainReachKept.cfg|NeverCascadeKept|keep \\|-> \\{\"P\"\\}"
    "sync-expected|GroupChain.tla|GroupChainReachSplit.cfg|NeverSplitShown|<FetchLiar"
    "sync-expected|GroupChain.tla|GroupChainReachAddedN.cfg|NeverAddedN|tgt \\|-> \"N\""
    "sync-expected|GroupChain.tla|GroupChainReachHeld.cfg|NeverHeld|<PostRefound"
    "sync-expected|GroupChain.tla|GroupChainLiarReachOneWay.cfg|NeverOneSided|<Deliver"
    "sync-expected|GroupChain.tla|GroupChainReachBadBox.cfg|NeverBadBoxRefused|bad \\|-> \"P\""
    "sync-expected|GroupChain.tla|GroupChainLiarReachBadBox.cfg|NeverBadBoxRefused|bad \\|-> \"P\""
    "sync-expected|GroupChain.tla|GroupChainReachRset.cfg|NeverRsetByPerson|kind \\|-> \"rset\", sg \\|-> \"P\", co \\|-> \"K0\""
    "sync-expected|GroupChain.tla|GroupChainHeldReachRemovalSeals.cfg|NeverRemovalSealsToHeld|<HonestSign"
    "sync-expected|GroupRecovery.tla|GroupRecoveryLiarPuppetReachConfirmRefused.cfg|NeverPuppetConfirmRefusedAlone|kind \\|-> \"confirm\", sg \\|-> \"X\".*<Fetch"
    "sync-expected|GroupRecovery.tla|GroupRecoveryLiarReachSecondRefused.cfg|NeverSecondProposalRefused|<Fetch.*<Fetch.*<Fetch"
    "sync-expected|GroupRecovery.tla|GroupRecoveryReachFinalAfterRemoval.cfg|NeverFinalAfterRemoval|kind \\|-> \"remove\".*kind \\|-> \"final\""
    "sync-expected|GroupRecovery.tla|GroupRecoveryReachProposerRemoved.cfg|NeverProposerRemoved|<PersonRemove"
)

# TLA_SET picks what to run: "main" (the default: every configuration but
# the heavy ones, with the trace validator), its three CI legs "main-sync"
# (the fast sync models and guards), "main-sync-guards" (the four deeper
# sync guard checks), and "main-mission" (the mission models and the trace
# validator), one heavy set, or "all".
TLA_SET="${TLA_SET:-main}"
SETS="main main-sync main-sync-guards main-mission files all"
for entry in "${HEAVY[@]}"; do
    SETS="$SETS ${entry%% *}"
done
if [[ " $SETS " != *" $TLA_SET "* ]]; then
    echo "TLA_SET must be one of:$(tr ' ' '\n' <<<"$SETS" | sort -u | tr '\n' ' '), not $TLA_SET." >&2
    exit 1
fi

# The heavy job's matrix in the workflow is a copy of the heavy sets above;
# the sync leg fails if the two lists differ, so that no set goes unrun.
if [[ "$TLA_SET" == main || "$TLA_SET" == main-sync || "$TLA_SET" == all ]]; then
    workflow="$SCRIPT_DIR/../.github/workflows/ci.yml"
    matrix="$(sed -n '/^  formal-tla-heavy:/,/^  [a-z]/p' "$workflow" | grep -E '^ +set: \[' | sed -E 's/^ +set: \[(.*)\]$/\1/' | tr ',' '\n' | tr -d ' ' | sort -u)"
    heavy_sets="$(for entry in "${HEAVY[@]}"; do echo "${entry%% *}"; done | sort -u)"
    if [[ -z "$matrix" || "$matrix" != "$heavy_sets" ]]; then
        echo "The formal-tla-heavy matrix in ci.yml does not match the heavy sets in check.sh:" >&2
        diff <(echo "$heavy_sets") <(echo "$matrix") >&2 || true
        exit 1
    fi
    echo "==> The heavy job's matrix matches the heavy sets."
fi

if [[ "$TLA_SET" == main || "$TLA_SET" == main-mission || "$TLA_SET" == all ]]; then
    echo "==> Running trace validator self-test..."
    python3 "$SCRIPT_DIR/validate_trace.py" --self-test
fi

find_tla2tools() {
    if [[ -n "${TLA2TOOLS_JAR:-}" && -f "$TLA2TOOLS_JAR" ]]; then
        echo "$TLA2TOOLS_JAR"
        return 0
    fi
    local candidates=(
        "/tmp/tla2tools.jar"
        "$HOME/.local/share/tla2tools.jar"
        "/opt/homebrew/share/tla2tools.jar"
        "/usr/local/lib/tla2tools.jar"
    )
    for c in "${candidates[@]}"; do
        if [[ -f "$c" ]]; then
            echo "$c"
            return 0
        fi
    done
    return 1
}

if ! java -version >/dev/null 2>&1; then
    if [[ "${CI:-false}" == "true" ]]; then
        echo "Formal CI requires a Java runtime to check every model." >&2
        exit 1
    fi
    echo "==> Java runtime not installed; skipping TLC model checking."
    exit 0
fi

if [[ "${CI:-false}" == "true" ]]; then
    if [[ -n "${TLA2TOOLS_JAR:-}" ]]; then
        JAR_PATH="$TLA2TOOLS_JAR"
    elif ! JAR_PATH="$(find_tla2tools)"; then
        JAR_PATH="$(python3 "$SCRIPT_DIR/tla2tools.py")"
    fi
    JAR_PATH="$(python3 "$SCRIPT_DIR/tla2tools.py" --verify "$JAR_PATH")"
    echo "==> Using verified tla2tools.jar at $JAR_PATH"
elif JAR_PATH="$(find_tla2tools)"; then
    echo "==> Found tla2tools.jar at $JAR_PATH"
else
    echo "==> tla2tools.jar not found (run python3 specs/tla2tools.py or set TLA2TOOLS_JAR); skipping TLC."
    exit 0
fi

TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

tlc() { # module config
    local meta rc=0
    meta="$(mktemp -d "$TMP_META/meta.XXXXXX")" || return 1
    (
        cd "$SCRIPT_DIR" &&
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers "${TLA_WORKERS:-auto}" -cleanup -noGenerateSpecTE -metadir "$meta/states" \
            -config "$2" "$1"
    ) || rc=$?
    rm -rf "$meta"
    return "$rc"
}

tla_parallel_workers() {
    local cpus
    cpus="$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)"
    if [[ "$cpus" -gt 4 ]]; then cpus=4; fi
    if [[ "$cpus" -lt 1 ]]; then cpus=1; fi
    echo "$cpus"
}

# File retention cases are small enough to run in groups on one runner.
FILE_CASES=(
    "FileGc.tla FileGc.cfg"
    "FileGc.tla FileGcCopies.cfg"
    "PackCovers.tla PackCovers.cfg"
    "FileGc.tla|FileGcEarlyRelease.cfg|AcknowledgedVersion|cause .*\"superseded\""
    "FileGc.tla|FileGcQuota.cfg|NamedDeleter|cause .*\"quota\""
    "FileGc.tla|FileGcUnsigned.cfg|SignedTrash|phase .*\"trash\""
    "FileGc.tla|FileGcHolder.cfg|ReferencedHeld|otherRef .*TRUE"
    "FileGc.tla|FileGcTombstone.cfg|PurgeAuthorized|purgeOK .*FALSE"
    "FileGc.tla|FileGcNoTrash.cfg|PurgeAuthorized|notice .*0"
    "FileGc.tla|FileGcNoAge.cfg|PurgeAuthorized|aged .*FALSE"
    "FileGc.tla|FileGcNoNotice.cfg|PurgeAuthorized|notice .*0"
    "FileGc.tla|FileGcNoPause.cfg|PurgeAuthorized|paused .*TRUE"
    "FileGc.tla|FileGcHave.cfg|EvictionProven|evidence .*FALSE"
    "FileGc.tla|FileGcGeneration.cfg|EvictionProven|evidence .*FALSE"
    "FileGc.tla|FileGcDigest.cfg|EvictionProven|evidence .*FALSE"
    "FileGc.tla|FileGcReuseNotice.cfg|PurgeAuthorized|purgeOK .*FALSE"
    "FileGc.tla|FileGcPartial.cfg|EvictionProven|evidence .*FALSE"
    "FileGc.tla|FileGcPhone.cfg|EvictionProven|phoneOK .*FALSE"
    "FileGc.tla|FileGcReferenced.cfg|RelayRetains|collectionOK .*FALSE"
    "FileGc.tla|FileGcGrace.cfg|RelayRetains|collectionOK .*FALSE"
    "FileGc.tla|FileGcReachPurge.cfg|NeverPurged|phase .*\"removed\""
    "FileGc.tla|FileGcReachEvict.cfg|NeverEvicted|evicted .*TRUE"
    "PackCovers.tla|PackCoversSelf.cfg|SecondReplica|<Sign.*<Drop"
    "PackCovers.tla|PackCoversMissingField.cfg|LocalFieldsChecked|<Sign"
    "PackCovers.tla|PackCoversConflict.cfg|EveryFieldCovered|<Conflict.*<Sign.*<Drop"
    "PackCovers.tla|PackCoversField.cfg|EveryFieldCovered|<Sign.*<Drop"
    "PackCovers.tla|PackCoversDigest.cfg|SameDigest|<Sign.*<Commit.*<Drop"
    "PackCovers.tla|PackCoversStamp.cfg|NewerRemains|<WriteNew.*<Drop|<WriteNew.*<Sign.*<Drop"
    "PackCovers.tla|PackCoversReach.cfg|NeverPruned|<Sign.*<Drop"
)

# Models that must pass: module and configuration.
PASS=(
    "InPlaceRotation.tla InPlaceRotation.cfg"
    "PoolLease.tla PoolLease.cfg"
    "MissionPass.tla MissionPass.cfg"
    "NotificationRecord.tla NotificationRecord.cfg"
    "SyncMerge.tla SyncMerge.cfg"
    "ClockSkew.tla ClockSkewAllNew.cfg"
    "ClockRepair.tla ClockRepair.cfg"
    "ClockRepair.tla ClockRepairEdge1.cfg"
    "GroupRecovery.tla GroupRecoveryLiarOrder.cfg"
    "ClockSkew.tla ClockSkewUncappedApplied.cfg"
    "GroupRecovery.tla GroupRecoveryRefusePostdated.cfg"
    "GroupChain.tla GroupChainSmall.cfg"
    "GroupChain.tla GroupChainLiarSmall.cfg"
    "GroupChain.tla GroupChainHeldLiarSmall.cfg"
    "GroupRecovery.tla GroupRecoverySmall.cfg"
    "OwnRecord.tla OwnRecord.cfg"
    "OwnRecord.tla OwnRecordNewBuild.cfg"
)

# Configurations that must fail, one per line: module|config|property|trace.
# Three kinds, all listed in sync-models.md:
#   counterexamples to a rule the design has or had (kept so a change that
#   hides the failure is noticed);
#   mutants: the rule with one part changed, which must break the named
#   property (so the property is not true whatever the rule says);
#   witnesses: an invariant that says an interesting state is never reached,
#   which must fail (so the passing configurations do reach it).
# The run must fail by violating the named property, and its counterexample
# must match the trace pattern (an extended regular expression over TLC's
# output, whitespace folded), so that a different, shorter failure cannot
# stand in for the one the entry is about.
FAIL=(
    # Counterexamples.
    "SyncMerge.tla|SyncMergeLegacyFence.cfg|Converge|col \\|-> \"a\", f \\|-> 2.*col \\|-> \"b\", f \\|-> 1"
    "ClockSkew.tla|ClockSkewAlways.cfg|LaterEditWins|<Write\\(1\\).*<Deliver\\([23],1\\).*<Write\\([23]\\)"
    "ClockSkew.tla|ClockSkewFlagWithReleased.cfg|LaterEditWins|<EnableFlag.*<Write\\(1\\).*<Write\\([23]\\)"
    "ClockRepair.tla|ClockRepairAsWritten.cfg|RepairConverges|<Repair"
    "ClockRepair.tla|ClockRepairEdge.cfg|RepairKeepsOrder|<Deliver\\(\"[ab]\",3\\)"
    "OwnRecord.tla|OwnRecordScrubTie.cfg|ScrubHolds|<Scrub"
    # Mutants.
    "SyncMerge.tla|SyncMergeTieIncoming.cfg|Converge|h \\|-> 3, v \\|-> 1\\].*h \\|-> 3, v \\|-> 2\\]"
    "SyncMerge.tla|SyncMergeTieIncomingLost.cfg|NoLostUpdate|h \\|-> 3, v \\|-> 2\\].*h \\|-> 3, v \\|-> 1\\]"
    "ClockSkew.tla|ClockSkewFlagStaysOn.cfg|LaterEditWins|<SignIn"
    "ClockSkew.tla|ClockSkewTieIncoming.cfg|Converge|<Deliver"
    "ClockSkew.tla|ClockSkewFlagLate.cfg|FlagOffFirst|<SignIn.*<Deliver"
    "ClockSkew.tla|ClockSkewNoLower.cfg|ClockRecovers|<Jump.*<Write.*<Write"
    "ClockRepair.tla|ClockRepairAsWrittenOrder.cfg|RepairKeepsOrder|<Repair"
    "ClockRepair.tla|ClockRepairNone.cfg|PostRepairWriteWins|<Write"
    "ClockRepair.tla|ClockRepairKeepParts.cfg|PostRepairWriteWins|<Write"
    "ClockRepair.tla|ClockRepairStampOnly.cfg|NewNotFar|<Write"
    "ClockRepair.tla|ClockRepairMaxSameMs.cfg|PostRepairWriteWins|<Repair.*<Write"
    "ClockSkew.tla|ClockSkewEdge.cfg|ClockRecovers|<Jump.*<Write.*<Write"
    "ClockSkew.tla|ClockSkewRelayUncapped.cfg|CapBounded|<Collude.*<Deliver"
    "OwnRecord.tla|OwnRecordHostId.cfg|OwnRecordHostId|hid \\|-> \"O\""
    "NotificationRecord.tla|NotificationRecordMutant.cfg|RequestIdIsOneWriters|<(Report|Resend)\\(.*<(Report|Resend)\\("
    # Witnesses.
    "ClockSkew.tla|ClockSkewReachFlag.cfg|NeverFlagOn|<EnableFlag"
    "ClockSkew.tla|ClockSkewReachFlagOff.cfg|NeverFlagTurnedOff|<SignIn"
    "ClockRepair.tla|ClockRepairReach.cfg|NeverRepairedFar|<Repair"
    "GroupChain.tla|GroupChainNoStopCheck.cfg|StoppedTakesOnlyRefound|<ThiefSign.*<FetchLiar.*<FetchLiar"
    "GroupRecovery.tla|GroupRecoveryTraceA.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"refound\".*<Fetch.*<Fetch"
    # Liars standing in for the heavy runs of GroupChain, GroupRecovery,
    # Removal, and ClockSkew: a cheap expected failure for each property they
    # check, and the mutants and witnesses of the latest reviews
    # (sync-models.md, "Guards").
    "GroupChain.tla|GroupChainNoPost.cfg|Resealed|<PostRefound"
    "GroupRecovery.tla|GroupRecoveryJoinNoHandover.cfg|PreviousKeyHonouredJoined|<PersonAdd.*<Join"
    "Removal.tla|RemovalKeep0NoAskSmall.cfg|RejudgeConverges|<Tick.*<GetRemoval.*<Apply"
    "GroupRecovery.tla|GroupRecoveryReachPostdatedRemoval.cfg|NeverPostdatedRemoval|<Fetch"
    "GroupChain.tla|GroupChainHeldLiarNoPath.cfg|NoEpochToDisplaced|<PostRefound.*<ThiefRefound.*<FetchLiar"
    "GroupRecovery.tla|GroupRecoveryRefoundClearsKept.cfg|HeldKeyKept|kind \\|-> \"refound\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoOrder.cfg|CancelHolds|kind \\|-> \"refound\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoOrderEarliest.cfg|EarliestHeldWins|kind \\|-> \"refound\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoRecompute.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryReachCancelAfterFinal.cfg|NeverCancelAfterFinal|<PersonRefound.*<Fetch"
    "Removal.tla|RemovalAtStamp.cfg|NoPostRemovalData|late \\|-> TRUE"
    "GroupChain.tla|GroupChainLiarSplitAsWorded.cfg|OneChainAsWorded|<FetchLiar"
    "GroupRecovery.tla|GroupRecoveryConfirmAny.cfg|PuppetNeverConfirms|kind \\|-> \"confirm\", sg \\|-> \"X\""
    "GroupRecovery.tla|GroupRecoveryNoWait.cfg|PendingWaits|kind \\|-> \"confirm\""
    "GroupRecovery.tla|GroupRecoveryNoCancelOnRefound.cfg|RecoveryCancels|<PersonRefound.*<ThiefSign"
    "GroupRecovery.tla|GroupRecoveryRelayDropsPrevLocked.cfg|NeverLockedOut|<PersonRefound.*<ThiefSign"
    "GroupRecovery.tla|GroupRecoveryFinalEarly.cfg|FinalOnlyAfterReports|kind \\|-> \"final\".*<PersonRefound"
    "GroupRecovery.tla|GroupRecoveryNewerOverwritesPrev.cfg|PreviousKeyHonoured|<ThiefSign.*<ThiefSign.*<ThiefSign.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoCosigCheck.cfg|RecoverySignerEntitled|kind \\|-> \"rset_now\""
    "GroupRecovery.tla|GroupRecoveryNoCosigAlways.cfg|AlwaysRecoverable|kind \\|-> \"rset_now\""
    "GroupRecovery.tla|GroupRecoveryStatedPrev.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoWaitKeyKept.cfg|RecoveryKeyKept|kind \\|-> \"confirm\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoServedTime.cfg|ServedTimeChecked|<Fetch"
    "GroupRecovery.tla|GroupRecoveryLiarNoRecompute.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*<Fetch"
    "GroupChain.tla|GroupChainCapsReach.cfg|NeverRefoundOverDrop|<HonestSign.*<PostRefound"
    "GroupChain.tla|GroupChainCapsFromSeen.cfg|RefoundGrantsNothing|<HonestSign.*<PostRefound"
    "GroupChain.tla|GroupChainCapsCompareSeen.cfg|RefoundGrantsNothing|<HonestSign.*<PostRefound"
    "Removal.tla|RemovalNoDeviceLink.cfg|DeviceLinkCheck|<Forge.*<Deliver"
    "Removal.tla|RemovalNoAsk.cfg|HonestRowsKept|<Remove"
    "Removal.tla|RemovalWait.cfg|RemovalNeverWaits|violated by the initial state"
    "Removal.tla|RemovalNoForkCheck.cfg|EquivocationShown|<Forge"
    "Removal.tla|RemovalAckThenDrop.cfg|OldEpochToFace|<Write\\(\"[AB]\""
    "GroupChain.tla|GroupChainNoHold.cfg|RemovalBindsSeen|<PostRefound"
    "GroupChain.tla|GroupChainHeldKeepDisplaced.cfg|NoEpochToDisplaced|<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainRelayNoChecks.cfg|RelayRefusesInvalid|<ThiefSign"
    "GroupChain.tla|GroupChainApplyBadBox.cfg|InvalidNeverHead|bad \\|-> \"P\""
    "GroupChain.tla|GroupChainReplayEqual.cfg|NoRollback|kind \\|-> \"refound\""
    "GroupChain.tla|GroupChainSoleRsetKey.cfg|RecoveryKeyKept|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"R\""
    "GroupChain.tla|GroupChainBearer.cfg|AlwaysRecoverable|<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainStaleRefound.cfg|AddedRemoverHolds|kind \\|-> \"remove\", sg \\|-> \"P\".*<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainNoApproves.cfg|SignerEntitled|sg \\|-> \"X\""
    "GroupChain.tla|GroupChainNoStateCheck.cfg|CascadeApplied|kind \\|-> \"remove\", sg \\|-> \"R\""
    "GroupChain.tla|GroupChainNoCapsCheck.cfg|CapsBounded|\"app\""
    "GroupChain.tla|GroupChainNoBoxesCheck.cfg|EpochToMembersOnly|kind \\|-> \"remove\", sg \\|-> \"R\""
    "GroupChain.tla|GroupChainSealOnSign.cfg|NoSealUnderRefused|<HonestSign"
    "GroupChain.tla|GroupChainGhVOnly.cfg|SplitShown|<Deliver"
    "GroupChain.tla|GroupChainGhVOnlyOneChain.cfg|OneChain|<FetchLiar.*<Deliver"
    "GroupChain.tla|GroupChainPostRegardless.cfg|RemovedGetsNoLaterKey|kind \\|-> \"remove\", sg \\|-> \"P\".*<PostRefound.*<FetchLiar"
    "GroupChain.tla|GroupChainSealWhileHeld.cfg|HeldSealsNothing|<PostRefound.*<FetchLiar.*<Seal"
    "GroupChain.tla|GroupChainAnyParent.cfg|RaceOneWins|<HonestSign"
    "GroupChain.tla|GroupChainAnyParentStale.cfg|StaleSignerVoid|<FetchHonest"
)

# The four deeper expected-failure sync guards (~53 to 133 s each with multi-core
# TLC and C2 JIT). CI runs them in a dedicated parallel leg (`main-sync-guards`)
# while `main` and `all` run both `FAIL` and `FAIL_GUARDS`.
FAIL_GUARDS=(
    "GroupChain.tla|GroupChainTargetOnlyHoldBinds.cfg|RemovalBindsSeen|<ThiefSign.*<Prepare.*<PostRefound.*<FetchLiar"
    "GroupRecovery.tla|GroupRecoveryTraceB.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"propose\".*kind \\|-> \"confirm\".*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoLate.cfg|ServedTimeChecked|kind \\|-> \"final\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryAheadFlipped.cfg|ServedTimeChecked|<Fetch"
)

expect_fail() {
    local module="$1" config="$2" property="$3" pattern="$4" out
    echo "==> Expecting $config to violate $property..."
    out="$(mktemp "$TMP_META/out.XXXXXX")" || return 1
    if tlc "$module" "$config" >"$out" 2>&1; then
        cat "$out"
        rm -f "$out"
        echo "$config passed, but it must violate $property." >&2
        return 1
    fi
    if ! grep -Eq "(Invariant|property) $property is violated" "$out"; then
        cat "$out"
        rm -f "$out"
        echo "$config failed, but not by violating $property." >&2
        return 1
    fi
    # The pattern is matched against the output with whitespace runs
    # folded to one space, since TLC prints a record over several lines.
    if [[ -n "$pattern" ]] && ! tr -s ' \n\t' '   ' <"$out" | grep -Eq "$pattern"; then
        cat "$out"
        rm -f "$out"
        echo "$config violated $property, but its counterexample does not match: $pattern" >&2
        return 1
    fi
    grep -E "^State [0-9]+: <" "$out" | sed 's/ line [0-9].*//' | sed 's/^/    /' || true
    rm -f "$out"
    return 0
}

check_file_case() {
    local entry="$1" module config property pattern
    if [[ "$entry" == *"|"* ]]; then
        IFS='|' read -r module config property pattern <<<"$entry"
        TLA_WORKERS=1 expect_fail "$module" "$config" "$property" "$pattern"
    else
        read -r module config <<<"$entry"
        TLA_WORKERS=1 tlc "$module" "$config"
    fi
}

# Each process uses its own TLC working folder. Collect every result so one
# bad configuration cannot mask a second failure or leave a checker running.
check_files() {
    local total="${#FILE_CASES[@]}" workers w i pid failed=0
    workers="$(tla_parallel_workers)"
    if [[ "$workers" -gt "$total" ]]; then workers="$total"; fi
    local pids=()
    for ((w=0; w<workers; w++)); do
        (
            set +e
            rc=0
            for ((i=w; i<total; i+=workers)); do
                check_file_case "${FILE_CASES[$i]}" >"$TMP_META/files-$i.log" 2>&1 || rc=1
            done
            exit "$rc"
        ) &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then failed=1; fi
    done
    for ((i=0; i<total; i++)); do
        cat "$TMP_META/files-$i.log"
        rm -f "$TMP_META/files-$i.log"
    done
    return "$failed"
}

run_fail_entry() {
    local entry="$1" module config property pattern
    IFS='|' read -r module config property pattern <<<"$entry"
    TLA_WORKERS="${2:-1}" expect_fail "$module" "$config" "$property" "$pattern"
}

run_fail_cases() {
    local total="${#FAIL[@]}" workers w i pid failed=0
    workers="$(tla_parallel_workers)"
    if [[ "$workers" -gt "$total" ]]; then workers="$total"; fi
    local pids=()
    for ((w=0; w<workers; w++)); do
        (
            set +e
            rc=0
            for ((i=w; i<total; i+=workers)); do
                run_fail_entry "${FAIL[$i]}" 1 >"$TMP_META/fail-$i.log" 2>&1 || rc=1
            done
            exit "$rc"
        ) &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then failed=1; fi
    done
    for ((i=0; i<total; i++)); do
        cat "$TMP_META/fail-$i.log"
        rm -f "$TMP_META/fail-$i.log"
    done
    return "$failed"
}

run_fail_guards() {
    local total="${#FAIL_GUARDS[@]}" workers w i pid failed=0
    workers="$(tla_parallel_workers)"
    if [[ "$workers" -gt 2 ]]; then workers=2; fi
    if [[ "$workers" -gt "$total" ]]; then workers="$total"; fi
    local per_case=2
    if [[ "$workers" -eq 1 ]]; then per_case="auto"; fi
    local pids=()
    for ((w=0; w<workers; w++)); do
        (
            set +e
            rc=0
            for ((i=w; i<total; i+=workers)); do
                run_fail_entry "${FAIL_GUARDS[$i]}" "$per_case" >"$TMP_META/guard-$i.log" 2>&1 || rc=1
            done
            exit "$rc"
        ) &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then failed=1; fi
    done
    for ((i=0; i<total; i++)); do
        cat "$TMP_META/guard-$i.log"
        rm -f "$TMP_META/guard-$i.log"
    done
    return "$failed"
}

if [[ "$TLA_SET" == files || "$TLA_SET" == main || "$TLA_SET" == main-sync || "$TLA_SET" == all ]]; then
    check_files
    if [[ "$TLA_SET" == files ]]; then
        echo "==> The file retention checks passed."
        exit 0
    fi
fi

for entry in "${HEAVY[@]}"; do
    read -r set module config <<<"$entry"
    if [[ "$TLA_SET" == "$set" || "$TLA_SET" == all ]]; then
        echo "==> Running TLC on $module with $config..."
        tlc "$module" "$config"
    fi
done

for entry in "${HEAVY_FAIL[@]}"; do
    IFS='|' read -r set module config property pattern <<<"$entry"
    if [[ "$TLA_SET" == "$set" || "$TLA_SET" == all ]]; then
        expect_fail "$module" "$config" "$property" "$pattern"
    fi
done

if [[ "$TLA_SET" == main-sync-guards ]]; then
    run_fail_guards
    echo "==> The $TLA_SET TLA+ checks passed."
    exit 0
fi

if [[ "$TLA_SET" != main && "$TLA_SET" != main-sync && "$TLA_SET" != main-mission && "$TLA_SET" != all ]]; then
    echo "==> The $TLA_SET TLA+ checks passed."
    exit 0
fi

if [[ "$TLA_SET" != main-mission ]]; then
    for entry in "${PASS[@]}"; do
        read -r module config <<<"$entry"
        echo "==> Running TLC on $module with $config..."
        tlc "$module" "$config"
    done

    run_fail_cases
    if [[ "$TLA_SET" == main || "$TLA_SET" == all ]]; then
        run_fail_guards
    fi
fi

if [[ "$TLA_SET" == main-sync ]]; then
    echo "==> The $TLA_SET TLA+ checks passed."
    exit 0
fi

# The mission actor's models. Each liar configuration breaks one rule on
# purpose, and TLC must report the named invariant violated.
run_model() {
    local module="$1" cfg="$2" meta rc=0
    meta="$(mktemp -d "$TMP_META/meta.XXXXXX")" || return 1
    echo "==> Running TLC on $module.tla with $cfg..."
    (
        cd "$SCRIPT_DIR" &&
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers "${TLA_WORKERS:-auto}" -noGenerateSpecTE -metadir "$meta/states" \
            -config "$cfg" "$module.tla"
    ) || rc=$?
    rm -rf "$meta"
    return "$rc"
}

MISSION_VIOLATIONS=()

expect_violation() {
    MISSION_VIOLATIONS+=("$1|$2|$3")
}

run_violation_entry() {
    local entry="$1" module cfg invariant meta out
    IFS='|' read -r module cfg invariant <<<"$entry"
    meta="$(mktemp -d "$TMP_META/meta.XXXXXX")" || return 1
    out="$(mktemp "$TMP_META/out.XXXXXX")" || { rm -rf "$meta"; return 1; }
    echo "==> Running TLC on $module.tla with $cfg (must fail $invariant)..."
    if (
        cd "$SCRIPT_DIR" &&
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers 1 -noGenerateSpecTE -metadir "$meta/states" \
            -config "$cfg" "$module.tla"
    ) >"$out" 2>&1; then
        cat "$out" >&2
        rm -rf "$meta" "$out"
        echo "The liar configuration $cfg passed: $invariant cannot fail." >&2
        return 1
    fi
    if ! grep -q "Invariant $invariant is violated" "$out"; then
        cat "$out" >&2
        rm -rf "$meta" "$out"
        echo "The liar configuration $cfg failed for another reason." >&2
        return 1
    fi
    rm -rf "$meta" "$out"
    echo "==> $cfg fails $invariant, as it must."
    return 0
}

flush_mission_violations() {
    local total="${#MISSION_VIOLATIONS[@]}" workers w i pid failed=0
    if [[ "$total" -eq 0 ]]; then return 0; fi
    workers="$(tla_parallel_workers)"
    if [[ "$workers" -gt "$total" ]]; then workers="$total"; fi
    local pids=()
    for ((w=0; w<workers; w++)); do
        (
            set +e
            rc=0
            for ((i=w; i<total; i+=workers)); do
                run_violation_entry "${MISSION_VIOLATIONS[$i]}" >"$TMP_META/mission-$i.log" 2>&1 || rc=1
            done
            exit "$rc"
        ) &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then failed=1; fi
    done
    for ((i=0; i<total; i++)); do
        cat "$TMP_META/mission-$i.log"
        rm -f "$TMP_META/mission-$i.log"
    done
    return "$failed"
}

run_model MissionActorStep MissionActorStep.cfg
expect_violation MissionActorStep MissionActorStepMutantSplitStep.cfg StepAllOrNothing
expect_violation MissionActorStep MissionActorStepMutantStaleSnapshot.cfg StateIsJournal
expect_violation MissionActorStep MissionActorStepMutantCursorLate.cfg EventsHandledOnce
expect_violation MissionActorStep MissionActorStepMutantNoMark.cfg IntentBeforeEffect
expect_violation MissionActorStep MissionActorStepMutantFenceNoCancel.cfg FailedIsFinal
expect_violation MissionActorStep MissionActorStepMutantRetryOnUnknown.cfg RetryOnlyAfterKnownFailure
expect_violation MissionActorStep MissionActorStepMutantAnswerKeepsOpen.cfg DecisionOnlyForUnknown
expect_violation MissionActorStep MissionActorStepMutantProbe.cfg OperationOnce
expect_violation MissionActorStep MissionActorStepMutantRuleDidNot.cfg OperationOnce
expect_violation MissionActorStep MissionActorStepMutantRuleRetries.cfg OperationOnce
expect_violation MissionActorStep MissionActorStepMutantObserveFailsClaimed.cfg FailedIsFinal

run_model MissionActorSupervision MissionActorSupervision.cfg
expect_violation MissionActorSupervision MissionActorSupervisionMutantRestartOnFence.cfg OneLiveGeneration
expect_violation MissionActorSupervision MissionActorSupervisionMutantRestartWhileEnding.cfg NoStartWhileEnding
expect_violation MissionActorSupervision MissionActorSupervisionMutantStartWhileEnding.cfg NoStartWhileEnding
expect_violation MissionActorSupervision MissionActorSupervisionMutantUnguardedStart.cfg NoStartWhileEnding
expect_violation MissionActorSupervision MissionActorSupervisionMutantNoFuelCheck.cfg RestartBound
expect_violation MissionActorSupervision MissionActorSupervisionMutantLoseTwice.cfg ExitOnce
expect_violation MissionActorSupervision MissionActorSupervisionMutantNoHandover.cfg NoOrphan
expect_violation MissionActorSupervision MissionActorSupervisionMutantLostIsExited.cfg NoOrphan
expect_violation MissionActorSupervision MissionActorSupervisionMutantNoLimit.cfg RestartBound
expect_violation MissionActorSupervision MissionActorSupervisionMutantRestartUnkept.cfg NoRestartUnlessKept
expect_violation MissionActorSupervision MissionActorSupervisionMutantEndWithPending.cfg NoPendingAfterEnd

run_model MissionActorDecision MissionActorDecision.cfg
expect_violation MissionActorDecision MissionActorDecisionMutantNoCheck.cfg AnsweredOnce
expect_violation MissionActorDecision MissionActorDecisionMutantLateStage.cfg StageOrder
expect_violation MissionActorDecision MissionActorDecisionMutantNoWithdraw.cfg WithdrawnNeverApplies
expect_violation MissionActorDecision MissionActorDecisionMutantRuleSpends.cfg PersonOnlyChoices
expect_violation MissionActorDecision MissionActorDecisionMutantDeadlineNoCheck.cfg AskerToldOnce

run_model MissionActorDefinition MissionActorDefinition.cfg
expect_violation MissionActorDefinition MissionActorDefinitionMutantCheckHead.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantStaleApply.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantApplyGrantsOnly.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantDisplacePerson.cfg PersonChangeKept
expect_violation MissionActorDefinition MissionActorDefinitionMutantCheckAtRead.cfg PersonChangeKept
expect_violation MissionActorDefinition MissionActorDefinitionMutantRevertUnchecked.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantNoOwnerCheck.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantStoredChild.cfg ChildWithinParent
expect_violation MissionActorDefinition MissionActorDefinitionMutantMidStepMove.cfg StepUnderPin

run_model MissionActorMove MissionActorMove.cfg
expect_violation MissionActorMove MissionActorMoveMutantDirectLeft.cfg ChildEntriesInLogOrder
expect_violation MissionActorMove MissionActorMoveMutantNoCarry.cfg MoveCarriesEntries
expect_violation MissionActorMove MissionActorMoveMutantReversedCarry.cfg ChildEntriesInLogOrder
expect_violation MissionActorMove MissionActorMoveWitnessCarry.cfg NothingCarried
expect_violation MissionActorMove MissionActorMoveMutantNoFromCheck.cfg OneParent
expect_violation MissionActorMove MissionActorMoveMutantKeepPlanned.cfg ActsOnlyAsParent
expect_violation MissionActorMove MissionActorMoveMutantKeepReserve.cfg FuelOnce

run_model SelectionDisclosure SelectionDisclosure.cfg
expect_violation SelectionDisclosure SelectionDisclosureMutantRetry.cfg AtMostOneRelease
expect_violation SelectionDisclosure SelectionDisclosureMutantHandoff.cfg AuthorityAtRelease

run_model MissionActorEffects MissionActorEffects.cfg
expect_violation MissionActorEffects MissionActorEffectsMutantNoRefusal.cfg UnknownPendingRefused
expect_violation MissionActorEffects MissionActorEffectsMutantLeaveLifts.cfg UnknownPendingRefused
expect_violation MissionActorEffects MissionActorEffectsMutantSameCommand.cfg UnknownPendingRefused
expect_violation MissionActorEffects MissionActorEffectsMutantRuleDidNot.cfg DidNotByPerson
expect_violation MissionActorEffects MissionActorEffectsMutantNoParentCheck.cfg StartRechecked
expect_violation MissionActorEffects MissionActorEffectsMutantNoActiveCheck.cfg StartRechecked
expect_violation MissionActorEffects MissionActorEffectsMutantSplitStart.cfg RequestWithStart

run_model MissionActorCommit MissionActorCommit.cfg
expect_violation MissionActorCommit MissionActorCommitMutantEntryOnly.cfg OneParent
expect_violation MissionActorCommit MissionActorCommitMutantMoveNoRev.cfg OneParent
expect_violation MissionActorCommit MissionActorCommitMutantDispatchNoRev.cfg NoStaleWriteBack
expect_violation MissionActorCommit MissionActorCommitMutantFullCopy.cfg NoStaleWriteBack
expect_violation MissionActorCommit MissionActorCommitMutantFenceNoRev.cfg FenceRestartHappens
expect_violation MissionActorCommit MissionActorCommitMutantEntryOnlyCopy.cfg GenerationMonotonic

run_model MissionActorDecide MissionActorDecide.cfg
expect_violation MissionActorDecide MissionActorDecideMutantNoDecideCheck.cfg DecideGranted
expect_violation MissionActorDecide MissionActorDecideMutantStaleStageGrant.cfg DecideGranted
expect_violation MissionActorDecide MissionActorDecideMutantFixedMission.cfg DecisionFollowsMove
expect_violation MissionActorDecide MissionActorDecideMutantNoReopen.cfg AskSurvivesMove
expect_violation MissionActorDecide MissionActorDecideMutantAnswerCarries.cfg NoAnswerAcrossMove
expect_violation MissionActorDecide MissionActorDecideMutantStoredChild.cfg DecideWithinParent
expect_violation MissionActorDecide MissionActorDecideMutantSelfAddsDecide.cfg SelfNeverAddsDecide
expect_violation MissionActorDecide MissionActorDecideMutantSelfAddsApproval.cfg ApprovalCarriedUnchanged
expect_violation MissionActorDecide MissionActorDecideMutantSelfAltersRules.cfg ApprovalCarriedUnchanged
expect_violation MissionActorDecide MissionActorDecideMutantSelfReauthors.cfg ApprovalCarriedUnchanged

# The single-running-host claim models.
run_model MissionClaimLease MissionClaimLease.cfg
run_model MissionClaimLease MissionClaimLeaseTwoRequests.cfg
run_model MissionClaimLease MissionClaimLeaseDeltaTwo.cfg
run_model MissionClaimLease MissionClaimLeaseEpsTwo.cfg
run_model MissionClaimLease MissionClaimLeaseTwoClockCorrected.cfg
run_model MissionClaimLease MissionClaimLeaseAssumesA2bBound.cfg
run_model MissionClaimLease MissionClaimLeaseAssumesA2bBoundUncapped.cfg
run_model MissionClaimLease MissionClaimLeaseCalendarJumps.cfg
run_model MissionClaimLease MissionClaimLeaseMarginsAtTwo.cfg
expect_violation MissionClaimLease MissionClaimLeaseMutantNoLockDelay.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantParkedZero.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantStampNoDelta.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantStampNoEps.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantRelayNoDrift.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantBNoDrift.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantParkBeforeVoid.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantWithhold.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantClockStops.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantOneClock.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantCalendarOnly.cfg OneHolder
expect_violation MissionClaimLease MissionClaimLeaseMutantKeepLast.cfg DelayCoversEveryLease
expect_violation MissionClaimLease MissionClaimLeaseMutantAcceptOld.cfg ConfirmAfterVoid
expect_violation MissionClaimLease MissionClaimLeaseMutantCheckAtCompute.cfg NoStaleStep
expect_violation MissionClaimLease MissionClaimLeaseMutantLateLand.cfg OverlapBound
# Documents assumption A2b: a stop of every clock without a notice is not
# closed by any lease, so this configuration must fail.
expect_violation MissionClaimLease MissionClaimLeaseAssumesA2b.cfg OneHolder

run_model MissionClaimChain MissionClaimChain.cfg
expect_violation MissionClaimChain MissionClaimChainMutantNoBase.cfg RequestOnce
expect_violation MissionClaimChain MissionClaimChainMutantIgnoreCancel.cfg RequestOnce
expect_violation MissionClaimChain MissionClaimChainMutantNoRecheck.cfg RequestOnce
expect_violation MissionClaimChain MissionClaimChainMutantAnyCreate.cfg CreateByOrigin
expect_violation MissionClaimChain MissionClaimChainMutantAnyForce.cfg ForceByKeyHolder
expect_violation MissionClaimChain MissionClaimChainMutantClaimAny.cfg HoldersByRule
expect_violation MissionClaimChain MissionClaimChainMutantHostileClaim.cfg HoldersByRule
expect_violation MissionClaimChain MissionClaimChainMutantUnconditional.cfg ChainOrder
expect_violation MissionClaimChain MissionClaimChainMutantRemovedRows.cfg RemovedHoldsNothing
expect_violation MissionClaimChain MissionClaimChainMutantStaleRows.cfg RowsOnlyAtHead
expect_violation MissionClaimChain MissionClaimChainMutantSessionMoves.cfg NoSelfMove

# The carry across a forced move.
run_model MissionCarry MissionCarry.cfg
run_model MissionCarry MissionCarrySecondForce.cfg
run_model MissionCarry MissionCarryAnswer.cfg
expect_violation MissionCarry MissionCarryMutantTimerNoWindow.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantPlannedStays.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantNoUnknownRefusal.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantOverlapBeyondLease.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantParkedStampAll.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantWindowLastOnly.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantParkSpeaksForAll.cfg NoDoubleEffect
expect_violation MissionCarry MissionCarryMutantDropPlanned.cfg NothingLostSilently
expect_violation MissionCarry MissionCarryMutantForcedClaimIntents.cfg NothingLostSilently
expect_violation MissionCarry MissionCarryMutantDropLateReports.cfg ResultNotLost
expect_violation MissionCarry MissionCarryMutantLateCarry.cfg NoStaleWrite
expect_violation MissionCarry MissionCarryMutantIntentAtStale.cfg NoStaleWrite
expect_violation MissionCarry MissionCarryMutantKeepsOldKey.cfg NoStaleEffect
expect_violation MissionCarry MissionCarryMutantLateCarryImported.cfg ImportAsFenced
expect_violation MissionCarry MissionCarryMutantImportOlder.cfg ImportAsFenced
expect_violation MissionCarry MissionCarryMutantAnswerNotOpen.cfg AnswerOnce
expect_violation MissionCarry MissionCarryMutantAnswerTrusted.cfg AnswerOnce
expect_violation MissionCarry MissionCarryMutantServedAfterCarryOnly.cfg AnswerOnce
expect_violation MissionCarry MissionCarryMutantServeAfterForce.cfg AnswerOnce
# Witnesses: each run must be reachable, so each must be violated.
expect_violation MissionCarry MissionCarryWitnessSecondForce.cfg WitnessSecondForce
expect_violation MissionCarry MissionCarryWitnessResolvedLate.cfg WitnessResolvedLate
expect_violation MissionCarry MissionCarryWitnessRunNow.cfg WitnessRunNow
expect_violation MissionCarry MissionCarryWitnessFiresUnasked.cfg WitnessFiresUnasked
expect_violation MissionCarry MissionCarryWitnessImportedUnknown.cfg WitnessImportedUnknown
expect_violation MissionCarry MissionCarryWitnessRekeyed.cfg WitnessRekeyed
expect_violation MissionCarry MissionCarryWitnessStaleRefused.cfg WitnessStaleRefused
expect_violation MissionCarry MissionCarryWitnessImportFenced.cfg WitnessImportFenced
expect_violation MissionCarry MissionCarryWitnessAnswerMoved.cfg WitnessAnswerMoved
expect_violation MissionCarry MissionCarryWitnessAnswerConfirmed.cfg WitnessAnswerConfirmed
expect_violation MissionCarry MissionCarryWitnessCutOffAsksNothing.cfg WitnessCutOffAsksNothing
expect_violation MissionCarry MissionCarryWitnessInwardAsksNothing.cfg WitnessInwardAsksNothing
expect_violation MissionCarry MissionCarryWitnessCleanPark.cfg WitnessCleanPark

# The late batch of a displaced holder.
run_model MissionLateBatch MissionLateBatch.cfg
run_model MissionLateBatch MissionLateBatchRelease.cfg
expect_violation MissionLateBatch MissionLateBatchMutantApplyPerItem.cfg BatchAtomic
expect_violation MissionLateBatch MissionLateBatchMutantLoneReport.cfg BatchAtomic
expect_violation MissionLateBatch MissionLateBatchMutantStepOnImport.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantParkReleasesUnclean.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantFirstParkReleases.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantNoConsumedBy.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantStepAfterBatch.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantUnsignedBatch.cfg DependentNoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantResolveFromHeld.cfg IncompleteHeld
expect_violation MissionLateBatch MissionLateBatchMutantNoCountCheck.cfg IncompleteHeld
expect_violation MissionLateBatch MissionLateBatchMutantForcedClaimOnly.cfg ResultNotLost
expect_violation MissionLateBatch MissionLateBatchMutantForkDropped.cfg ResultNotLost
expect_violation MissionLateBatch MissionLateBatchMutantAbandonedLands.cfg ResultNotLost
expect_violation MissionLateBatch MissionLateBatchMutantNoNameWidening.cfg ChildStartBlocked
expect_violation MissionLateBatch MissionLateBatchMutantInflightAsFailed.cfg ChildStartBlocked
expect_violation MissionLateBatch MissionLateBatchMutantSecondUpdate.cfg ChildStartBlocked
expect_violation MissionLateBatch MissionLateBatchMutantForeignUpdate.cfg ChildStartBlocked
expect_violation MissionLateBatch MissionLateBatchMutantCarryPlannedStays.cfg NoAutoDuplicate
expect_violation MissionLateBatch MissionLateBatchMutantServePull.cfg NoticeOnly
expect_violation MissionLateBatch MissionLateBatchMutantServeFetch.cfg NoticeOnly
expect_violation MissionLateBatch MissionLateBatchMutantServeAnswer.cfg NoticeOnly
expect_violation MissionLateBatch MissionLateBatchMutantServeHeads.cfg NoticeOnly
expect_violation MissionLateBatch MissionLateBatchMutantServePark.cfg NoticeOnly
# Witnesses: each run must be reachable, so each must be violated.
expect_violation MissionLateBatch MissionLateBatchWitnessBatchApplied.cfg WitnessBatchApplied
expect_violation MissionLateBatch MissionLateBatchWitnessDependentRuns.cfg WitnessDependentRuns
expect_violation MissionLateBatch MissionLateBatchWitnessImportedAsks.cfg WitnessImportedAsks
expect_violation MissionLateBatch MissionLateBatchWitnessInwardProceeds.cfg WitnessInwardProceeds
expect_violation MissionLateBatch MissionLateBatchWitnessCleanParkReleases.cfg WitnessCleanParkReleases
expect_violation MissionLateBatch MissionLateBatchWitnessReleaseTwoForces.cfg WitnessReleaseTwoForces
expect_violation MissionLateBatch MissionLateBatchWitnessResentAfterForce.cfg WitnessResentAfterForce
expect_violation MissionLateBatch MissionLateBatchWitnessForkListed.cfg WitnessForkListed
expect_violation MissionLateBatch MissionLateBatchWitnessUpdateAfterMark.cfg WitnessUpdateAfterMark
expect_violation MissionLateBatch MissionLateBatchWitnessChildRestarted.cfg WitnessChildRestarted
expect_violation MissionLateBatch MissionLateBatchWitnessNotice.cfg WitnessNotice

flush_mission_violations

echo "==> All TLA+ checks and trace validations passed."
