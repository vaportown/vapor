// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Rules common to a request in a session and one in a mission.
//! The caller establishes identity and checks external facts at commit.

mod upgrade;

pub use crate::contracts::statement;
pub use upgrade::validate_clone;

use crate::{forge::parse_change_request_url, landing::valid_sha, secrets::redact_secrets};
use vapor_proto::{
    field::{valid_id, valid_topic},
    valid_display_text,
    verification::Requirement,
    work::{Card, Dependency, Edit, Goal, Record, Review, Subject, Target},
};

/// The person's authority never follows from a string supplied with an edit.
#[derive(Clone, Copy)]
pub enum Actor<'a> {
    Person,
    Session(&'a str),
}

impl Actor<'_> {
    pub fn name(self) -> String {
        match self {
            Self::Person => "person".into(),
            Self::Session(id) => format!("session/{id}"),
        }
    }
}

fn check(value: bool, message: &str) -> Result<(), String> {
    if value { Ok(()) } else { Err(message.into()) }
}

fn text(value: &str, max: usize) -> Result<(), String> {
    check(
        valid_display_text(value, max) && value.trim() == value,
        &format!("Use one line of up to {max} bytes without outer spaces."),
    )?;
    check(
        redact_secrets(value) == value,
        "Leave private values out of shared records.",
    )
}

/// Session keys can look like private values. The daemon matches IDs to
/// registered tasks and missions before recording them. Keep the text
/// filter for fields that accept user or agent prose.
pub fn subject_id(id: &str) -> Result<(), String> {
    check(
        valid_display_text(id, 256) && !id.starts_with('-') && !id.chars().any(char::is_whitespace),
        "Give a session or mission ID.",
    )
}

pub fn lookup(value: &str) -> Result<(), String> {
    if valid_sha(value) {
        Ok(())
    } else if value.starts_with("https://") {
        change_url(value)
    } else {
        key(value)
    }
}

fn change_url(url: &str) -> Result<(), String> {
    text(url, 1024)?;
    check(
        parse_change_request_url(url, None).is_ok_and(|p| p.url == url),
        "Use the exact HTTPS URL of the watched pull request.",
    )
}

fn key(value: &str) -> Result<(), String> {
    check(
        valid_topic(value),
        "Use a short lowercase key like timeout-fix.",
    )?;
    text(value, 80)
}

pub fn start(key_name: &str, title: &str, next: &str) -> Result<(), String> {
    key(key_name)?;
    text(title, 160)?;
    text(next, 512)
}

pub fn validate(edit: &Edit) -> Result<(), String> {
    match edit {
        Edit::Upgrade { change } => upgrade::validate(change),
        Edit::Progress { next } => text(next, 512),
        Edit::Wait { reason, next } => {
            text(reason, 512)?;
            text(next, 512)
        }
        Edit::Target {
            head,
            reviewer,
            url,
        } => {
            subject_id(reviewer)?;
            check(valid_sha(head), "Use a full lowercase commit ID.")?;
            if let Some(url) = url {
                change_url(url)?;
            }
            Ok(())
        }
        Edit::Review { head, finding, .. } => {
            check(valid_sha(head), "Use a full lowercase commit ID.")?;
            text(finding, 1024)
        }
        Edit::Rely { topic, number } => {
            key(topic)?;
            check(valid_id(*number), "Give the current Field decision number.")
        }
        Edit::Require { checks } if !checks.is_empty() => {
            vapor_proto::missions::check_ids(checks).map_err(String::from)
        }
        Edit::Hold { reason } => text(reason, 512),
        Edit::Transfer { to } => subject_id(to.id()),
        Edit::Pending { key: name, effect } => {
            key(name)?;
            text(effect, 512)
        }
        Edit::Resolve { key: name, receipt } => {
            key(name)?;
            text(receipt, 1024)
        }
        Edit::Finish { result } => text(result, 1024),
        Edit::Require { .. } | Edit::Release | Edit::Cancel => Ok(()),
    }
}

/// Local conditions first. The store checks decisions, landing state, and
/// pinned replays in the transaction that writes the result.
pub fn blockers(record: &Record) -> Vec<String> {
    blockers_at(record, record.updated)
}

