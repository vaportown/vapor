#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

echo "==> Running trace validator self-test..."
python3 "$SCRIPT_DIR/validate_trace.py" --self-test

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
    JAR_PATH="/tmp/tla2tools.jar"
    echo "==> CI=true: downloading tla2tools.jar to $JAR_PATH..."
    curl -fsSL -o "$JAR_PATH" \
        "https://github.com/tlaplus/tlaplus/releases/latest/download/tla2tools.jar"
else
    echo "==> tla2tools.jar not found (set TLA2TOOLS_JAR or install to ~/.local/share/tla2tools.jar); skipping TLC."
    exit 0
fi

TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

echo "==> Running TLC on InPlaceRotation.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/rotation" \
        -config InPlaceRotation.cfg InPlaceRotation.tla
)

echo "==> Running TLC on PoolLease.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/pool" \
        -config PoolLease.cfg PoolLease.tla
)

echo "==> Running TLC on MissionPass.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/mission" \
        -config MissionPass.cfg MissionPass.tla
)

echo "==> Running TLC on NotificationRecord.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/notification" \
        -config NotificationRecord.cfg NotificationRecord.tla
)

echo "==> Running TLC on NotificationRecord.tla with the writer check removed (must fail)..."
MUTANT_OUT="$TMP_META/notification-mutant.log"
if (
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/notification-mutant" \
        -config NotificationRecordMutant.cfg NotificationRecord.tla
) >"$MUTANT_OUT" 2>&1; then
    echo "The mutant model passed: RequestIdIsOneWriters cannot fail." >&2
    exit 1
fi
if ! grep -q "Invariant RequestIdIsOneWriters is violated" "$MUTANT_OUT"; then
    cat "$MUTANT_OUT" >&2
    echo "The mutant model failed for another reason." >&2
    exit 1
fi
echo "==> The mutant model fails RequestIdIsOneWriters, as it must."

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

echo "==> All TLA+ checks and trace validations passed."
