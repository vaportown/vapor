#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TLA2TOOLS_VERSION="v1.8.0"
TLA2TOOLS_SHA256="28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

# The configurations that take minutes, each with the set that runs it. CI
# runs every set as a job of its own, so that each stays within its time
# limit at the bounds in sync-models.md.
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
    "recovery-liar GroupRecovery.tla GroupRecoveryLiar.cfg"
    "recovery-liar-puppet GroupRecovery.tla GroupRecoveryLiarPuppet.cfg"
    "recovery-timed GroupRecovery.tla GroupRecoveryLiarTimed.cfg"
    "recovery-timed-second GroupRecovery.tla GroupRecoveryLiarTimedSecond.cfg"
    "recovery-order GroupRecovery.tla GroupRecoveryLiarOrder.cfg"
    "recovery-join GroupRecovery.tla GroupRecoveryJoin.cfg"
    "removal-keep0 Removal.tla RemovalKeep0.cfg"
    "group-puppet-refound GroupChain.tla GroupChainLiarPuppetRefound.cfg"
)

# Expected failures that take minutes, each with the set that runs it:
# set|module|config|property|pattern, as in FAIL below.
HEAVY_FAIL=(
    "removal-keep0|Removal.tla|RemovalKeep0NoAsk.cfg|RejudgeConverges|<Tick.*<GetRemoval.*<Apply"
    "removal-keep0|Removal.tla|RemovalKeep0AskEmpty.cfg|RejudgeConverges|<Tick.*<Apply"
    "removal-keep0|Removal.tla|RemovalKeep0OneTime.cfg|RejudgeConverges|<Tick.*<Apply.*<Next.*<Deliver"
    "removal-keep0|Removal.tla|RemovalKeep0Dropped.cfg|RejudgeConverges|<DropSet"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryLiarSecondPending.cfg|PreviousKeyHonoured|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<Fetch"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryConfirmReplaces.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"confirm\".*<Fetch"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryRefoundClears.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"refound\".*<Fetch"
    "recovery-liar|GroupRecovery.tla|GroupRecoveryLiarReachTwoHeld.cfg|NeverTwoHeld|<Fetch"
    "recovery-order|GroupRecovery.tla|GroupRecoveryNoOrder.cfg|CancelHolds|kind \\|-> \"refound\".*<Fetch"
    "group-puppet-refound|GroupChain.tla|GroupChainTargetOnlyHold.cfg|RemovedGetsNoLaterKey|<ThiefSign.*<Prepare.*<PostRefound.*<FetchLiar"
    "group-puppet-refound|GroupChain.tla|GroupChainLiarPuppetReachHeld.cfg|NeverPuppetHeld|<PostRefound.*<FetchLiar"
)

# TLA_SET picks what to run: "main" (every configuration but the heavy
# ones, with the trace validator), one heavy set, or "all" (the default).
TLA_SET="${TLA_SET:-all}"
SETS="main all"
for entry in "${HEAVY[@]}"; do
    SETS="$SETS ${entry%% *}"
done
if [[ " $SETS " != *" $TLA_SET "* ]]; then
    echo "TLA_SET must be one of:$(tr ' ' '\n' <<<"$SETS" | sort -u | tr '\n' ' '), not $TLA_SET." >&2
    exit 1
fi

if [[ "$TLA_SET" == main || "$TLA_SET" == all ]]; then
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

JAR_PATH=""
if JAR_PATH="$(find_tla2tools)"; then
    echo "==> Found tla2tools.jar at $JAR_PATH"
elif [[ "${CI:-false}" == "true" ]]; then
    JAR_PATH="$HOME/.local/share/tla2tools.jar"
    mkdir -p "$(dirname "$JAR_PATH")"
    echo "==> CI=true: downloading tla2tools.jar ${TLA2TOOLS_VERSION} to $JAR_PATH..."
    curl -fsSL -o "$JAR_PATH" \
        "https://github.com/tlaplus/tlaplus/releases/download/${TLA2TOOLS_VERSION}/tla2tools.jar"
else
    echo "==> tla2tools.jar not found (set TLA2TOOLS_JAR or install to ~/.local/share/tla2tools.jar); skipping TLC."
    exit 0
fi

