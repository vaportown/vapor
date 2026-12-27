// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Print the exact runner statement separately from human-readable work details.

use super::USAGE;
use std::io::Write;
use vapor_core::work;
use vapor_os::time::rfc3339;
use vapor_proto::work::{Outcome, Report, Upgrade, UpgradeEdit, UpgradePhase, UpgradePlan};

fn outcome(value: &str) -> Result<Outcome, String> {
    match value {
        "passed" => Ok(Outcome::Passed),
        "failed" => Ok(Outcome::Failed),
        "never_started" => Ok(Outcome::NeverStarted),
        _ => Err("Choose passed, failed, or never_started.".into()),
    }
}

pub(super) fn edit(verb: &str, args: &[&str]) -> Result<UpgradeEdit, String> {
    Ok(match (verb, args) {
        ("upgrade", [runner, from, to, image, plan]) => UpgradeEdit::Propose {
            plan: UpgradePlan {
                runner: runner.to_string(),
                from: from.to_string(),
                to: to.to_string(),
                image: image.to_string(),
                plan: plan.to_string(),
            },
        },
        ("authorize", [public_key]) => UpgradeEdit::Authorize {
            public_key: public_key.to_string(),
        },
        ("revoke", []) => UpgradeEdit::Revoke,
        ("claim", [signature]) => UpgradeEdit::Claim {
            signature: signature.to_string(),
        },
        ("receipt", [result, clone_id, signature]) => UpgradeEdit::Receipt {
            outcome: outcome(result)?,
            clone_id: clone_id.to_string(),
            signature: signature.to_string(),
        },
        ("inconclusive", [reason]) => UpgradeEdit::Inconclusive {
            reason: reason.to_string(),
        },
        _ => return Err(USAGE.into()),
    })
}

pub(super) fn statement(args: &[&str]) -> Result<Option<(Outcome, String)>, String> {
    match args {
        ["claim"] => Ok(None),
        ["receipt", result, clone_id] => {
            let outcome = outcome(result)?;
            work::validate_clone(outcome, clone_id)?;
            Ok(Some((outcome, clone_id.to_string())))
        }
        _ => Err(USAGE.into()),
    }
}

pub(super) fn write_statement(
    out: &mut dyn Write,
    id: u64,
    reports: &[Report],
    result: Option<&(Outcome, String)>,
) -> Result<(), String> {
    let [report] = reports else {
        return Err("Choose one upgrade request.".into());
    };
    if report.record.id != id {
        return Err("The request changed. Read it again.".into());
    }
    let bytes = work::statement(
        &report.record,
        result.map(|(outcome, clone_id)| (*outcome, clone_id.as_str())),
    )?;
    // No labels, JSON wrapper, or trailing newline may alter the bytes the runner signs.
    out.write_all(&bytes)
        .and_then(|()| out.flush())
        .map_err(|_| "Vapor could not write the statement. Discard any partial output.".into())
}

