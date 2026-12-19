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
    "recovery-unconfirmed GroupRecovery.tla GroupRecoveryUnconfirmed.cfg"
    "recovery-other GroupRecovery.tla GroupRecoveryOther.cfg"
    "recovery-liar GroupRecovery.tla GroupRecoveryLiar.cfg"
    "recovery-liar-puppet GroupRecovery.tla GroupRecoveryLiarPuppet.cfg"
    "recovery-timed GroupRecovery.tla GroupRecoveryLiarTimed.cfg"
    "recovery-timed-unconfirmed GroupRecovery.tla GroupRecoveryLiarTimedUnconfirmed.cfg"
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
    "removal-keep0-ask|Removal.tla|RemovalKeep0NoAsk.cfg|RejudgeConverges|<Tick.*<GetRemoval.*<Apply"
    "removal-keep0-ask|Removal.tla|RemovalKeep0AskEmpty.cfg|RejudgeConverges|<Tick.*<Apply"
    "removal-keep0-compare|Removal.tla|RemovalKeep0OneTime.cfg|RejudgeConverges|<Tick.*<Apply.*<Next.*<Deliver"
    "removal-keep0-compare|Removal.tla|RemovalKeep0Dropped.cfg|RejudgeConverges|<DropSet"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryLiarSecondPending.cfg|PreviousKeyHonoured|kind \\|-> \"confirm\".*<Fetch\\(\"P\"\\).*stopped = \\[P \\|-> TRUE\\]"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryConfirmReplaces.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"confirm\".*<Fetch"
    "recovery-timed-second|GroupRecovery.tla|GroupRecoveryRefoundClears.cfg|PreviousKeyHonoured|kind \\|-> \"final\".*kind \\|-> \"refound\".*<Fetch"
    "recovery-liar-reach|GroupRecovery.tla|GroupRecoveryLiarReachTwoHeld.cfg|NeverTwoHeld|<Fetch"
    "recovery-order|GroupRecovery.tla|GroupRecoveryBarredRows.cfg|EarliestHeldWins|<Join.*<Fetch\\(\"N\"\\)"
    "group-puppet-refound-expected|GroupChain.tla|GroupChainTargetOnlyHold.cfg|RemovedGetsNoLaterKey|<ThiefSign.*<Prepare.*<PostRefound.*<FetchLiar"
    "group-puppet-refound-expected|GroupChain.tla|GroupChainLiarPuppetReachHeld.cfg|NeverPuppetHeld|<PostRefound.*<FetchLiar"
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
# validator), "files" or "sealed-sync" alone, one heavy set, or "all".
TLA_SET="${TLA_SET:-main}"
SETS="main main-sync main-sync-guards main-mission files sealed-sync all"
for entry in "${HEAVY[@]}"; do
    SETS="$SETS ${entry%% *}"
done
for entry in "${HEAVY_FAIL[@]}"; do
    SETS="$SETS ${entry%%|*}"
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
    heavy_sets="$({
        for entry in "${HEAVY[@]}"; do echo "${entry%% *}"; done
        for entry in "${HEAVY_FAIL[@]}"; do echo "${entry%%|*}"; done
    } | sort -u)"
    if [[ -z "$matrix" || "$matrix" != "$heavy_sets" ]]; then
        echo "The formal-tla-heavy matrix in ci.yml does not match the heavy sets in check.sh:" >&2
        diff <(echo "$heavy_sets") <(echo "$matrix") >&2 || true
        exit 1
    fi
    echo "==> The heavy job's matrix matches the heavy sets."
fi

if [[ "$TLA_SET" == sealed-sync || "$TLA_SET" == main || "$TLA_SET" == main-sync || "$TLA_SET" == all ]]; then
    python3 "$SCRIPT_DIR/sealed-sync-dst.py"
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

# Progress stays visible while the parallel workers buffer their traces.
# tlc_exit is the checker status. A negative control still has to match
# its expected diagnostic and counterexample.
exec 3>&1
search_origin=$SECONDS