if [[ "${CI:-false}" == "true" ]]; then
    got="$(sha256_of "$JAR_PATH")"
    if [[ "$got" != "$TLA2TOOLS_SHA256" ]]; then
        echo "tla2tools.jar SHA-256 mismatch: expected $TLA2TOOLS_SHA256 (${TLA2TOOLS_VERSION}), got $got" >&2
        exit 1
    fi
fi

TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

tlc() { # module config
    (
        cd "$SCRIPT_DIR"
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers auto -cleanup -noGenerateSpecTE -metadir "$TMP_META/$2" \
            -config "$2" "$1"
    )
}

# Models that must pass: module and configuration.
PASS=(
    "InPlaceRotation.tla InPlaceRotation.cfg"
    "PoolLease.tla PoolLease.cfg"
    "MissionPass.tla MissionPass.cfg"
    "NotificationRecord.tla NotificationRecord.cfg"
    "SyncMerge.tla SyncMerge.cfg"
    "ClockSkew.tla ClockSkew.cfg"
    "ClockSkew.tla ClockSkewAllNew.cfg"
    "ClockSkew.tla ClockSkewRelayTime.cfg"
    "ClockSkew.tla ClockSkewUncappedApplied.cfg"
    "GroupRecovery.tla GroupRecoveryRefusePostdated.cfg"
    "GroupChain.tla GroupChainHeld.cfg"
    "ClockRepair.tla ClockRepair.cfg"
    "ClockRepair.tla ClockRepairEdge1.cfg"
    "GroupChain.tla GroupChainLiarRefound.cfg"
    "GroupChain.tla GroupChainBadBox.cfg"
    "GroupChain.tla GroupChainLiarBadBox.cfg"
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
    "Removal.tla|RemovalAtStamp.cfg|NoPostRemovalData|late \\|-> TRUE"
    "Removal.tla|RemovalFreezeMax.cfg|NoPostRemovalData|late \\|-> TRUE"
    "Removal.tla|RemovalNoLink.cfg|HonestRowsKept|<Forge.*<Write\\(\"R\".*<Remove"
    "Removal.tla|RemovalLiar.cfg|HonestRowsKept|<Forge"
    "Removal.tla|RemovalKeepReplaced.cfg|RejudgeConverges|<Apply"
    "GroupChain.tla|GroupChainLiarSplitAsWorded.cfg|OneChainAsWorded|<FetchLiar"
    "GroupChain.tla|GroupChainLiarRefoundAddedRemover.cfg|AddedRemoverHolds|kind \\|-> \"remove\", sg \\|-> \"P\".*<PostRefound"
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
    "GroupRecovery.tla|GroupRecoveryConfirmAny.cfg|PuppetNeverConfirms|kind \\|-> \"confirm\", sg \\|-> \"X\""
    "GroupRecovery.tla|GroupRecoveryNoWait.cfg|PendingWaits|kind \\|-> \"confirm\""
    "GroupRecovery.tla|GroupRecoveryNoCancelOnRefound.cfg|RecoveryCancels|<PersonRefound.*<ThiefSign"
    "GroupRecovery.tla|GroupRecoveryRelayTimeOnly.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Report"
    "GroupRecovery.tla|GroupRecoveryDnowOnly.cfg|PreviousKeyHonoured|<ClockJump.*<Report"
    "GroupRecovery.tla|GroupRecoveryRelayDropsPrev.cfg|FinalOnlyAfterReports|kind \\|-> \"confirm\".*<PersonRefound"
    "GroupRecovery.tla|GroupRecoveryRelayDropsPrevLocked.cfg|NeverLockedOut|<PersonRefound.*<ThiefSign"
    "GroupRecovery.tla|GroupRecoveryFinalEarly.cfg|FinalOnlyAfterReports|kind \\|-> \"final\".*<PersonRefound"
    "GroupRecovery.tla|GroupRecoverySecondPending.cfg|PreviousKeyHonoured|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<Fetch"
    "GroupRecovery.tla|GroupRecoverySecondPendingRelay.cfg|FinalOnlyAfterReports|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<PersonRefound"
    "GroupRecovery.tla|GroupRecoverySecondPendingLocked.cfg|NeverLockedOut|<ThiefSign.*<ThiefSign.*<ThiefSign.*<ThiefSign.*<PersonRefound"
    "GroupRecovery.tla|GroupRecoveryNewerOverwritesPrev.cfg|PreviousKeyHonoured|<ThiefSign.*<ThiefSign.*<ThiefSign.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryRemovedStopsCounting.cfg|FinalOnlyAfterReports|kind \\|-> \"remove\".*kind \\|-> \"final\".*<PersonRefound"
    "GroupRecovery.tla|GroupRecoveryNoCosigCheck.cfg|RecoverySignerEntitled|kind \\|-> \"rset_now\""
    "GroupRecovery.tla|GroupRecoveryNoCosigAlways.cfg|AlwaysRecoverable|kind \\|-> \"rset_now\""
    "GroupRecovery.tla|GroupRecoverySecondPendingSigner.cfg|RecoverySignerEntitled|kind \\|-> \"propose\".*kind \\|-> \"confirm\".*kind \\|-> \"propose\""
    "GroupRecovery.tla|GroupRecoveryStatedPrev.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoWaitKeyKept.cfg|RecoveryKeyKept|kind \\|-> \"confirm\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryNoServedTime.cfg|ServedTimeChecked|<Fetch"
    "GroupRecovery.tla|GroupRecoveryJoinAnyRow.cfg|RecoverySignerEntitled|<Join.*<Fetch"
    "ClockSkew.tla|ClockSkewRelayUncapped.cfg|CapBounded|<Collude.*<Deliver"
    "OwnRecord.tla|OwnRecordHostId.cfg|OwnRecordHostId|hid \\|-> \"O\""
    "Removal.tla|RemovalCounter.cfg|NoPostRemovalData|forged \\|-> TRUE"
    "Removal.tla|RemovalNoDeviceLink.cfg|DeviceLinkCheck|<Forge.*<Deliver"
    "Removal.tla|RemovalNoAsk.cfg|HonestRowsKept|<Remove"
    "Removal.tla|RemovalNoDescend.cfg|HonestRowsKept|<Remove"
    "Removal.tla|RemovalWait.cfg|RemovalNeverWaits|violated by the initial state"
    "Removal.tla|RemovalNoForkCheck.cfg|EquivocationShown|<Forge"
    "Removal.tla|RemovalAckThenDrop.cfg|OldEpochToFace|<Write\\(\"[AB]\""
    "GroupChain.tla|GroupChainPuppetRecovery.cfg|AlwaysRecoverable|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"X\""
    "GroupChain.tla|GroupChainNoHold.cfg|RemovalBindsSeen|<PostRefound"
    "GroupChain.tla|GroupChainHeldKeepDisplaced.cfg|NoEpochToDisplaced|<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainRelayNoChecks.cfg|RelayRefusesInvalid|<ThiefSign"
    "GroupChain.tla|GroupChainApplyBadBox.cfg|InvalidNeverHead|bad \\|-> \"P\""
    "GroupChain.tla|GroupChainReplay.cfg|RefoundNotReplayed|<PostRefound.*<HonestSign\\(\"P\"\\).*<FetchLiar.*<FetchLiar"
    "GroupChain.tla|GroupChainReplayEqual.cfg|NoRollback|kind \\|-> \"refound\""
    "GroupChain.tla|GroupChainSoleRset.cfg|AlwaysRecoverable|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"R\""
    "GroupChain.tla|GroupChainSoleRsetKey.cfg|RecoveryKeyKept|kind \\|-> \"rset\", sg \\|-> \"R\", co \\|-> \"R\""
    "GroupChain.tla|GroupChainBearer.cfg|AlwaysRecoverable|<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainRace.cfg|AlwaysRecoverable|<Prepare.*<(HonestSign|ThiefSign).*<PostRefound"
    "GroupChain.tla|GroupChainStaleRefound.cfg|AddedRemoverHolds|kind \\|-> \"remove\", sg \\|-> \"P\".*<Prepare.*<PostRefound"
    "GroupChain.tla|GroupChainNoApproves.cfg|SignerEntitled|sg \\|-> \"X\""
    "GroupChain.tla|GroupChainNoStateCheck.cfg|CascadeApplied|kind \\|-> \"remove\", sg \\|-> \"R\""
    "GroupChain.tla|GroupChainNoCapsCheck.cfg|CapsBounded|\"app\""
    "GroupChain.tla|GroupChainNoBoxesCheck.cfg|EpochToMembersOnly|kind \\|-> \"remove\", sg \\|-> \"R\""
    "GroupChain.tla|GroupChainNoPost.cfg|Resealed|<PostRefound"
    "GroupChain.tla|GroupChainSealOnSign.cfg|NoSealUnderRefused|<HonestSign"
    "GroupChain.tla|GroupChainGhVOnly.cfg|SplitShown|<Deliver"
    "GroupChain.tla|GroupChainGhVOnlyOneChain.cfg|OneChain|<FetchLiar.*<Deliver"
    "GroupChain.tla|GroupChainPostRegardless.cfg|RemovedGetsNoLaterKey|kind \\|-> \"remove\", sg \\|-> \"P\".*<PostRefound.*<FetchLiar"
    "GroupChain.tla|GroupChainSealWhileHeld.cfg|HeldSealsNothing|<PostRefound.*<FetchLiar.*<Seal"
    "GroupChain.tla|GroupChainAnyParent.cfg|RaceOneWins|<HonestSign"
    "GroupChain.tla|GroupChainAnyParentStale.cfg|StaleSignerVoid|<FetchHonest"
    "GroupRecovery.tla|GroupRecoveryOldFinalRefound.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"refound\".*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryOldFinalSecond.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"propose\".*kind \\|-> \"confirm\".*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryJoinNoHandover.cfg|PreviousKeyHonouredJoined|<PersonAdd.*<Join"
    "NotificationRecord.tla|NotificationRecordMutant.cfg|RequestIdIsOneWriters|<(Report|Resend)\\(.*<(Report|Resend)\\("
    # Witnesses.
    "ClockSkew.tla|ClockSkewReachFlag.cfg|NeverFlagOn|<EnableFlag"
    "ClockSkew.tla|ClockSkewReachFlagOff.cfg|NeverFlagTurnedOff|<SignIn"
    "ClockRepair.tla|ClockRepairReach.cfg|NeverRepairedFar|<Repair"
    "Removal.tla|RemovalReach.cfg|NeverForgedDelivered|forged \\|-> TRUE"
    "GroupRecovery.tla|GroupRecoveryReachConfirmed.cfg|NeverConfirmed|kind \\|-> \"confirm\""
    "GroupRecovery.tla|GroupRecoveryReachFinal.cfg|NeverFinal|kind \\|-> \"final\""
    "GroupRecovery.tla|GroupRecoveryLiarReachStated.cfg|NeverStatedLieOnChain|<ThiefSign"
    "GroupRecovery.tla|GroupRecoveryReachPrevRefound.cfg|NeverPrevRefound|<PersonRefound.*<Fetch"
    "GroupChain.tla|GroupChainReachRefound.cfg|NeverRefounded|<PostRefound"
    "GroupChain.tla|GroupChainReachThiefFirst.cfg|NeverThiefFirst|<ThiefSign"
    "GroupChain.tla|GroupChainReachKept.cfg|NeverCascadeKept|keep \\|-> \\{\"P\"\\}"
    "GroupChain.tla|GroupChainReachSplit.cfg|NeverSplitShown|<FetchLiar"
    "GroupChain.tla|GroupChainReachAddedN.cfg|NeverAddedN|tgt \\|-> \"N\""
    "GroupChain.tla|GroupChainReachHeld.cfg|NeverHeld|<PostRefound"
    "GroupChain.tla|GroupChainLiarReachOneWay.cfg|NeverOneSided|<Deliver"
    "GroupChain.tla|GroupChainReachBadBox.cfg|NeverBadBoxRefused|bad \\|-> \"P\""
    "GroupChain.tla|GroupChainLiarReachBadBox.cfg|NeverBadBoxRefused|bad \\|-> \"P\""
    "GroupChain.tla|GroupChainReachRset.cfg|NeverRsetByPerson|kind \\|-> \"rset\", sg \\|-> \"P\", co \\|-> \"K0\""
    "GroupChain.tla|GroupChainHeldReachRemovalSeals.cfg|NeverRemovalSealsToHeld|<HonestSign"
    "GroupRecovery.tla|GroupRecoveryLiarPuppetReachConfirmRefused.cfg|NeverPuppetConfirmRefusedAlone|kind \\|-> \"confirm\", sg \\|-> \"X\".*<Fetch"
    "GroupRecovery.tla|GroupRecoveryLiarReachSecondRefused.cfg|NeverSecondProposalRefused|<Fetch.*<Fetch.*<Fetch"
    "GroupRecovery.tla|GroupRecoveryReachFinalAfterRemoval.cfg|NeverFinalAfterRemoval|kind \\|-> \"remove\".*kind \\|-> \"final\""
    "GroupRecovery.tla|GroupRecoveryReachProposerRemoved.cfg|NeverProposerRemoved|<PersonRemove"
    "GroupRecovery.tla|GroupRecoveryReachPostdatedRemoval.cfg|NeverPostdatedRemoval|<Fetch"
)

