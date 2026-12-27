// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [work.request] A claim spends the permission. Even after a handoff or
//! interruption, the runner reports against that same job and original owner.

use super::{Actor, Record, check, key, text};
use vapor_proto::work::{Outcome, Upgrade, UpgradeEdit as Change, UpgradePhase as Phase};

const WINDOW: u64 = 30 * 60;

fn hex(value: &str, digits: usize) -> bool {
    value.len() == digits
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_clone(outcome: Outcome, clone_id: &str) -> Result<(), String> {
    key(clone_id)?;
    check(
        (outcome == Outcome::NeverStarted) == (clone_id == "none"),
        "Give the clone ID. Use none only when the upgrade never started.",
    )
}

pub(super) fn validate(change: &Change) -> Result<(), String> {
    match change {
        Change::Propose { plan } => {
            key(&plan.runner)?;
            check(
                [&plan.from, &plan.to, &plan.image, &plan.plan]
                    .into_iter()
                    .all(|s| hex(s, 64)),
                "Give a lowercase SHA-256 digest for each build, the image, and the test plan.",
            )?;
            check(plan.from != plan.to, "Choose two different builds.")
        }
        Change::Authorize { public_key } => check(
            hex(public_key, 64),
            "Give the runner’s Ed25519 public key as 64 lowercase hex digits.",
        ),
        Change::Revoke => Ok(()),
        Change::Receipt { signature, .. } | Change::Claim { signature } => {
            check(
                hex(signature, 128),
                "Give the runner’s signature as 128 lowercase hex digits.",
            )?;
            if let Change::Receipt {
                outcome, clone_id, ..
            } = change
            {
                validate_clone(*outcome, clone_id)?;
            }
            Ok(())
        }
        Change::Inconclusive { reason } => text(reason, 512),
    }
}

pub(super) fn active(record: &Record) -> bool {
    record.upgrade.as_ref().is_some_and(|u| {
        matches!(
            u.phase,
            Phase::Proposed | Phase::Authorized | Phase::Claimed
        )
    })
}

pub(super) fn withdraw(record: &mut Record, now: u64) {
    if let Some(u) = &mut record.upgrade
        && matches!(u.phase, Phase::Proposed | Phase::Authorized)
    {
        u.phase = Phase::Revoked;
        u.changed = now;
    }
}

// A passing build cannot stand in for a new review target. Preserve an
// outstanding job until its outcome is known, even if the author pushed again.
pub(super) fn retarget(record: &mut Record, now: u64) -> Result<(), String> {
    if let Some(u) = &mut record.upgrade {
        check(
            u.phase != Phase::Claimed,
            "Confirm the upgrade before changing the review target.",
        )?;
        if u.phase == Phase::Settled(Outcome::Passed) {
            u.phase = Phase::Revoked;
            u.changed = now;
        }
    }
    withdraw(record, now);
    Ok(())
}

pub(super) fn status(record: &Record, now: u64) -> &'static str {
    let phase = record.upgrade.as_ref().map(|u| u.phase);
    match blocker(record, now) {
        Some((status, _)) => status,
        None if phase == Some(Phase::Settled(Outcome::Passed)) => "Upgrade passed",
        None => "In progress",
    }
}

// [work.request] A job ID also proves authorization if a stored request
// predates the explicit requirement flag.
fn required(u: &Upgrade) -> bool {
    u.required || !u.job.is_empty()
}

pub(super) fn blocker(record: &Record, now: u64) -> Option<(&'static str, &'static str)> {
    let u = record.upgrade.as_ref()?;
    let retry = "Propose a new upgrade or cancel the request from your terminal.";
    Some(match u.phase {
        Phase::Proposed => (
            "Upgrade needs your decision",
            "Review the builds, guest image, runner, and test plan.",
        ),
        Phase::Authorized if now >= u.expires => (
            "Upgrade approval expired",
            "Revoke the expired approval before proposing another run.",
        ),
        Phase::Authorized => (
            "Upgrade awaits the runner",
            "The runner can claim one start before the approval expires.",
        ),
        Phase::Claimed => (
            "Upgrade result unknown",
            "Check the original job on the runner before any retry.",
        ),
        Phase::Revoked if !required(u) => return None,
        Phase::Revoked => ("Upgrade needs a new proposal", retry),
        Phase::Inconclusive => (
            "Upgrade inconclusive",
            "Verify the earlier job before proposing another run.",
        ),
        Phase::Settled(Outcome::NeverStarted) => ("Upgrade never started", retry),
        Phase::Settled(Outcome::Failed) => ("Upgrade failed", retry),
        Phase::Settled(Outcome::Passed) => return None,
    })
}