complete_search() {
    # Read one invocation, including diagnostics after the success banner.
    # Progress lines can also contain counts, before the search is complete.
    LC_ALL=C awk '
        function positive(n) {
            return n ~ /^[1-9][0-9]*$/ || n ~ /^[1-9][0-9]?[0-9]?(,[0-9][0-9][0-9])+$/
        }
        /^Error:/ { bad = 1 }
        $0 == "Model checking completed. No error has been found." { done++ }
        /^[0-9,]+ states generated,/ {
            rows++
            if (done != 1 || !positive($1) || !positive($4) ||
                $0 !~ /^[0-9,]+ states generated, [0-9,]+ distinct states found, 0 states left on queue[.]$/) bad = 1
            gsub(/,/, "", $1)
            gsub(/,/, "", $4)
            if ($4 + 0 > $1 + 0) bad = 1
            print $1, $4
        }
        END { exit (bad || done != 1 || rows != 1) }
    ' "$1"
}

tlc() { # module config [short-control]
    local started=$SECONDS
    local meta counts rc=0 workers="${TLA_WORKERS:-auto}"
    local jvm_args=(-XX:+UseParallelGC)
    local tlc_args=(-checkpoint 0)
    # Short one-worker Mission controls finish before the optimizing
    # compiler repays its startup time. Keep full tiering for searches.
    if [[ "${3:-}" == short-control ]]; then
        jvm_args+=(-XX:TieredStopAtLevel=1)
    fi
    if [[ "$workers" == "auto" ]]; then
        jvm_args+=(-XX:MaxRAMPercentage=70.0)
        tlc_args+=(-fpmem 0.5)
    fi
    meta="$(mktemp -d "$TMP_META/meta.XXXXXX")" || return 1
    (
        cd "$SCRIPT_DIR" &&
        java "${jvm_args[@]}" -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers "$workers" "${tlc_args[@]}" -cleanup -noGenerateSpecTE -metadir "$meta/states" \
            -config "$2" "$1"
    ) 2>&1 | tee "$meta/check.log" || rc=$?
    if [[ "${GITHUB_ACTIONS:-false}" == true ]]; then
        printf 'model-search {"config":"%s","start_s":%d,"elapsed_s":%d,"tlc_exit":%d}\n' \
            "$2" "$((started - search_origin))" "$((SECONDS - started))" "$rc" >&3
    fi
    if [[ "$rc" == 0 ]]; then
        if ! counts="$(complete_search "$meta/check.log")"; then
            echo "TLC did not complete the search for $2." >&2
            rc=1
        elif [[ "${3:-}" == record ]]; then
            printf '%s %s\n' "$2" "$counts" >>"$TMP_META/searches" || rc=1
        fi
    fi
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

# shellcheck source=specs/file-cases.sh
source "$SCRIPT_DIR/file-cases.sh"
# shellcheck source=specs/sealed-cases.sh
source "$SCRIPT_DIR/sealed-cases.sh"

# Models that must pass: module and configuration.
PASS=(
    "InPlaceRotation.tla InPlaceRotation.cfg"
    "InPlaceRotation.tla InPlaceRotationProgress.cfg"
    "PoolLease.tla PoolLease.cfg"
    "PoolLease.tla PoolLeaseHandoff.cfg"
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
    # Rotation must reject retirement after typing and retries that lose exclusions.
    "InPlaceRotation.tla|InPlaceRotationMutantRetire.cfg|KeepTypedReplacement|<ReplacementUserTyped.*last_replacement_disposition = \"retired\""
    "InPlaceRotation.tla|InPlaceRotationMutantRepeat.cfg|BackToRunning|<ReplacementLeased.*Back to state"
    "PoolLease.tla|PoolLeaseMutantKeep.cfg|NoDoubleLease|<AcquireLease.*<AcquireLease.*<Promote"
    "PoolLease.tla|PoolLeaseMutantExpiry.cfg|NoExpiredHoldings|<AcquireLease.*<TickAndExpire.*<TickAndExpire"
    "PoolLease.tla|PoolLeaseWitnessExtend.cfg|NeverExtended|<AcquireLease.*<TickAndExpire.*<RenewLease"
    "PoolLease.tla|PoolLeaseWitnessPromote.cfg|NeverPromoted|<AcquireLease.*<AcquireLease.*<Promote"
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

one_violation() {
    # TLC also prefixes its trace headings with "Error:". Only those two
    # headings may accompany the expected violation in a finished run.
    LC_ALL=C awk -v expected="$2" '
        $0 ~ expected { found++; next }
        $0 == "Error: The behavior up to this point is:" { next }
        $0 == "Error: The following behavior constitutes a counter-example:" { next }
        /^Error:/ || /^Model checking completed[.]/ { bad = 1 }
        /^Finished in / { if (found != 1) bad = 1; finished++ }
        END { exit (bad || found != 1 || finished != 1) }
    ' "$1"
}

expect_fail() {
    local module="$1" config="$2" property="$3" pattern="$4" out status result
    echo "==> Expecting $config to violate $property..."
    out="$(mktemp "$TMP_META/out.XXXXXX")" || return 1
    if tlc "$module" "$config" >"$out" 2>&1; then
        cat "$out"
        rm -f "$out"
        echo "$config passed, but it must violate $property." >&2
        return 1
    else
        status=$?
    fi
    # Match both TLC's exit code and its complete named diagnostic. A partial
    # counterexample followed by an unrelated crash must not satisfy a control.
    case "$status" in
        12) result="^Error: Invariant $property is violated([.]| by the initial state:)$" ;;
        13) result="^Error: (Action property $property is violated|Temporal property $property was violated)[.]$" ;;
        *) result='' ;;
    esac
    if [[ -z "$result" ]] || ! one_violation "$out" "$result"; then
        cat "$out"
        rm -f "$out"
        echo "$config failed, but not by violating $property." >&2
        return 1
    fi
    # The pattern is matched against the output with whitespace runs
    # folded to one space, since TLC prints a record over several lines.
    if [[ -n "$pattern" ]] && ! tr -s ' \n\t' '   ' <"$out" | grep -E "$pattern" >/dev/null; then
        cat "$out"
        rm -f "$out"
        echo "$config violated $property, but its counterexample does not match: $pattern" >&2
        return 1
    fi
    grep -E "^State [0-9]+: <" "$out" | sed 's/ line [0-9].*//' | sed 's/^/    /' || true
    rm -f "$out"
    return 0
}

