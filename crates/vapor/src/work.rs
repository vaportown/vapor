// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Work that a session or mission may need to pick up again.

use crate::{VaporClient, client, shared};
use std::time::Duration;
use vapor_core::work;
use vapor_os::time::rfc3339;
use vapor_proto::work::{Action, Edit, ROUTE, Reply, Report, Request, Subject};

const HELP: &str = r#"Follow a request in a session or mission.

  vapor work [list]                       See the first blocker and next step
  vapor work show ID [BEFORE_REV]         Read current details and 32 earlier edits
  vapor work start KEY "TITLE" "NEXT"     Reuse the same key for a retry

Use the ID and revision (REV) you read. Quote each value that contains spaces.
  vapor work progress ID REV NEXT
  vapor work wait ID REV REASON NEXT
  vapor work target ID REV HEAD REVIEWER [URL]
  vapor work review ID REV HEAD pass|changes FINDING
  vapor work rely ID REV TOPIC NUMBER
  vapor work pending ID REV KEY EFFECT
  vapor work resolve ID REV KEY RECEIPT
  vapor work finish ID REV RESULT
  vapor work cancel ID REV

From your own terminal, add --session ID or --mission ID to start a request
or narrow the list. Only you can change these controls.
  vapor work hold ID REV REASON
  vapor work release ID REV
  vapor work require ID REV CHECK[,CHECK]  (or --none to remove them)
  vapor work transfer ID REV session|mission DESTINATION_ID

Use lowercase keys, a full commit ID for HEAD, and a task ID for REVIEWER.
Only you can cancel work with a hold, review, or Field requirement.
Add --json for the full reply. Keep secrets out. See vapor guide for examples."#;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Help,
    Send { request: Request, json: bool },
}

const USAGE: &str = "Check the arguments and quote each text value. See vapor work --help.";

fn number(word: &str) -> Result<u64, String> {
    word.parse::<u64>()
        .ok()
        .filter(|n| vapor_proto::field::valid_id(*n) && word.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            "Use positive numbers for the request ID, revision, and Field decision.".into()
        })
}

fn edit(verb: &str, values: &[&str]) -> Result<Edit, String> {
    let edit = match (verb, values) {
        ("progress", [next]) => Edit::Progress {
            next: next.to_string(),
        },
        ("wait", [reason, next]) => Edit::Wait {
            reason: reason.to_string(),
            next: next.to_string(),
        },
        ("target", [head, reviewer, tail @ ..]) if tail.len() <= 1 => Edit::Target {
            head: head.to_string(),
            reviewer: reviewer.to_string(),
            url: tail.first().map(|s| s.to_string()),
        },
        ("review", [head, verdict, finding]) => Edit::Review {
            head: head.to_string(),
            pass: match *verdict {
                "pass" => true,
                "changes" => false,
                _ => {
                    return Err(
                        "Give the review as pass or changes, followed by the finding.".into(),
                    );
                }
            },
            finding: finding.to_string(),
        },
        ("rely", [topic, n]) => Edit::Rely {
            topic: topic.to_string(),
            number: number(n)?,
        },
        ("require", ["--none"]) => Edit::Require { checks: Vec::new() },
        ("require", [ids]) => Edit::Require {
            checks: ids.split(',').map(String::from).collect(),
        },
        ("hold", [reason]) => Edit::Hold {
            reason: reason.to_string(),
        },
        ("release", []) => Edit::Release,
        ("transfer", [kind, id]) => Edit::Transfer {
            to: match *kind {
                "session" => Subject::Session(id.to_string()),
                "mission" => Subject::Mission(id.to_string()),
                _ => return Err("Name the destination as session ID or mission ID.".into()),
            },
        },
        ("pending", [key, effect]) => Edit::Pending {
            key: key.to_string(),
            effect: effect.to_string(),
        },
        ("resolve", [key, receipt]) => Edit::Resolve {
            key: key.to_string(),
            receipt: receipt.to_string(),
        },
        ("finish", [result]) => Edit::Finish {
            result: result.to_string(),
        },
        ("cancel", []) => Edit::Cancel,
        _ => return Err(USAGE.into()),
    };
    work::validate(&edit)?;
    Ok(edit)
}