pub fn blockers_at(record: &Record, now: u64) -> Vec<String> {
    let mut reasons = Vec::new();
    if !record.open() {
        return reasons;
    }
    if let Some((key, effect)) = &record.pending
        && !upgrade::active(record)
    {
        reasons.push(format!("Confirm {key} before repeating it · {effect}"));
    }
    if let Some(why) = &record.hold {
        reasons.push(format!("On hold · {why}"));
    }
    if let Some((status, _)) = upgrade::blocker(record, now) {
        if record.pending.is_some() && upgrade::active(record) {
            reasons.insert(0, status.into());
        } else {
            reasons.push(status.into());
        }
    }
    if let Some(target) = &record.target {
        match &target.review {
            Some(r) if !r.pass => reasons.push(format!("Changes requested · {}", r.finding)),
            None => reasons.push(format!(
                "Waiting for {} to review {:.12}",
                target.reviewer, target.head
            )),
            _ => {}
        }
    }
    match (&record.until, &record.target) {
        (Some(_), None) => reasons.push("Assign a commit for independent review.".into()),
        (Some(Goal::Checks | Goal::Merged), Some(target)) if target.url.is_none() => {
            reasons.push("Attach the tracked pull request for this commit.".into())
        }
        _ => {}
    }
    if let Some(reason) = &record.wait {
        reasons.push(format!("Waiting · {reason}"));
    }
    reasons
}

pub fn card(record: &Record, reasons: &[String]) -> Card {
    card_at(record, reasons, record.updated)
}

pub fn card_at(record: &Record, reasons: &[String], now: u64) -> Card {
    let mut status = if record.cancelled {
        "Cancelled".into()
    } else if let Some(result) = &record.result {
        format!("Result · {result}")
    } else {
        reasons
            .first()
            .cloned()
            .unwrap_or_else(|| upgrade::status(record, now).into())
    };
    if record.open()
        && let Some(goal) = &record.until
    {
        status.push_str(" · Goal · ");
        status.push_str(goal.label());
    }
    Card {
        id: record.id,
        owner: record.owner.clone(),
        title: record.title.clone(),
        status,
        next: if !record.open() {
            String::new()
        } else if record.pending.is_some() && !upgrade::active(record) {
            "Look for a receipt before retrying.".into()
        } else if record.pending.is_none() && record.hold.is_some() && record.wait.is_none() {
            "Check the hold before continuing.".into()
        } else if let Some((_, next)) = upgrade::blocker(record, now) {
            next.into()
        } else {
            record.next.clone()
        },
    }
}

/// Called after validation and owner authorization. A reviewer may only
/// write a verdict. The person's controls survive worker and owner changes.
pub fn update(
    record: &mut Record,
    actor: Actor<'_>,
    edit: &Edit,
    pins: &[Requirement],
) -> Result<(), String> {
    check(
        !matches!(edit, Edit::Upgrade { .. }),
        "Use the upgrade request with the current time.",
    )?;
    let now = record.updated;
    update_at(record, actor, edit, pins, now, "")
}