check_case() {
    local entry="$1" module config property pattern
    if [[ "$entry" == *"|"* ]]; then
        IFS='|' read -r module config property pattern <<<"$entry"
        TLA_WORKERS=1 expect_fail "$module" "$config" "$property" "$pattern"
    else
        read -r module config <<<"$entry"
        echo "==> Running TLC on $module with $config..."
        TLA_WORKERS=1 tlc "$module" "$config"
    fi
}

# Take the next unclaimed case when a worker finishes. Bash noclobber
# creates an exclusive claim. Keep the worker in each result name so two
# executions of one case cannot overwrite each other and pass unnoticed.
run_parallel() {
    local action="$1" workers="$2" per_case="$3"
    shift 3
    local cases=("$@") total="$#" pids=() logs=() queue w i pid failed=0
    if [[ "$total" -eq 0 || "$workers" -lt 1 ]]; then
        echo "No TLC cases or workers for $action" >&2
        return 1
    fi
    if [[ "$workers" -gt "$total" ]]; then workers="$total"; fi
    queue="$(mktemp -d "$TMP_META/queue.XXXXXX")" || return 1
    for ((w=0; w<workers; w++)); do
        (
            set +e
            rc=0
            for ((i=0; i<total; i++)); do
                if [[ -f "$queue/$i" ]]; then continue; fi
                if ! (set -C; : >"$queue/$i") 2>/dev/null; then
                    if [[ -f "$queue/$i" ]]; then continue; fi
                    echo "Could not claim TLC case ${cases[$i]}" >&2
                    rc=1
                    continue
                fi
                "$action" "${cases[$i]}" "$per_case" >"$queue/$i.$w" 2>&1 || rc=1
            done
            exit "$rc"
        ) &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then failed=1; fi
    done
    for ((i=0; i<total; i++)); do
        logs=("$queue/$i."*)
        if [[ "${#logs[@]}" -gt 1 ]]; then
            echo "Duplicate TLC results for ${cases[$i]}" >&2
            failed=1
        elif [[ ! -s "${logs[0]:-}" ]]; then
            echo "Missing TLC result for ${cases[$i]}" >&2
            failed=1
        elif ! cat "${logs[0]}"; then
            failed=1
        fi
    done
    return "$failed"
}