pub(crate) fn parse(args: &[String]) -> Result<Plan, String> {
    if args == ["--help"] {
        return Ok(Plan::Help);
    }
    let mut words = Vec::new();
    let mut json = false;
    let mut owner = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" if !json => json = true,
            "--session" | "--mission" if owner.is_none() => {
                let id = args.next().ok_or("Give a session or mission ID.")?;
                work::subject_id(id)?;
                owner = Some(if arg == "--session" {
                    Subject::Session(id.into())
                } else {
                    Subject::Mission(id.into())
                });
            }
            "--none" if matches!(words.as_slice(), ["require", _, _]) => words.push(arg),
            _ if arg.starts_with('-') => return Err(USAGE.into()),
            _ => words.push(arg),
        }
    }
    let action = match words.as_slice() {
        [] | ["list"] => Action::List,
        ["show", id, rest @ ..] if rest.len() <= 1 => Action::Show {
            id: number(id)?,
            before: rest.first().map(|v| number(v)).transpose()?,
        },
        ["start", key, title, next] => {
            work::start(key, title, next)?;
            Action::Start {
                key: key.to_string(),
                title: title.to_string(),
                next: next.to_string(),
            }
        }
        [verb, id, revision, tail @ ..] => Action::Change {
            id: number(id)?,
            revision: number(revision)?,
            edit: edit(verb, tail)?,
        },
        _ => return Err(USAGE.into()),
    };
    Ok(Plan::Send {
        request: Request { owner, action },
        json,
    })
}

pub(crate) async fn run(plan: Plan) -> Result<i32, String> {
    let Plan::Send { request, json } = plan else {
        println!("{HELP}");
        return Ok(0);
    };
    // A wrapper without its session credential cannot fall back to the person's token.
    if !client::has_session_credential_env() {
        client::require_person_context("Work outside a session")?;
    }
    let client = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&request).map_err(|_| "Vapor could not encode the request.")?;
    let (status, bytes) =
        shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
    if status == 404 {
        return Err("The running daemon does not support vapor work.".into());
    }
    let text = shared::answer(status, &bytes)?;
    let reply: Reply =
        serde_json::from_str(&text).map_err(|_| "Vapor could not read the work reply.")?;
    if json {
        println!("{text}");
    } else if reply.items.is_empty() {
        println!("No requests to show.");
    } else {
        if matches!(request.action, Action::List) && reply.items.len() > 1 {
            let reviews = reply
                .items
                .iter()
                .filter(|r| r.record.target.as_ref().is_some_and(|t| t.review.is_none()))
                .count();
            println!(
                "{} open · {} awaiting review · oldest first",
                reply.items.len(),
                reviews
            );
        }
        for item in &reply.items {
            println!(
                "{}",
                render(item, matches!(request.action, Action::Show { .. }))
            );
        }
    }
    Ok(0)
}

