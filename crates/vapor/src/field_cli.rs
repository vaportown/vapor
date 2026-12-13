// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use serde::Deserialize;
use std::io::Read;
mod evidence;
mod feedback;
mod portable;
use vapor_proto::field_evidence::{EvidenceSearch, MemoryAction, matches_read};
use vapor_proto::field_memory::{
    MemoryEntry, MemoryRead, MemoryWrite, MemoryWriteResult, exact_reference,
};
use vapor_store::portable_app::{VerifiedApp, verify_release};

const INVALID_REPLY: &str = "Invalid Field response";

enum MemoryRequest {
    Read(MemoryRead),
    Search(EvidenceSearch),
    Write(MemoryWrite),
    Management,
}

impl MemoryRequest {
    fn parse(op: &str, bytes: &[u8]) -> Result<Self, &'static str> {
        let invalid = match op {
            "search" => "Invalid Field search",
            "read" => "Invalid Field read",
            "write" => "Invalid Field write",
            "grant" | "revoke" => return Ok(Self::Management),
            _ => return Err("Invalid Field operation"),
        };
        Ok(match MemoryAction::decode(op, bytes).ok_or(invalid)? {
            MemoryAction::Read(read) => Self::Read(read),
            MemoryAction::Search(search) => Self::Search(search),
            MemoryAction::Write(write) => Self::Write(write),
        })
    }

    fn pass_request(
        &self,
        original: serde_json::Value,
    ) -> Result<(&'static str, serde_json::Value), &'static str> {
        match self {
            Self::Search(_) => Ok(("field/search", original)),
            Self::Read(_) => Ok(("field/read", original)),
            // The legacy firsthand source accepts and discards extra metadata. Forward
            // only the typed write, preserving that behavior for earlier clients.
            Self::Write(w) => serde_json::to_value(w)
                .map(|value| ("field/write", value))
                .map_err(|_| "Invalid Field request"),
            Self::Management => Err("Only the person manages Field memory grants"),
        }
    }

    fn checked_reply(&self, bytes: &[u8], markdown: bool) -> Result<String, &'static str> {
        if bytes.len() > 32 * 1024 {
            return Err(INVALID_REPLY);
        }
        match self {
            Self::Search(q) => return evidence::reply(q, bytes, markdown),
            Self::Read(q) => {
                let row: MemoryEntry = serde_json::from_slice(bytes).map_err(|_| INVALID_REPLY)?;
                if !matches_read(q, &row) {
                    return Err(INVALID_REPLY);
                }
                serde_json::to_string(&row)
            }
            Self::Write(w) => {
                let result: MemoryWriteResult =
                    serde_json::from_slice(bytes).map_err(|_| INVALID_REPLY)?;
                let matches = match &result {
                    MemoryWriteResult::Saved { receipt } => {
                        receipt.sequence > 0
                            && exact_reference(&receipt.reference).is_some_and(|(name, rev)| {
                                name == w.reference
                                    && Some(rev) == w.expected_revision.checked_add(1)
                            })
                    }
                    MemoryWriteResult::Conflict {
                        current: Some(reference),
                    } => exact_reference(reference).is_some_and(|(name, _)| name == w.reference),
                    MemoryWriteResult::Conflict { current: None }
                    | MemoryWriteResult::Unavailable => true,
                };
                if !matches {
                    return Err(INVALID_REPLY);
                }
                serde_json::to_string(&result)
            }
            Self::Management => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Applied {
                    applied: bool,
                }
                let result: Applied = serde_json::from_slice(bytes).map_err(|_| INVALID_REPLY)?;
                return if result.applied {
                    Ok(r#"{"applied":true}"#.into())
                } else {
                    Err(INVALID_REPLY)
                };
            }
        }
        .map_err(|_| INVALID_REPLY)
    }
}

mod selection;

fn read_app(path: &str) -> Result<VerifiedApp, String> {
    let size = "Choose a signed app file of at most 8192 bytes";
    let data = crate::media::read_bounded_file(
        std::path::Path::new(path),
        vapor_proto::portable_app::MAX_APP_BYTES,
        size,
        size,
    )?;
    verify_release(&data).map_err(String::from)
}