run_fail_entry() {
    local entry="$1" module config property pattern
    IFS='|' read -r module config property pattern <<<"$entry"
    TLA_WORKERS="${2:-1}" expect_fail "$module" "$config" "$property" "$pattern"
}

run_fail_guards() {
    local workers per_case=2
    workers="$(tla_parallel_workers)"
    if [[ "$workers" -gt 2 ]]; then workers=2; fi
    if [[ "$workers" -gt "${#FAIL_GUARDS[@]}" ]]; then workers="${#FAIL_GUARDS[@]}"; fi
    if [[ "$workers" -eq 1 ]]; then per_case="auto"; fi
    run_parallel run_fail_entry "$workers" "$per_case" "${FAIL_GUARDS[@]}"
}

if [[ "$TLA_SET" == sealed-sync || "$TLA_SET" == main || "$TLA_SET" == main-sync || "$TLA_SET" == all ]]; then
    run_parallel check_case "$(tla_parallel_workers)" 1 "${SEALED_CASES[@]}"
    if [[ "$TLA_SET" == sealed-sync ]]; then
        echo "==> The sealed sync checks passed."
        exit 0
    fi
fi

if [[ "$TLA_SET" == files || "$TLA_SET" == main || "$TLA_SET" == main-sync || "$TLA_SET" == all ]]; then
    run_parallel check_case "$(tla_parallel_workers)" 1 "${FILE_CASES[@]}"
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
        tlc "$module" "$config" record
    done
    python3 -IB "$SCRIPT_DIR/check_search.py" "$JAR_PATH" "$TMP_META/searches"

    run_parallel run_fail_entry "$(tla_parallel_workers)" 1 "${FAIL[@]}"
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
    echo "==> Running TLC on $1.tla with $2..."
    tlc "$1.tla" "$2"
}

MISSION_VIOLATIONS=()

expect_violation() {
    # Start longer searches first so a worker can still take more cases
    # after a short check. Full tiering pays off on these larger graphs.
    case "${4:-short-control}" in
        full)
            if [[ ${#MISSION_VIOLATIONS[@]} -gt 0 ]]; then
                MISSION_VIOLATIONS=("$1|$2|$3|full" "${MISSION_VIOLATIONS[@]}")
            else
                MISSION_VIOLATIONS+=("$1|$2|$3|full")
            fi
            ;;
        short-control)
            MISSION_VIOLATIONS+=("$1|$2|$3|short-control")
            ;;
        *)
            echo "Unknown TLC startup mode for $2" >&2
            return 1
            ;;
    esac
}

run_violation_entry() {
    local entry="$1" module cfg invariant mode out status
    IFS='|' read -r module cfg invariant mode <<<"$entry"
    out="$(mktemp "$TMP_META/out.XXXXXX")" || return 1
    echo "==> Running TLC on $module.tla with $cfg (must fail $invariant)..."
    if TLA_WORKERS=1 tlc "$module.tla" "$cfg" "$mode" >"$out" 2>&1; then
        cat "$out" >&2
        rm -f "$out"
        echo "The liar configuration $cfg passed: $invariant cannot fail." >&2
        return 1
    else
        status=$?
    fi
    if [[ "$status" != 12 ]] || ! one_violation "$out" "^Error: Invariant $invariant is violated[.]$"; then
        cat "$out" >&2
        rm -f "$out"
        echo "The liar configuration $cfg failed for another reason." >&2
        return 1
    fi
    rm -f "$out"
    echo "==> $cfg fails $invariant, as it must."
    return 0
}

# shellcheck source=specs/mission-cases.sh
source "$SCRIPT_DIR/mission-cases.sh"

run_parallel run_violation_entry "$(tla_parallel_workers)" 1 "${MISSION_VIOLATIONS[@]}"

echo "==> All TLA+ checks and trace validations passed."