/// [work.request] The caller verifies runner signatures and supplies a fresh
/// job ID when the person authorizes a proposal. The store checks the mission
/// and display in the write transaction.
pub fn update_at(
    record: &mut Record,
    actor: Actor<'_>,
    edit: &Edit,
    pins: &[Requirement],
    now: u64,
    job: &str,
) -> Result<(), String> {
    check(record.open(), "This request has ended.")?;
    let person = matches!(actor, Actor::Person);
    if matches!(
        edit,
        Edit::Hold { .. } | Edit::Release | Edit::Transfer { .. } | Edit::Require { .. }
    ) {
        check(person, "Only the person can change this control.")?;
    }
    match edit {
        Edit::Upgrade { change } => return upgrade::apply(record, actor, change, now, job),
        Edit::Progress { next } => {
            record.next.clone_from(next);
            record.wait = None;
        }
        Edit::Wait { reason, next } => {
            record.wait = Some(reason.clone());
            record.next.clone_from(next);
        }
        Edit::Target {
            head,
            reviewer,
            url,
        } => {
            check(
                !matches!(actor, Actor::Session(id) if id == reviewer)
                    && record.owner != Subject::Session(reviewer.clone()),
                "Choose another session to review this commit.",
            )?;
            check(
                !matches!(record.until, Some(Goal::Checks | Goal::Merged)) || url.is_some(),
                "Give the URL of the tracked pull request for this request.",
            )?;
            if let Some(old) = &record.target {
                check(
                    person || old.reviewer == *reviewer && old.url == *url,
                    "Only the person can replace the reviewer or change the watched URL.",
                )?;
                check(
                    old.head != *head || old.reviewer != *reviewer || old.url != *url,
                    "This review is already assigned.",
                )?;
            }
            // A handoff or a new reviewer doesn't change who proposed the commit.
            let author = match &record.target {
                Some(t) if t.head == *head => t.author.clone(),
                _ => actor.name(),
            };
            check(
                author != Actor::Session(reviewer).name(),
                "The author cannot review the same commit.",
            )?;
            upgrade::retarget(record, now)?;
            record.target = Some(Target {
                head: head.clone(),
                reviewer: reviewer.clone(),
                author,
                url: url.clone(),
                review: None,
            });
        }
        Edit::Review {
            head,
            pass,
            finding,
        } => {
            let target = record
                .target
                .as_mut()
                .ok_or("Assign a commit for review first.")?;
            check(
                matches!(actor, Actor::Session(id) if id == target.reviewer)
                    && target.author != actor.name()
                    && record.owner != Subject::Session(target.reviewer.clone()),
                "Only the assigned independent session can review this commit.",
            )?;
            check(
                *head == target.head,
                "The commit changed. Review the new commit.",
            )?;
            target.review = Some(Review {
                pass: *pass,
                finding: finding.clone(),
            });
        }
        Edit::Rely { topic, number } => {
            if let Some(dep) = record.dependencies.iter_mut().find(|d| d.topic == *topic) {
                dep.number = *number;
            } else {
                check(
                    record.dependencies.len() < 16,
                    "A request can cite up to 16 decisions.",
                )?;
                record.dependencies.push(Dependency {
                    topic: topic.clone(),
                    number: *number,
                });
            }
        }
        Edit::Require { checks } => {
            check(
                checks.iter().eq(pins.iter().map(|p| &p.id)),
                "Pin each requested project check.",
            )?;
            record.checks = pins.to_vec();
        }
        Edit::Hold { reason } => {
            upgrade::withdraw(record, now);
            record.hold = Some(reason.clone());
        }
        Edit::Release => {
            check(record.hold.is_some(), "This request has no hold.")?;
            record.hold = None;
        }
        Edit::Transfer { to } => {
            check(record.owner != *to, "This owner already has the request.")?;
            check(
                record
                    .target
                    .as_ref()
                    .is_none_or(|t| *to != Subject::Session(t.reviewer.clone())),
                "The reviewer cannot take over this request.",
            )?;
            upgrade::withdraw(record, now);
            record.owner.clone_from(to);
        }
        Edit::Pending { key, effect } => {
            check(
                !upgrade::active(record),
                "Finish or withdraw the upgrade first.",
            )?;
            check(
                record.hold.is_none(),
                "Resolve the hold before starting an outside action.",
            )?;
            check(
                record.pending.is_none(),
                "Confirm the outstanding action first.",
            )?;
            record.pending = Some((key.clone(), effect.clone()));
        }
        Edit::Resolve { key, .. } => {
            check(
                !upgrade::active(record),
                "Use the runner’s signed result for this upgrade.",
            )?;
            check(
                record.pending.as_ref().is_some_and(|(k, _)| k == key),
                "Use the key of the outstanding action.",
            )?;
            record.pending = None;
        }
        Edit::Finish { result } => {
            if let Some(reason) = blockers_at(record, now).into_iter().next() {
                return Err(reason);
            }
            record.result = Some(result.clone());
        }
        Edit::Cancel => {
            check(
                !upgrade::active(record),
                "Finish or withdraw the upgrade first.",
            )?;
            check(
                record.pending.is_none(),
                "Confirm the outstanding action before cancelling.",
            )?;
            check(
                person
                    || (record.upgrade.is_none()
                        && record.until.is_none()
                        && record.hold.is_none()
                        && record.checks.is_empty()
                        && record.target.is_none()
                        && record.dependencies.is_empty()),
                "Only the person can cancel a request with conditions.",
            )?;
            record.cancelled = true;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
