#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Checks the TLA+ models with TLC. The models must pass. Each broken copy must fail, and
# for its own reason: a check that can't fail proves nothing. Needs Java and Python.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
export PYTHONDONTWRITEBYTECODE=1
java -version >/dev/null 2>&1 || { echo "Install a Java runtime to check the models." >&2; exit 1; }
jar=$(python3 tla2tools.py) # Downloads the pinned checker once and verifies it every time.
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT

tlc() { # model, configuration
  java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -deadlock -workers auto -cleanup -noGenerateSpecTE \
    -metadir "$logs/$2.states" -config "$2.cfg" "$1.tla" > "$logs/$2" 2>&1
}

passes() { # model, configuration
  if tlc "$1" "$2" && grep -qx 'Model checking completed. No error has been found.' "$logs/$2" &&
    grep -Ex '[0-9,]+ states generated, [0-9,]+ distinct states found, 0 states left on queue\.' "$logs/$2"; then
    echo "$2 passes."
  else
    cat "$logs/$2"
    echo "$2 must pass." >&2
    exit 1
  fi
}

fails() { # model, configuration, property, steps that the counterexample must contain
  if tlc "$1" "$2"; then echo "$2 passed, but it must break $3." >&2; exit 1; fi
  # TLC prints a state over several lines, so the steps are matched on one long line.
  if grep -Eq "^Error: (Invariant|Action property|Temporal property) $3 (is|was) violated\.$" "$logs/$2" &&
    [[ $(grep -c '^Error: .* violated\.$' "$logs/$2") == 1 ]] && grep -q '^Finished in ' "$logs/$2" &&
    tr -s ' \n\t' '   ' < "$logs/$2" | grep -Eq "$4"; then
    echo "$2 breaks $3, as it must."
  else
    cat "$logs/$2"
    echo "$2 must break $3." >&2
    exit 1
  fi
}

passes InPlaceRotation InPlaceRotation
passes InPlaceRotation InPlaceRotationProgress
passes PoolLease PoolLease
passes PoolLease PoolLeaseHandoff
passes NotificationRecord NotificationRecord
passes QuestionRecovery QuestionRecovery
passes ExclusiveSlot ExclusiveSlot
passes UpdateLifecycle UpdateLifecycle
passes InboxDelivery InboxDelivery
passes HomeFeedSync HomeFeedSync
passes HomeFeedSync HomeFeedSyncMultiRow
passes SessionRecovery SessionRecovery
passes SessionApproval SessionApproval
passes SessionApproval SessionApprovalProgress

fails InPlaceRotation InPlaceRotationMutantRetire KeepTypedReplacement \
  '<ReplacementUserTyped.*last_replacement_disposition = "retired"'
fails InPlaceRotation InPlaceRotationMutantRepeat BackToRunning '<ReplacementLeased.*Back to state'
fails PoolLease PoolLeaseMutantKeep NoDoubleLease '<AcquireLease.*<AcquireLease.*<Promote'
fails PoolLease PoolLeaseMutantExpiry NoExpiredHoldings '<AcquireLease.*<TickAndExpire.*<TickAndExpire'
fails PoolLease PoolLeaseWitnessExtend NeverExtended '<AcquireLease.*<TickAndExpire.*<RenewLease'
fails PoolLease PoolLeaseWitnessPromote NeverPromoted '<AcquireLease.*<AcquireLease.*<Promote'
fails NotificationRecord NotificationRecordMutant RequestIdIsOneWriters '<(Report|Resend)\(.*<(Report|Resend)\('
fails QuestionRecovery QuestionRecoveryLostWrite WriteAccountedFor '<Storage.*<Report'
fails QuestionRecovery QuestionRecoveryLostRead ReadAccountedFor '<Report.*<Read'
fails QuestionRecovery QuestionRecoveryStale NeverRewind '<Report.*<Claim.*<Report.*<Commit'
fails QuestionRecovery QuestionRecoveryQuiet CatchesUp '<Read.*<Storage'
fails ExclusiveSlot ExclusiveSlotMutantSwitchWhileLeased NoMidTurnKickout \
  '<AcquireLease.*<MarkExhausted.*<BeginSwitch.*<SignOut'
fails ExclusiveSlot ExclusiveSlotMutantAliasLeak NoLegacyAliasLease '<AcquireLease.*legacy'
fails ExclusiveSlot ExclusiveSlotMutantDrainStarve DrainAndSwitchLiveness \
  '<MarkExhausted.*<AcquireLease.*Back to state'
fails ExclusiveSlot ExclusiveSlotMutantRestartStuck DrainAndSwitchLiveness \
  '<MarkExhausted.*<BeginSwitch.*<DaemonRestart'
fails UpdateLifecycle UpdateLifecycleMutantInterruptJob NoRestartInterruptsJob \
  '<(LandingStart|MissionPublishTurn).*<DaemonTick'
fails UpdateLifecycle UpdateLifecycleMutantSingleTick NoRestartInterruptsJob \
  '<MissionCheckHold.*<DaemonTick'