// spec[impl app.install.binding]
// One invocation binds one reviewed file to an independent search from stdin.
// The app cannot supply pins, a project, credentials, or a destination.
fn check_binding(app: &VerifiedApp, digest: &str) -> Result<(), &'static str> {
    if !app.release().reusable {
        return Err("The publisher allows inspection only");
    }
    if app.release().digest != digest {
        return Err("The app differs from the reviewed digest. Inspect the file again");
    }
    Ok(())
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    if let [kind, op, file] = args
        && kind == "app"
        && op == "inspect"
    {
        print!("{}", portable::inspect(&read_app(file)?));
        return Ok(0);
    }
    if args.first().is_some_and(|kind| kind == "fuel-marks") {
        return crate::field_fuel_cli::run(&args[1..]).await;
    }
    let usage = "usage: vapor field {quotes (prepare|save|search|forget) | fuel-marks (prepare|save|status|search|forget) | memory (grant|revoke|write|read) | selection (prepare|confirm|status|cancel)} --stdin\n       vapor field app inspect FILE\n       vapor field memory search --stdin [--markdown | --app FILE --digest SHA256]\n       vapor field feedback (enroll|coverage|export|offer|grade) --stdin";
    let markdown = matches!(args,[kind,op,flag,format] if kind=="memory" && op=="search" && flag=="--stdin" && format=="--markdown");
    let app = if let [kind, op, flag, format, file, digest_flag, digest] = args
        && kind == "memory"
        && op == "search"
        && flag == "--stdin"
        && format == "--app"
        && digest_flag == "--digest"
    {
        crate::client::require_person_context("Using a Field app")?;
        let app = read_app(file)?;
        check_binding(&app, digest)?;
        Some(app)
    } else {
        None
    };
    let args = if markdown || app.is_some() {
        &args[..3]
    } else {
        args
    };
    let [kind, op, input] = args else {
        return Err(usage.into());
    };
    if input != "--stdin" {
        return Err(usage.into());
    }
    if kind == "feedback" {
        return feedback::run(op).await;
    }
    if kind == "selection" {
        return selection::run(op).await;
    }
    let (path, purpose) = match (kind.as_str(), op.as_str()) {
        ("quotes", "prepare") => ("/v1/field/forum-quotes/prepare", "Forum quotes"),
        ("quotes", "save") => ("/v1/field/forum-quotes/save", "Forum quotes"),
        ("quotes", "search") => ("/v1/field/forum-quotes/search", "Forum quotes"),
        ("quotes", "forget") => ("/v1/field/forum-quotes/forget", "Forum quotes"),
        ("memory", "grant") => ("/v1/field/memory/grant", "Field memory"),
        ("memory", "revoke") => ("/v1/field/memory/revoke", "Field memory"),
        ("memory", "write") => ("/v1/field/memory/write", "Field memory"),
        ("memory", "search") => ("/v1/field/memory/search", "Field memory"),
        ("memory", "read") => ("/v1/field/memory/read", "Field memory"),
        _ => return Err(usage.into()),
    };
    let in_pass = kind == "memory" && std::env::var_os("VAPOR_TASK_ID").is_some();
    let home = if in_pass {
        if !matches!(op.as_str(), "read" | "write" | "search") {
            return Err("Only the person manages Field memory grants".into());
        }
        None
    } else {
        Some(crate::client::local_person_home(purpose)?)
    };
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(32 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the Field request")?;
    if body.len() > 32 * 1024 {
        return Err("Invalid Field request".into());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| "Invalid Field request")?;
    let memory = if kind == "memory" {
        Some(MemoryRequest::parse(op, &body)?)
    } else {
        None
    };
    let bytes = if let Some(home) = home {
        drop(value);
        let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
        client
            .actor_response(
                "POST",
                path,
                Some(&body),
                None,
                None,
                Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
            )
            .await?
    } else {
        // The typed parse above checks the original bytes, including duplicate fields.
        let (resource, value) = memory.as_ref().ok_or(usage)?.pass_request(value)?;
        crate::mission_checkpoint::field(resource, value).await?
    };
    if let Some(app) = app {
        let Some(MemoryRequest::Search(query)) = memory else {
            return Err(usage.into());
        };
        print!("{}", portable::render(&app, &query, &bytes)?);
    } else if let Some(memory) = memory {
        println!("{}", memory.checked_reply(&bytes, markdown)?);
    } else {
        let answer: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|err| format!("Invalid mission answer: {err}"))?;
        println!("{answer}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    pub(super) fn sample_app(key: &str) -> VerifiedApp {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../../vapor-proto/fixtures/portable-app-v1.json"
        ))
        .unwrap();
        let file: vapor_proto::portable_app::AppRelease =
            serde_json::from_value(fixtures[key].clone()).unwrap();
        verify_release(&serde_json::to_vec(&file).unwrap()).unwrap()
    }

    // spec[verify app.install.binding]
    #[test]
    fn app_requires_the_reviewed_digest_for_this_search() {
        let app = sample_app("release");
        assert!(check_binding(&app, &app.release().digest).is_ok());
        assert!(check_binding(&app, "").is_err());
        assert!(check_binding(&sample_app("update"), &app.release().digest).is_err());
    }

    fn check(op: &str, req: &Value, reply: &Value) -> Result<String, &'static str> {
        MemoryRequest::parse(op, &serde_json::to_vec(req).unwrap())?
            .checked_reply(&serde_json::to_vec(reply).unwrap(), false)
    }

    // Keep the original bytes so duplicate fields reach the same parser as in the host.
    #[test]
    fn memory_actions_match_the_host_before_forwarding_a_pass_request() {
        for case in include_str!("../../vapor-proto/fixtures/field-memory-actions.txt").lines() {
            let (op, rest) = case.split_once(' ').unwrap();
            let (expected, body) = rest.split_once(' ').unwrap();
            let result = MemoryRequest::parse(op, body.as_bytes());
            match expected {
                "ok" => {
                    let request = serde_json::from_str(body).unwrap();
                    let (route, _) = result.unwrap().pass_request(request).unwrap();
                    assert_eq!(route, format!("field/{op}"), "{case}");
                }
                "reject" => assert_eq!(
                    result.err(),
                    Some(format!("Invalid Field {op}").as_str()),
                    "{case}"
                ),
                _ => panic!("Unknown case {case}"),
            }
        }
        assert_eq!(
            MemoryRequest::parse("unknown", b"{}").err(),
            Some("Invalid Field operation")
        );
        for op in ["grant", "revoke"] {
            let request = MemoryRequest::parse(op, b"{}").unwrap();
            assert!(matches!(&request, MemoryRequest::Management));
            assert_eq!(
                request.pass_request(json!({})),
                Err("Only the person manages Field memory grants")
            );
        }
    }

    #[test]
    fn field_read_only_prints_the_selected_project_record_and_time_window() {
        let mut request = json!({"project":"books","reference":"observation/blue","known_through":5,"effective_at":8,"purpose":"review"});
        let row = json!({"project":"books","scope":"fixture","actor":"person","receipt":{"reference":"observation/blue#r2","recorded_at":7,"sequence":5},"effective_at":8,
            "body":{"kind":"observation","source":{"kind":"firsthand"},"text":"synthetic marker"},"witnesses":[]});
        assert!(check("read", &request, &row).is_ok());
        for (path, bad) in [
            ("/project", json!("unrelated")),
            ("/receipt/reference", json!("observation/other#r2")),
            ("/receipt/reference", json!("observation/blue#r02")),
            ("/receipt/sequence", json!(0)),
            ("/receipt/sequence", json!(6)),
            ("/effective_at", json!(9)),
            ("/effective_at", Value::Null),
            ("/body/kind", json!("SYNTHETIC_UNREVIEWED_MARKER")),
        ] {
            let mut other = row.clone();
            *other.pointer_mut(path).unwrap() = bad;
            assert_eq!(check("read", &request, &other), Err(INVALID_REPLY));
        }
        request["reference"] = json!("observation/blue#r1");
        assert_eq!(check("read", &request, &row), Err(INVALID_REPLY));
        request["reference"] = json!("observation/blue#r2");
        assert!(check("read", &request, &row).is_ok());
    }

    #[test]
    fn pass_queries_reject_duplicate_keys_and_unselected_metadata() {
        for request in [
            r#"{"project":"books","project":"other","pins":["claim/p#r1"]}"#,
            r#"{"project":"books","pins":["claim/p#r1"],"extra":"unselected"}"#,
            r#"{"project":"books","pins":["claim/p#r1"],"links_to":{"observation":"observation/o#r1","extra":"unselected"}}"#,
        ] {
            assert!(MemoryRequest::parse("search", request.as_bytes()).is_err());
        }
        for request in [
            r#"{"project":"books","reference":"claim/p#r1","reference":"claim/p#r2"}"#,
            r#"{"project":"books","reference":"claim/p#r1","extra":"unselected"}"#,
        ] {
            assert!(MemoryRequest::parse("read", request.as_bytes()).is_err());
        }
    }

    #[test]
    fn a_pass_drops_unmodeled_firsthand_write_metadata_before_transmission() {
        let input = json!({"project":"books","scope":"one","reference":"observation/read",
            "operation_id":"one","expected_revision":0,"body":{"kind":"observation",
            "text":"selected","source":{"kind":"firsthand","extra":"unselected"}}});
        let memory = MemoryRequest::parse("write", &serde_json::to_vec(&input).unwrap()).unwrap();
        let (resource, send) = memory.pass_request(input).unwrap();
        assert_eq!(resource, "field/write");
        assert_eq!(send["body"]["source"], json!({"kind":"firsthand"}));
    }

    #[test]
    fn field_writes_only_print_compatible_opaque_receipts() {
        let write = json!({"project":"books","scope":"fixture","reference":"observation/red","operation_id":"write","expected_revision":1,"body":{"kind":"withdraw","reason":"fixture"}});
        let saved = json!({"status":"saved","receipt":{"reference":"observation/red#r2","recorded_at":7,"sequence":5}});
        assert!(check("write", &write, &saved).is_ok());
        for reference in [
            "observation/other#r2",
            "observation/red#r3",
            "observation/red#r02",
        ] {
            let mut wrong = saved.clone();
            wrong["receipt"]["reference"] = json!(reference);
            assert_eq!(check("write", &write, &wrong), Err(INVALID_REPLY));
        }
        assert!(
            check(
                "write",
                &write,
                &json!({"status":"conflict","current":"observation/red#r3"})
            )
            .is_ok()
        );
        assert_eq!(
            check(
                "write",
                &write,
                &json!({"status":"conflict","current":"observation/other#r3"})
            ),
            Err(INVALID_REPLY)
        );
        assert_eq!(
            check(
                "grant",
                &json!({}),
                &json!({"applied":true,"unrelated":"marker"})
            ),
            Err(INVALID_REPLY)
        );
    }
}