expect_fail() {
    local module="$1" config="$2" property="$3" pattern="$4"
    echo "==> Expecting $config to violate $property..."
    out="$TMP_META/$config.out"
    if tlc "$module" "$config" >"$out" 2>&1; then
        cat "$out"
        echo "$config passed, but it must violate $property." >&2
        exit 1
    fi
    if ! grep -Eq "(Invariant|property) $property is violated" "$out"; then
        cat "$out"
        echo "$config failed, but not by violating $property." >&2
        exit 1
    fi
    # The pattern is matched against the output with whitespace runs
    # folded to one space, since TLC prints a record over several lines.
    if [[ -n "$pattern" ]] && ! tr -s ' \n\t' '   ' <"$out" | grep -Eq "$pattern"; then
        cat "$out"
        echo "$config violated $property, but its counterexample does not match: $pattern" >&2
        exit 1
    fi
    grep -E "^State [0-9]+: <" "$out" | sed 's/ line [0-9].*//' | sed 's/^/    /' || true
}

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

if [[ "$TLA_SET" != main && "$TLA_SET" != all ]]; then
    echo "==> The $TLA_SET TLA+ checks passed."
    exit 0
fi

for entry in "${PASS[@]}"; do
    read -r module config <<<"$entry"
    echo "==> Running TLC on $module with $config..."
    tlc "$module" "$config"