fails UpdateLifecycle UpdateLifecycleMutantDowngrade NoUnexpectedDowngrade \
  '<(ManualInstallStart|BgStartAuto)\(.*<(ManualInstallActivate|BgActivate)'
fails UpdateLifecycle UpdateLifecycleMutantReinstallPaused AutoRespectsPauseAndBlocked \
  '<ManualRollbackWriteConfig.*<BgActivate'
fails UpdateLifecycle UpdateLifecycleMutantInstallBlocked AutoRespectsPauseAndBlocked \
  '<WithdrawRelease\(.*<BgActivate'
fails UpdateLifecycle UpdateLifecycleMutantLostPauseCrash PausePreservedOnCrash \
  '<ManualRollbackStart.*<CliCrash.*<DaemonResume'
fails InboxDelivery InboxDeliveryMutantTypeIntoDialog NoTypeIntoGuard \
  '<Claim.*<Toggle(Dialog|Approval|Draft).*<(TypeText|PressEnter)'
fails InboxDelivery InboxDeliveryMutantSuperseded NoSupersededTyped \
  '<Queue\(.*<Queue\(.*<Claim.*<TypeText'
fails InboxDelivery InboxDeliveryMutantLostClaim AtLeastOnceAccounting \
  '<Queue\(.*<Claim.*<WrapperCrash'
fails InboxDelivery InboxDeliveryMutantNoExpiry EventuallySettled \
  '<Claim.*<WrapperCrash.*<WrapperRestart'
fails HomeFeedSync HomeFeedSyncMutantStaleDelta SnapshotBeforeDelta \
  '<Disconnect.*<OpenFeed.*<InjectStaleFirstDelta.*<ClientReceive'
fails HomeFeedSync HomeFeedSyncMutantSeqGap SnapshotBeforeDelta \
  '<DaemonEmitChange.*<CorruptOrGapWire.*<ClientReceive'
fails HomeFeedSync HomeFeedSyncMutantDroppedLook EventualStateEquivalence \
  '<ClientLook\(\{\}\).*<ClientLook\(\{"a"\}\).*<ApplyLook'
fails HomeFeedSync HomeFeedSyncMutantSilentMismatch FormatMismatchSafe \
  '<ToggleFormat.*<OpenFeed'
fails HomeFeedSync HomeFeedSyncMutantLostCoalesce WakeAccountedFor \
  '<DaemonEmitAll.*<DaemonMutate'
fails SessionRecovery SessionRecoveryMutantDuplicate SingleLiveOwner \
  '<WrapperClaimAndStart\(.*<WrapperClaimAndStart\('
fails SessionRecovery SessionRecoveryMutantResurrectClosed NoResurrectClosedOrRefused \
  '<(ManualClose|RexRefuseOpen|SettleTimeout).*<ClaimRexRestore\('
fails SessionRecovery SessionRecoveryMutantUnboundedRetry BoundedRecoveries \
  '<(RecoverLostSession|ClaimRexRestore).*<(RecoverLostSession|ClaimRexRestore).*<(RecoverLostSession|ClaimRexRestore)'
fails SessionRecovery SessionRecoveryMutantPidHijack WrapperOwnershipSound \
  '<(WrapperCrash|RexCrash).*<OsRecyclePid\(.*<DaemonStart'
fails SessionRecovery SessionRecoveryMutantStuckStart EventualConvergence \
  '<DaemonCrash.*<DaemonStart|<SettleTimeout.*<WrapperCrash\('
fails SessionApproval SessionApprovalMutantStaleRev NoStaleRevision \
  '<HookBegin.*<PersonChange\(FALSE\).*<PersonChange\(TRUE\).*<JudgeApproveCommit'
fails SessionApproval SessionApprovalMutantRexLeak NoRexRecoveryLeak \
  '<RexRecover.*<HookBegin.*<JudgeApproveCommit'
fails SessionApproval SessionApprovalMutantRecycledPid NoIdentityOrBirthMismatch \
  '<HookBegin.*<ProcessRecycle.*<JudgeApproveCommit'
fails SessionApproval SessionApprovalMutantEvictStale NoRestrictedOrStaleExecution \
  '<WrapperOfferSync.*<WrapperGoStale.*<HookBegin.*<HookWaitExpire.*<JudgeApproveCommit'

passes Telemetry Telemetry
fails Telemetry TelemetryLost NoLoss '<Record.*<Begin.*<LoseReply'
fails Telemetry TelemetryReused OnlyCurrent '<Record.*<Revoke.*<Begin'
fails Telemetry TelemetryLate NoLoss '<Begin.*<Revoke.*<Record.*<Ack'

passes UpdateTelemetry UpdateTelemetry
fails UpdateTelemetry UpdateTelemetryStale MatchingRelease '<Switch.*<Serve'
fails UpdateTelemetry UpdateTelemetryDuplicate AtMostOnce '<Switch.*<Serve.*<(Serve|Switch)'
fails UpdateTelemetry UpdateTelemetryReset SameInstall '<Switch.*<Reset.*<Serve'