fn render(report: &Report, details: bool) -> String {
    let card = &report.card;
    let record = &report.record;
    let mut lines = Vec::new();
    let mut line = |s: String| lines.push(shared::label(&s));
    line(format!(
        "{}  rev {}  {}  ({})",
        card.id,
        record.revision,
        card.title,
        card.owner.key()
    ));
    line(format!("  {}", card.status));
    if !card.next.is_empty() {
        line(format!("  Next  {}", card.next));
    }
    if details {
        for reason in &report.blockers {
            if reason != &card.status {
                line(format!("  Blocked  {reason}"));
            }
        }
        if !record.key.is_empty() {
            line(format!(
                "  Started  {}  {}  key {}",
                rfc3339(record.created),
                record.origin.key(),
                record.key
            ));
        }
        line(format!("  Updated  {}", rfc3339(record.updated)));
        if record.next != card.next {
            line(format!("  Planned  {}", record.next));
        }
        if let Some(wait) = &record.wait {
            line(format!("  Waiting  {wait}"));
        }
        if let Some(reason) = &record.hold {
            line(format!("  Hold  {reason}"));
        }
        if let Some((key, effect)) = &record.pending {
            line(format!("  Unconfirmed  {key}  {effect}"));
        }
        if let Some(target) = &record.target {
            line(format!("  Commit  {}  by {}", target.head, target.author));
            if let Some(url) = &target.url {
                line(format!("  Pull request  {url}"));
                line("  Landing uses the last local observation. Verify the current head before acting.".into());
            }
            line(format!("  Reviewer  {}", target.reviewer));
            if let Some(review) = &target.review {
                let verdict = if review.pass {
                    "Passed"
                } else {
                    "Changes requested"
                };
                line(format!("  {verdict}  {}", review.finding));
            } else if record.open() && vapor_core::landing::valid_sha(&target.head) {
                line(format!(
                    "  After review, run vapor work review {} {} {} VERDICT FINDING",
                    record.id, record.revision, target.head
                ));
                line("  Only the assigned reviewer can report pass or changes.".into());
            }
        }
        for dep in &record.dependencies {
            line(format!("  Decision  {}  {}", dep.topic, dep.number));
        }
        for check in &record.checks {
            line(format!("  Required check  {}  {}", check.id, check.digest));
        }
        if let Some(result) = &record.result {
            line(format!("  Result  {result}"));
        }
        if record.cancelled {
            line("  Cancelled".into());
        }
        if !report.history.is_empty() {
            line("  History".into());
            for event in &report.history {
                let edit = serde_json::json!(&event.edit);
                line(format!(
                    "    rev {}  {}  {}  {edit}",
                    event.revision,
                    rfc3339(event.at),
                    event.actor
                ));
            }
            if let Some(last) = report.history.last()
                && last.revision > 2
            {
                line(format!(
                    "  Earlier edits  vapor work show {} {}",
                    record.id, last.revision
                ));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    fn request(words: &[&str]) -> Request {
        let Plan::Send { request, json } = parse(&args(words)).unwrap() else {
            panic!("Expected a request");
        };
        assert_eq!(json, words.contains(&"--json"));
        request
    }

    // [work.request]
    #[test]
    fn the_daemon_identifies_the_caller_and_the_flags_only_select_work() {
        assert_eq!(
            request(&[]),
            Request {
                owner: None,
                action: Action::List
            }
        );
        assert_eq!(
            request(&["list", "--session", "task-1", "--json"]),
            Request {
                owner: Some(Subject::Session("task-1".into())),
                action: Action::List
            }
        );
        let start = ["start", "retry", "Retry once", "Test a lost reply"];
        let automatic = request(&start);
        assert_eq!(automatic.owner, None);
        assert_eq!(
            automatic.action,
            Action::Start {
                key: "retry".into(),
                title: "Retry once".into(),
                next: "Test a lost reply".into(),
            }
        );
        let scoped = request(&[&start[..], &["--json", "--mission", "loop"]].concat());
        assert_eq!(scoped.action, automatic.action);
        assert_eq!(scoped.owner, Some(Subject::Mission("loop".into())));
        assert_eq!(
            request(&["show", "8"]).action,
            Action::Show {
                id: 8,
                before: None
            }
        );
        assert_eq!(
            request(&["show", "8", "6"]).action,
            Action::Show {
                id: 8,
                before: Some(6)
            }
        );
    }

    // [work.request]
    #[test]
    fn edits_name_the_revision_read_and_keep_the_review_and_effect_inputs() {
        let head = "a".repeat(40);
        let url = "https://github.com/example/demo/pull/8";
        for (words, expected) in [
            (
                vec!["progress", "Run tests"],
                json!({"progress":{"next":"Run tests"}}),
            ),
            (
                vec!["wait", "CI", "Read code"],
                json!({"wait":{"reason":"CI","next":"Read code"}}),
            ),
            (
                vec!["target", &head, "task-2", url],
                json!({"target":{"head":head,"reviewer":"task-2","url":url}}),
            ),
            (
                vec!["target", &head, "task-2"],
                json!({"target":{"head":head,"reviewer":"task-2","url":null}}),
            ),
            (
                vec!["review", &head, "changes", "Duplicate"],
                json!({"review":{"head":head,"pass":false,"finding":"Duplicate"}}),
            ),
            (
                vec!["review", &head, "pass", "One send"],
                json!({"review":{"head":head,"pass":true,"finding":"One send"}}),
            ),
            (
                vec!["rely", "upload.retry", "15"],
                json!({"rely":{"topic":"upload.retry","number":15}}),
            ),
            (
                vec!["require", "dns,build"],
                json!({"require":{"checks":["dns","build"]}}),
            ),
            (vec!["require", "--none"], json!({"require":{"checks":[]}})),
            (vec!["hold", "Freeze"], json!({"hold":{"reason":"Freeze"}})),
            (vec!["release"], json!("release")),
            (
                vec!["transfer", "mission", "m"],
                json!({"transfer":{"to":{"mission":"m"}}}),
            ),
            (
                vec!["transfer", "session", "s"],
                json!({"transfer":{"to":{"session":"s"}}}),
            ),
            (
                vec!["pending", "a", "Pushed"],
                json!({"pending":{"key":"a","effect":"Pushed"}}),
            ),
            (
                vec!["resolve", "a", "Matched"],
                json!({"resolve":{"key":"a","receipt":"Matched"}}),
            ),
            (
                vec!["finish", "Tested"],
                json!({"finish":{"result":"Tested"}}),
            ),
            (vec!["cancel"], json!("cancel")),
        ] {
            let mut all = vec![words[0], "8", "4"];
            all.extend_from_slice(&words[1..]);
            let action = request(&all).action;
            assert_eq!(
                json!(action),
                json!({"change":{"id":8,"revision":4,"edit":expected}})
            );
        }
    }

    // [work.request] Home uses 32 hex digits as an idempotent start key.
    #[test]
    fn generated_ids_are_accepted_only_as_identifiers() {
        let id = "71a8bcd03e944b7d98f3ada7d92f1207";
        assert!(parse(&args(&["list", "--session", id])).is_ok());
        assert!(parse(&args(&["target", "1", "2", &"a".repeat(40), id])).is_ok());
        assert!(parse(&args(&["transfer", "1", "2", "session", id])).is_ok());
        assert!(parse(&args(&["progress", "1", "2", id])).is_err());
    }

    #[test]
    fn incomplete_or_ambiguous_arguments_do_not_send_an_edit_or_echo_input() {
        let head = "b".repeat(40);
        for words in [
            vec!["--mission", "--json"],
            vec!["list", "--session", "a", "--mission", "b"],
            vec!["list", "--json", "--json"],
            vec!["show", "0"],
            vec!["show", "9223372036854775808"],
            vec!["start", "", "title", "next"],
            vec!["start", "MixedCase", "title", "next"],
            vec!["release", "2"],
            vec!["cancel", "2", "+1"],
            vec!["finish", "2", "1", "--none"],
            vec!["progress", "2", "1", "TOKEN=hiddenvalue"],
            vec!["hold", "2", "1", "hiddenvalue\nmore"],
            vec!["require", "2", "1"],
            vec!["require", "2", "1", "a,a"],
            vec!["require", "2", "1", "a", "--none"],
            vec!["target", "2", "1", "bad", "a"],
            vec![
                "target",
                "2",
                "1",
                &head,
                "a",
                "https://github.com/example/demo/pull/8?hiddenvalue",
            ],
            vec!["review", "2", "1", &head, "ok", "fine"],
            vec!["rely", "2", "1", "upload.retry", "latest"],
            vec!["rely", "2", "1", "Upload.Retry", "3"],
            vec!["transfer", "2", "1", "team", "a"],
            vec!["resolve", "2", "1", "a"],
        ] {
            let error = parse(&args(&words)).unwrap_err();
            assert!(!error.contains("hiddenvalue"));
        }
    }
}
