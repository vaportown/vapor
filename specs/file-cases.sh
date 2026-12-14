# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
# shellcheck shell=bash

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