done

for entry in "${FAIL[@]}"; do
    IFS='|' read -r module config property pattern <<<"$entry"
    expect_fail "$module" "$config" "$property" "$pattern"
done

# The mission actor's models. Each liar configuration breaks one rule on
# purpose, and TLC must report the named invariant violated.
run_model() {
    local module="$1" cfg="$2"
    echo "==> Running TLC on $module.tla with $cfg..."
    (
        cd "$SCRIPT_DIR"
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers auto -metadir "$TMP_META/$cfg" \
            -config "$cfg" "$module.tla"
    )
}

expect_violation() {
    local module="$1" cfg="$2" invariant="$3"
    local out="$TMP_META/$cfg.log"
    echo "==> Running TLC on $module.tla with $cfg (must fail $invariant)..."
    if (
        cd "$SCRIPT_DIR"
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers auto -metadir "$TMP_META/$cfg" \
            -config "$cfg" "$module.tla"
    ) >"$out" 2>&1; then
        echo "The liar configuration $cfg passed: $invariant cannot fail." >&2
        exit 1
    fi
    if ! grep -q "Invariant $invariant is violated" "$out"; then
        cat "$out" >&2
        echo "The liar configuration $cfg failed for another reason." >&2
        exit 1
    fi
    echo "==> $cfg fails $invariant, as it must."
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
expect_violation MissionActorDefinition MissionActorDefinitionMutantDisplacePerson.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantRevertUnchecked.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantNoOwnerCheck.cfg SelfChangeNarrows
expect_violation MissionActorDefinition MissionActorDefinitionMutantStoredChild.cfg ChildWithinParent
expect_violation MissionActorDefinition MissionActorDefinitionMutantMidStepMove.cfg StepUnderPin

run_model MissionActorMove MissionActorMove.cfg
expect_violation MissionActorMove MissionActorMoveMutantDirectLeft.cfg EventsToOneMailbox
expect_violation MissionActorMove MissionActorMoveMutantNoFromCheck.cfg OneParent
expect_violation MissionActorMove MissionActorMoveMutantKeepPlanned.cfg ActsOnlyAsParent
expect_violation MissionActorMove MissionActorMoveMutantNoStartCheck.cfg ActsOnlyAsParent
expect_violation MissionActorMove MissionActorMoveMutantKeepReserve.cfg FuelOnce

echo "==> All TLA+ checks and trace validations passed."