pub(super) fn apply(
    record: &mut Record,
    actor: Actor<'_>,
    change: &Change,
    now: u64,
    job: &str,
) -> Result<(), String> {
    validate(change)?;
    let person = matches!(actor, Actor::Person);
    if matches!(
        change,
        Change::Authorize { .. } | Change::Revoke | Change::Inconclusive { .. }
    ) {
        check(person, "Only the person can make this upgrade decision.")?;
    }
    if matches!(
        change,
        Change::Propose { .. } | Change::Authorize { .. } | Change::Claim { .. }
    ) {
        check(
            record.hold.is_none(),
            "Resolve the hold before starting an upgrade.",
        )?;
        check(
            record.pending.is_none(),
            "Confirm the outstanding action first.",
        )?;
    }
    if let Change::Propose { plan } = change {
        check(
            !active(record),
            "Finish or withdraw the current upgrade first.",
        )?;
        check(
            record
                .upgrade
                .as_ref()
                .is_none_or(|u| u.phase != Phase::Settled(Outcome::Passed)),
            "This upgrade passed. Start a new request for another test.",
        )?;
        record.upgrade = Some(Box::new(Upgrade {
            plan: plan.clone(),
            owner: record.owner.clone(),
            proposer: actor.name(),
            phase: Phase::Proposed,
            required: record.upgrade.as_deref().is_some_and(required),
            job: String::new(),
            public_key: String::new(),
            expires: 0,
            changed: now,
            clone_id: String::new(),
        }));
        return Ok(());
    }
    let u = record.upgrade.as_mut().ok_or("Propose an upgrade first.")?;
    match change {
        Change::Propose { .. } => unreachable!(),
        Change::Authorize { public_key } => {
            check(
                u.phase == Phase::Proposed && u.owner == record.owner,
                "Review a current upgrade proposal first.",
            )?;
            check(hex(job, 32), "Vapor needs a new upgrade job ID.")?;
            check(
                now >= u.changed && now >= record.updated,
                "Check the system clock before approving the upgrade.",
            )?;
            u.expires = now.checked_add(WINDOW).ok_or("Invalid approval time.")?;
            u.job = job.to_owned();
            u.public_key.clone_from(public_key);
            u.required = true;
            u.phase = Phase::Authorized;
        }
        Change::Revoke => {
            check(
                matches!(u.phase, Phase::Proposed | Phase::Authorized),
                "Only a proposal or unused approval can be revoked.",
            )?;
            u.phase = Phase::Revoked;
        }
        Change::Claim { .. } => {
            check(
                u.phase == Phase::Authorized && u.owner == record.owner,
                "This upgrade has no unused approval.",
            )?;
            check(
                person || u.proposer == actor.name(),
                "Use the session that proposed this upgrade.",
            )?;
            check(
                now >= u.changed && now >= record.updated && now < u.expires,
                "The upgrade is outside its 30-minute start window.",
            )?;
            record.pending = Some((u.job.clone(), format!("Upgrade on {}", u.plan.runner)));
            u.phase = Phase::Claimed;
        }
        Change::Receipt { .. } | Change::Inconclusive { .. } => {
            check(
                u.phase == Phase::Claimed
                    && record.pending.as_ref().is_some_and(|(k, _)| *k == u.job),
                "Check the outstanding job before recording an upgrade result.",
            )?;
            if let Change::Receipt {
                clone_id, outcome, ..
            } = change
            {
                u.clone_id.clone_from(clone_id);
                u.phase = Phase::Settled(*outcome);
            } else {
                u.phase = Phase::Inconclusive;
            }
            record.pending = None;
        }
    }
    u.changed = now;
    Ok(())
}
