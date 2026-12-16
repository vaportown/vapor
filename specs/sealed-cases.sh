# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
# shellcheck shell=bash

# Keep counterexamples for each rule, a legal omission, and a successful run.
SEALED_CASES=(
    "UploadReview.tla UploadReview.cfg"
    "UploadReview.tla|UploadReviewStale.cfg|FreshChoice|<ReadPreview.*<Edit.*<Decide"
    "UploadReview.tla|UploadReviewSkip.cfg|OnlyApproved|<Decide.*<Edit.*<Prepare.*<HandOff"
    "UploadReview.tla|UploadReviewIdentity.cfg|SameIdentity|<Prepare.*<ChangeIdentity.*<HandOff"
    "UploadReview.tla|UploadReviewCut.cfg|CutoverStops|<Prepare.*<EndLegacy.*<HandOff"
    "UploadReview.tla|UploadReviewReplace.cfg|ExactRow|<Prepare.*<Edit.*<HandOff"
    "UploadReview.tla|UploadReviewGrant.cfg|SameGrant|<Prepare.*<Decide.*<HandOff"
    "UploadReview.tla|UploadReviewPut.cfg|CutoverStops|<Prepare.*<EndLegacy.*<HandOff"
    "UploadReview.tla|UploadReviewPost.cfg|CutoverStops|<Prepare.*<HandOff.*<EndLegacy.*<HandOff"
    "UploadReview.tla|UploadReviewReach.cfg|NeverDelivered|<Decide.*<Prepare.*<HandOff.*<HandOff"
    "SealedSync.tla SealedSync.cfg"
    "SealedSync.tla|SealedSyncSplit.cfg|NoWatermarkSkip|<Offer.*b1.*<Crash"
    "SealedSync.tla|SealedSyncAckAdvances.cfg|NoWatermarkSkip|<Receipt.*cursor.*2"
    "SealedSync.tla|SealedSyncWrongAck.cfg|ReceiptExact|<Receipt.*other"
    "SealedSync.tla|SealedSyncRewrite.cfg|ReplayStable|<Commit.*<Replay.*fork"
    "SealedSync.tla|SealedSyncUnsigned.cfg|RelayCannotForge|unsigned.*<Commit"
    "SealedSync.tla|SealedSyncScope.cfg|RelayCannotForge|foreign.*<Commit"
    "SealedSync.tla|SealedSyncMember.cfg|ValidAtStamp|inactive.*<Commit"
    "SealedSync.tla|SealedSyncUnlisted.cfg|NoUnlistedTables|unlisted.*<Commit"
    "SealedSync.tla|SealedSyncBridge.cfg|LegacyNeverGroup|legacy.*<Commit"
    "SealedSync.tla|SealedSyncIdle.cfg|CutoverConsented|<Advertise.*<Cutover"
    "SealedSync.tla|SealedSyncStaleHead.cfg|CutoverConsented|<Advertise.*<PinRemoval.*<Cutover"
    "SealedSync.tla|SealedSyncMissing.cfg|RemovedExcluded|(<Poll.*<PinRemoval|<PinRemoval.*<Poll)"
    "SealedSync.tla|SealedSyncFork.cfg|RemovedExcluded|<Offer.*fork.*<Commit.*<PinRemoval"
    "SealedSync.tla|SealedSyncBackdate.cfg|NoBackdateAfterRemoval|<Offer.*b3.*<Commit"
    "SealedSync.tla|SealedSyncHeld.cfg|ClientRelayAgree|<Offer.*b1.*<Commit"
    "SealedSync.tla|SealedSyncRelease.cfg|ConvergeWithHeld|<Commit.*<Poll"
    "SealedSync.tla|SealedSyncOmission.cfg|EqualCursorEnough|<Offer.*b3.*<Commit.*cursor.*3"
    "SealedSync.tla|SealedSyncReach.cfg|NeverCompleted|<Receipt.*<Crash.*<Commit.*<Replay.*<PinRemoval.*<Commit.*<Poll"
)