pub(super) fn details(grant: &Upgrade, project: &str, line: &mut dyn FnMut(String)) {
    let phase = match grant.phase {
        UpgradePhase::Proposed => "Proposed",
        UpgradePhase::Authorized => "One claim before the deadline",
        UpgradePhase::Claimed => "Claimed, outcome unknown",
        UpgradePhase::Revoked => "Revoked",
        UpgradePhase::Settled(Outcome::Passed) => "Runner reported a pass",
        UpgradePhase::Settled(Outcome::Failed) => "Runner reported a failure",
        UpgradePhase::Settled(Outcome::NeverStarted) => "Runner confirmed no start",
        UpgradePhase::Inconclusive => "Inconclusive",
    };
    line(format!("  Upgrade  {phase}  {}", rfc3339(grant.changed)));
    if !project.is_empty() {
        line(format!("  Project SHA-256  {project}"));
    }
    line(format!(
        "  Proposed by  {}  for {}",
        grant.proposer,
        grant.owner.key()
    ));
    line(format!("  Runner  {}", grant.plan.runner));
    line(format!("  From SHA-256  {}", grant.plan.from));
    line(format!("  To SHA-256  {}", grant.plan.to));
    line(format!("  Image SHA-256  {}", grant.plan.image));
    line(format!("  Plan SHA-256  {}", grant.plan.plan));
    if !grant.job.is_empty() {
        line(format!("  Job  {}", grant.job));
        line(format!("  Ed25519 public key  {}", grant.public_key));
        line(format!("  Claim before  {}", rfc3339(grant.expires)));
    }
    if !grant.clone_id.is_empty() {
        line(format!("  Clone  {}", grant.clone_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::{Action, Edit, Output, Plan, Subject, parse, render, snapshot};
    use proptest::prelude::*;
    use serde_json::json;

    fn command(words: &[&str]) -> Result<Plan, String> {
        parse(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    // [work.request] Every edit uses the revision the caller reviewed.
    #[test]
    fn upgrade_arguments_select_one_operation_without_executable_text() {
        let from = "a".repeat(64);
        let to = "b".repeat(64);
        let image = "c".repeat(64);
        let plan = "d".repeat(64);
        let public = "f".repeat(64);
        let signature = "e".repeat(128);
        for (words, expected) in [
            (
                vec!["upgrade", "test-mac", &from, &to, &image, &plan],
                json!({"propose":{"plan":{"runner":"test-mac","from":from,"to":to,"image":image,"plan":plan}}}),
            ),
            (
                vec!["authorize", &public],
                json!({"authorize":{"public_key":public}}),
            ),
            (vec!["revoke"], json!("revoke")),
            (
                vec!["claim", &signature],
                json!({"claim":{"signature":signature}}),
            ),
            (
                vec!["receipt", "passed", "clone-2", &signature],
                json!({"receipt":{"outcome":"passed","clone_id":"clone-2","signature":signature}}),
            ),
            (
                vec!["inconclusive", "Missing report"],
                json!({"inconclusive":{"reason":"Missing report"}}),
            ),
        ] {
            let mut args = vec![words[0], "8", "3", "--json"];
            args.extend_from_slice(&words[1..]);
            let Plan::Send {
                request,
                output: Output::Json,
            } = command(&args).unwrap()
            else {
                panic!()
            };
            let Action::Change {
                id: 8,
                revision: 3,
                edit: Edit::Upgrade { change },
            } = request.action
            else {
                panic!()
            };
            assert_eq!(json!(change), expected);
        }
    }

    #[test]
    fn statements_request_only_the_current_record() {
        for (args, result) in [
            (vec!["claim"], None),
            (
                vec!["receipt", "failed", "vm-1"],
                Some((Outcome::Failed, "vm-1".into())),
            ),
            (
                vec!["receipt", "never_started", "none"],
                Some((Outcome::NeverStarted, "none".into())),
            ),
        ] {
            let mut words = vec!["statement", "8", "--mission", "release"];
            words.extend(args);
            let Plan::Send { request, output } = command(&words).unwrap() else {
                panic!()
            };
            assert_eq!(
                request.action,
                Action::Show {
                    id: 8,
                    before: None
                }
            );
            assert_eq!(request.owner, Some(Subject::Mission("release".into())));
            assert_eq!(output, Output::Statement(result));
        }
    }

    fn report() -> Report {
        serde_json::from_value(json!({
            "record":{"id":8,"key":"upgrade","revision":3,"created":10,"updated":12,
            "origin":{"session":"requester"},"owner":{"session":"requester"},"project":"5".repeat(64),
            "title":"Test upgrade","next":"Check result","dependencies":[],"checks":[],"cancelled":false,
            "upgrade":{"plan":{"runner":"private-runner","from":"a".repeat(64),"to":"b".repeat(64),
                "image":"c".repeat(64),"plan":"d".repeat(64)},
                "proposer":"session/requester","owner":{"session":"requester"},"phase":"authorized",
                "job":"1".repeat(32),"public_key":"f".repeat(64),"expires":1812,"changed":12,"clone_id":""}},
            "card":{"id":8,"owner":{"session":"requester"},"title":"Test upgrade","status":"Waiting","next":"Check result"},
            "blockers":[],"history":[],"delivery":[]
        })).unwrap()
    }

    // [work.request] A signing tool must receive exactly one statement for its chosen job.
    #[test]
    fn statements_keep_the_signed_bytes_and_refuse_a_mismatched_reply() {
        let mut r = report();
        let mut bytes = Vec::new();
        let result = (Outcome::Passed, "vm-1".to_owned());
        for (id, reports, receipt) in [
            (8, &[][..], None),
            (9, std::slice::from_ref(&r), None),
            (8, std::slice::from_ref(&r), Some(&result)),
        ] {
            assert!(write_statement(&mut bytes, id, reports, receipt).is_err());
            assert!(bytes.is_empty());
        }
        write_statement(&mut bytes, 8, std::slice::from_ref(&r), None).unwrap();
        assert_eq!(bytes, work::statement(&r.record, None).unwrap());
        assert!(!bytes.ends_with(b"\n"));
        bytes.clear();
        r.record.upgrade.as_mut().unwrap().phase = UpgradePhase::Claimed;
        write_statement(&mut bytes, 8, std::slice::from_ref(&r), Some(&result)).unwrap();
        assert_eq!(
            bytes,
            work::statement(&r.record, Some((Outcome::Passed, "vm-1"))).unwrap()
        );
        assert!(!bytes.ends_with(b"\n"));
        let mut short = [0u8; 4];
        assert!(write_statement(&mut &mut short[..], 8, &[r], Some(&result)).is_err());
    }

    #[test]
    fn show_includes_the_approved_inputs_but_the_field_snapshot_omits_them() {
        let r = report();
        let grant = r.record.upgrade.as_ref().unwrap();
        let full = render(&r, true);
        let share = snapshot(&r).unwrap();
        for field in [
            &grant.plan.runner,
            &grant.plan.from,
            &grant.plan.to,
            &grant.plan.image,
            &grant.plan.plan,
            &grant.job,
            &grant.public_key,
            &grant.proposer,
            &r.record.project,
            &rfc3339(grant.expires),
        ] {
            assert!(full.contains(field));
            assert!(!share.contains(field));
        }
    }

    #[test]
    fn malformed_operations_stop_before_sending_a_request() {
        let digest = "a".repeat(64);
        let signature = "f".repeat(128);
        for words in [
            vec![
                "upgrade", "8", "1", "runner", &digest, &digest, &digest, &digest,
            ],
            vec![
                "upgrade",
                "8",
                "1",
                "path/runner",
                &digest,
                &"b".repeat(64),
                &digest,
                &digest,
            ],
            vec![
                "upgrade", "8", "1", "runner", &digest, "old", &digest, &digest,
            ],
            vec!["authorize", "8", "1", &signature],
            vec!["claim", "8", "1", &digest],
            vec!["revoke", "8", "1", "again"],
            vec!["inconclusive", "8", "1", "secret\nvalue"],
            vec!["statement", "8", "claim", "--json"],
            vec!["statement", "8", "1", "claim"],
            vec!["statement", "8", "receipt", "failed", "none"],
            vec!["statement", "8", "receipt", "passed", "../clone"],
            vec!["statement", "8", "receipt", "never_started", "vm"],
            vec!["statement", "8", "receipt", "pass", "vm"],
            vec!["receipt", "8", "1", "pass", "vm", &signature],
            vec!["receipt", "8", "1", "passed", "none", &signature],
        ] {
            assert!(command(&words).is_err());
        }
    }

    proptest! {
        #[test]
        fn a_signature_accepts_only_exact_lowercase_hex(s in "[0-9a-fA-F]{126,130}|[0-9a-f]{128}") {
            let valid = s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
            prop_assert_eq!(command(&["claim","1","2",&s]).is_ok(),valid);
        }
    }
}
