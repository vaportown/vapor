// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Person-only queue inspection. The daemon validates the caller separately.
use crate::client::{self, DaemonEndpoint};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use vapor_os::secrets::Zeroizing;
use vapor_store::replication::{SyncIssue, SyncQueueStatus};

mod uploads;

const HELP: &str = "Inspect sync on this host from your own terminal.

  vapor sync status [--json] [--after <number>] [--questions-after <question-id>]
  vapor sync preview [--json]
  vapor sync uploads <preview-id> [--queued <categories>] [--future <categories>]
  vapor sync pause
  vapor sync retry <number>
  vapor sync export <number> --to <new-file>
  vapor sync answers <question-id> --project <project>
  vapor sync select-answer <question-id> --project <project> --expected <selected-id> --version <version> --choose <revision-id>

Preview the pinned Vapor account, relay, and queued sizes before approving
uploads. The relay can read this data, including Forum posts and plugin
packages. Use sessions, forum, or plugins, separated by commas. For example,
'vapor sync uploads <preview-id> --queued sessions --future sessions' selects
both pending and future session edits. Each choice replaces both lists.
A preview ID stays valid when new edits are queued after it. An edit queued
after the preview uploads only when its category is in the future list. A
category chosen for future edits alone keeps every record queued at the time
of the choice local until the next review. Skipped records stay local until
reviewed. Pause stops new uploads. Requests in progress may finish. Downloads
and live relay access are separate.

Status lists up to 100 deferred or conflicting edits and 100 questions with
unresolved answers. Use the number beside an exportable edit to save its scrubbed JSON
to a new private file. Exported text can be sensitive. Retry queues eligible
edits for the next sync. A conflicting edit needs a new decision. These
commands never turn on sync.

Answers prints private JSON. Check the selected answer, version, and all
revisions before choosing. If another answer arrives, read the list again.";

const USAGE: &str = "Run 'vapor sync --help' for usage.";

#[derive(Debug, PartialEq)]
enum Action<'a> {
    Help,
    Uploads(uploads::Command<'a>),
    Status {
        json: bool,
        after: i64,
        questions_after: Option<&'a str>,
    },
    Retry(i64),
    Export(i64, &'a Path),
    Answers(Value),
    Select(Value),
}
fn number(value: &str) -> Result<i64, String> {
    value
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| "Use the positive number from 'vapor sync status'.".to_string())
}
fn parse<'a>(args: &'a [&'a str]) -> Result<Action<'a>, String> {
    Ok(match args {
        [] | ["-h" | "--help" | "help"] => Action::Help,
        ["preview" | "uploads" | "pause", ..] => Action::Uploads(uploads::parse(args)?),
        ["status", tail @ ..] => {
            let mut after = 0;
            let mut questions_after = None;
            let mut json = false;
            let mut rest = tail;
            while !rest.is_empty() {
                match rest {
                    ["--after", n, more @ ..] if after == 0 => {
                        after = number(n)?;
                        rest = more;
                    }
                    ["--questions-after", id, more @ ..]
                        if questions_after.is_none() && !id.is_empty() && id.len() <= 1024 =>
                    {
                        questions_after = Some(*id);
                        rest = more;
                    }
                    ["--json", more @ ..] if !json => {
                        json = true;
                        rest = more;
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            Action::Status {
                json,
                after,
                questions_after,
            }
        }
        ["retry", n] => Action::Retry(number(n)?),
        ["export", n, "--to", path] if !path.is_empty() => {
            Action::Export(number(n)?, Path::new(path))
        }
        ["answers", question, "--project", project] => {
            Action::Answers(json!({"question_id": question, "project": project}))
        }
        [
            "select-answer",
            question,
            "--project",
            project,
            "--expected",
            selected,
            "--version",
            version,
            "--choose",
            chosen,
        ] => Action::Select(json!({"question_id": question, "project": project,
                "expected_id":selected, "expected_version":version, "chosen_id":chosen})),
        _ => return Err(USAGE.into()),
    })
}

async fn request(path: &str, body: Option<Value>) -> Result<Vec<u8>, String> {
    client::local_history_home("Sync recovery")?;
    let endpoint = DaemonEndpoint::parse(client::DEFAULT_DAEMON_URL)?;
    let token = Zeroizing::new(client::local_actor_token(Some("Use your own terminal."))?);
    let data = body.map(|v| v.to_string());
    let response = client::http_request_async_with_auth(
        &endpoint,
        if data.is_some() { "POST" } else { "GET" },
        path,
        data.as_deref().map(str::as_bytes),
        Some(&token),
        Duration::from_secs(3),
        Duration::from_secs(30),
    )
    .await?;
    match response.status {
        200 => Ok(response.body),
        status => Err(failure(status, path, data.is_some(), &response.body)),
    }
}

/// What a refused request means to the person. `write` marks a POST. A daemon
/// from an earlier release sends no body, so every status has a sentence of its own.
fn failure(status: u16, path: &str, write: bool, body: &[u8]) -> String {
    let route = path.split('?').next().unwrap_or(path);
    let uploads = route == "/v2/sync/uploads" || route.starts_with("/v2/sync/uploads/");
    match status {
        401 | 403 => "Run this command as the person who owns the local daemon.".into(),
        // Only a choice leaves the uploads as they were. A pause takes effect
        // before the reply is built, so its failure promises nothing.
        _ if uploads => uploads::failure(status, write && route == "/v2/sync/uploads", body),
        404 => "The local daemon could not find that edit or command.".into(),
        409 => "The edit changed or cannot be retried. Read the latest status or answers.".into(),
        _ => format!("The local daemon returned HTTP {status}."),
    }
}

#[derive(Deserialize)]
struct Report {
    queue: SyncQueueStatus,
    uploads: Option<vapor_store::replication::UploadPreview>,
    uploads_problem: Option<String>,
    issues: Vec<SyncIssue>,
    activity: Activity,
    next_after: Option<i64>,
    unresolved_answers: Vec<vapor_store::forum_answers::UnresolvedAnswer>,
    next_question_after: Option<String>,
}
#[derive(Deserialize)]
struct Activity {
    enabled: bool,
    relay_enabled: Option<bool>,
    relay_content: Option<bool>,
    last_pull_secs: Option<u64>,
    transfer_problem: Option<String>,
    push_problem: Option<String>,
}

fn age(secs: u64, now: u64) -> String {
    if secs > now {
        return "ahead of the local clock".into();
    }
    let elapsed = now - secs;
    match elapsed {
        0..60 => format!("{elapsed}s ago"),
        60..3600 => format!("{}m ago", elapsed / 60),
        _ => format!("{}h ago", elapsed / 3600),
    }
}
fn render(report: Report, now: u64) -> String {
    use std::fmt::Write;
    let Report {
        queue,
        uploads,
        uploads_problem,
        issues,
        activity,
        next_after,
        unresolved_answers,
        next_question_after,
    } = report;
    let mut text = format!(
        "Sync {}   {} pending   {} deferred   {} conflicts\nReceived through {}",
        if activity.enabled { "on" } else { "off" },
        queue.pending,
        queue.deferred,
        queue.conflicts,
        queue.cursor
    );
    if let Some(pulled) = activity.last_pull_secs {
        let _ = write!(text, "   Last pull {}", age(pulled, now));
    }
    let relay = match (activity.relay_enabled, activity.relay_content) {
        (Some(false), _) => "off",
        (Some(true), Some(true)) => "content enabled. The relay can read prompts and paths.",
        (Some(true), Some(false)) => "status and IDs. Paired views have separate permissions.",
        _ => "unknown on this daemon",
    };
    let _ = write!(text, "\nLive relay   {relay}");
    if let Some(view) = uploads {
        let _ = write!(
            text,
            "\n{}\nReview with 'vapor sync preview'.",
            uploads::summary(&view)
        );
    } else if let Some(problem) = uploads_problem {
        let _ = write!(text, "\nUploads   {}", problem.escape_debug());
    } else {
        text.push_str("\nThis daemon does not report upload choices. Check its sync settings.");
    }
    if let Some(ms) = queue.oldest_pending_ms {
        let _ = write!(text, "\nOldest pending edit {}", age(ms / 1000, now));
    }
    if queue.pending_icons > 0 {
        let _ = write!(
            text,
            "\nSession icons awaiting download {}",
            queue.pending_icons
        );
    }
    for message in [activity.transfer_problem, activity.push_problem]
        .into_iter()
        .flatten()
    {
        let _ = write!(text, "\n{}", message.escape_debug());
    }
    for i in issues {
        let action = if i.retryable {
            "retry or export"
        } else if matches!(
            i.reason.as_str(),
            "package needs review"
                | "invalid queued envelope"
                | "invalid queued columns"
                | "invalid queued key"
        ) {
            "manual review on this host"
        } else {
            "export"
        };
        let _ = write!(
            text,
            "\n{}   {}/{}   {}   {}",
            i.local_seq,
            i.namespace.escape_debug(),
            i.table.escape_debug(),
            i.reason.escape_debug(),
            action
        );
    }
    if let Some(after) = next_after {
        let _ = write!(text, "\nMore edits in 'vapor sync status --after {after}'.");
    }
    for q in unresolved_answers {
        let _ = write!(
            text,
            "\nQuestion {}   Project {}   review answers",
            q.question_id.escape_debug(),
            q.project.escape_debug()
        );
    }
    if let Some(id) = next_question_after {
        let _ = write!(
            text,
            "\nMore questions in 'vapor sync status --questions-after {}'.",
            id.escape_debug()
        );
    }
    text
}

fn save(path: &Path, seq: i64, bytes: &[u8]) -> Result<(), String> {
    let edit: vapor_proto::SyncOp =
        serde_json::from_slice(bytes).map_err(|_| "Invalid exported edit.")?;
    if edit.local_seq != seq {
        return Err("The exported edit has a different number.".into());
    }
    let parent = path
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    if !vapor_os::private_file::owned_private_regular(temp.as_file()).map_err(|e| e.to_string())? {
        return Err("Choose a folder that supports private files.".into());
    }
    serde_json::to_writer_pretty(temp.as_file_mut(), &edit).map_err(|e| e.to_string())?;
    temp.write_all(b"\n")
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    temp.persist_noclobber(path)
        .map_err(|e| format!("Choose a new file for this edit. {}", e.error))?;
    Ok(())
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    match parse(&args)? {
        Action::Help => println!("{HELP}"),
        Action::Uploads(command) => uploads::run(command).await?,
        Action::Status {
            json,
            after,
            questions_after,
        } => {
            let mut path = format!("/v2/sync/status?after={after}");
            if let Some(id) = questions_after {
                path.push_str("&questions_after=");
                path.push_str(&client::encode_path_segment(id));
            }
            let bytes = request(&path, None).await?;
            let report =
                serde_json::from_slice(&bytes).map_err(|_| "Invalid local sync status.")?;
            if json {
                println!(
                    "{}",
                    String::from_utf8(bytes).map_err(|_| "Invalid local sync status.")?
                );
            } else {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                println!("{}", render(report, now));
            }
        }
        Action::Retry(seq) => {
            let result = request(&format!("/v2/sync/issues/{seq}/retry"), Some(json!({}))).await?;
            if serde_json::from_slice::<Value>(&result)
                .ok()
                .is_none_or(|v| v["requeued"] != seq)
            {
                return Err("Read the queue again to confirm the retry.".into());
            }
            println!("Queued edit {seq} for the next sync.");
        }
        Action::Export(seq, path) => {
            let bytes = request(&format!("/v2/sync/issues/{seq}"), None).await?;
            save(path, seq, &bytes)?;
            println!("Saved edit {seq} to a private file.");
        }
        Action::Answers(payload) | Action::Select(payload) => {
            let path = if payload.get("chosen_id").is_some() {
                "/v2/sync/select-answer"
            } else {
                "/v2/sync/answers"
            };
            let bytes = request(path, Some(payload)).await?;
            let state: Value =
                serde_json::from_slice(&bytes).map_err(|_| "Invalid list of answers.")?;
            println!(
                "{}",
                serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
            );
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upload_choices_require_an_exact_preview_and_explicit_categories() {
        let revision = "1a".repeat(32);
        assert!(parse(&["preview"]).is_ok());
        assert!(parse(&["preview", "--json"]).is_ok());
        assert!(
            parse(&[
                "uploads",
                &revision,
                "--queued",
                "sessions,forum",
                "--future",
                "sessions"
            ])
            .is_ok()
        );
        assert!(parse(&["uploads", &revision, "--future", "plugins"]).is_ok());
        assert!(parse(&["pause"]).is_ok());
        for bad in [
            &["uploads", "invalid", "--queued", "forum"][..],
            &["uploads", &revision],
            &["uploads", &revision, "--queued", "unknown"],
            &["uploads", &revision, "--queued", ""],
            &["uploads", &revision, "--future", "forum,"],
            &["uploads", &revision, "--queued", "forum,forum"],
            &[
                "uploads", &revision, "--future", "forum", "--future", "plugins",
            ],
            &[
                "uploads", &revision, "--queued", "plugins", "--queued", "sessions",
            ],
            &["pause", "forum"],
            &["preview", "--all"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn a_refused_request_names_its_cause_and_the_next_step() {
        let uploads = "/v2/sync/uploads";
        let code = |code: &str| format!(r#"{{"code":"{code}"}}"#).into_bytes();
        for (status, name, expected) in [
            (409, "stale", "out of date. Run 'vapor sync preview' again"),
            (409, "unlinked", "Start vapord with --sync and sign in"),
            (410, "encrypted", "switched to encrypted sync"),
            (503, "moved", "Restart Vapor"),
            (503, "busy", "busy. Try again"),
        ] {
            let text = failure(status, uploads, true, &code(name));
            assert!(text.contains(expected), "{name}: {text}");
            assert!(text.starts_with("Uploads unchanged. "), "{name}: {text}");
            assert!(!text.contains("HTTP"), "{name}: {text}");
        }
        assert!(failure(410, uploads, true, &code("encrypted")).contains("Retrying will not"));
        // A read changes nothing, so it does not claim to have kept anything.
        assert!(!failure(503, uploads, false, &code("busy")).contains("unchanged"));
        // A pause takes effect before its reply, so a failure there keeps no promise.
        let paused = failure(503, "/v2/sync/uploads/pause", true, &code("moved"));
        assert!(paused.contains("Restart") && !paused.contains("unchanged"));

        // A daemon from an earlier release, or a code this command does not know.
        let earlier =
            "Uploads unchanged. Check the account and pending edits with 'vapor sync preview'.";
        for body in [
            &b""[..],
            b"{}",
            b"not json",
            br#"{"code":"later"}"#,
            br#"{"code":7}"#,
        ] {
            assert_eq!(failure(409, uploads, true, body), earlier);
        }
        assert_eq!(
            failure(503, uploads, true, br#"{"code":"later"}"#),
            "The local daemon returned HTTP 503."
        );
        assert_eq!(
            failure(500, uploads, false, b""),
            "The local daemon returned HTTP 500."
        );

        // The daemon has no such route: it is older than this command.
        for path in [uploads, "/v2/sync/uploads/pause"] {
            let text = failure(404, path, true, b"");
            assert!(
                text.contains("older") && text.contains("vapor daemon restart"),
                "{text}"
            );
        }

        // Other routes keep their sentences, and a code means nothing there.
        assert!(failure(404, "/v2/sync/issues/7", false, b"").contains("could not find"));
        assert!(failure(409, "/v2/sync/issues/7/retry", true, &code("stale")).contains("retried"));
        assert!(failure(409, "/v2/sync/select-answer", true, b"").contains("retried"));
        for status in [401, 403] {
            for path in [uploads, "/v2/sync/status?after=0"] {
                assert!(
                    failure(status, path, false, &code("busy")).contains("owns the local daemon")
                );
            }
        }
    }
    #[test]
    fn status_prints_the_rest_when_the_upload_choices_cannot_be_read() {
        let report = |extra: Value| {
            let mut value = json!({
                "queue":{"pending":3,"deferred":0,"conflicts":0,"cursor":2},
                "activity":{"enabled":true,"relay_enabled":true,"relay_content":false},
                "unresolved_answers":[],"issues":[]
            });
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            render(serde_json::from_value(value).unwrap(), 123)
        };
        let text = report(json!({"uploads":null,
            "uploads_problem":"The database file moved while open. Restart Vapor before syncing."}));
        assert!(text.contains("Sync on   3 pending"), "{text}");
        assert!(text.contains("Live relay   status and IDs"), "{text}");
        assert!(
            text.contains("Uploads   The database file moved while open."),
            "{text}"
        );
        assert!(!text.contains("does not report upload choices"), "{text}");
        assert!(!text.contains("Review with"), "{text}");
        for (content, expected) in [
            (json!(true), "Live relay   content enabled"),
            (Value::Null, "Live relay   unknown"),
        ] {
            let report = report(json!({
                "activity":{"enabled":true,"relay_enabled":true,"relay_content":content},
                "uploads":null
            }));
            assert!(report.contains(expected), "{report}");
            assert!(!report.contains("status and IDs"), "{report}");
        }
        // A daemon from an earlier release reports neither.
        assert!(report(json!({})).contains("does not report upload choices"));
        assert!(report(json!({"uploads":null})).contains("does not report upload choices"));
    }
    #[test]
    fn status_counts_the_edits_that_wait_for_a_choice() {
        let text = render(
            serde_json::from_value(json!({
                "queue":{"pending":5,"deferred":0,"conflicts":0,"cursor":2},
                "activity":{"enabled":true},"unresolved_answers":[],"issues":[],
                "uploads":{"origin":"https://relay.invalid/","account":"owner","legacy_off":false,
                    "revision":"1a".repeat(32),"unclassified":0,"categories":[
                    {"category":"sessions","queued":4,"bytes":9,"deferred":0,"approved":1,"future":true},
                    {"category":"forum","queued":2,"bytes":9,"deferred":0,"approved":2,"future":false},
                    {"category":"plugins","queued":1,"bytes":9,"deferred":0,"approved":0,"future":false}]}
            }))
            .unwrap(),
            123,
        );
        assert!(
            text.contains(
                "Uploads   3 queued edits approved   4 waiting for your choice   1 category for future edits"
            ),
            "{text}"
        );
    }
    #[test]
    fn unavailable_exports_require_manual_review() {
        for reason in [
            "package needs review",
            "invalid queued envelope",
            "invalid queued columns",
            "invalid queued key",
        ] {
            let status = render(
                serde_json::from_value(json!({
                    "queue":{"pending":0,"deferred":1,"conflicts":0,"cursor":2},
                    "activity":{"enabled":true},"unresolved_answers":[],
                    "issues":[{"local_seq":7,"namespace":"plugin","table":"package","pk":"p",
                     "reason":reason,"retryable":false}]
                }))
                .unwrap(),
                123,
            );
            assert!(status.contains("manual review"));
            assert!(!status.contains("export"));
        }
    }
    #[test]
    fn queue_numbers_and_flags_are_strict() {
        assert_eq!(
            parse(&[
                "status",
                "--after",
                "19",
                "--json",
                "--questions-after",
                "q1"
            ])
            .unwrap(),
            Action::Status {
                after: 19,
                questions_after: Some("q1"),
                json: true
            }
        );
        for bad in [
            &["retry", "0"][..],
            &["status", "--json", "--json"],
            &["retry", "-2"],
            &["status", "--after"],
            &["status", "--questions-after", ""],
            &["status", "--questions-after", "q", "--questions-after", "p"],
            &["export", "7", "--to", ""],
        ] {
            assert!(parse(bad).is_err());
        }
        assert_eq!(age(200, 100), "ahead of the local clock");
        assert_eq!(age(101, 178), "1m ago");
    }
    #[test]
    fn export_checks_the_number_before_creating_a_private_file_and_never_replaces_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("edit.json");
        let store = vapor_store::VaporStore::open_in_memory("host").unwrap();
        store
            .forum_post("demo", None, "topic", "author", "content", 1)
            .unwrap();
        let edit = store.pending_outbox_ops(1).unwrap().remove(0);
        let bytes = serde_json::to_vec(&edit).unwrap();
        assert!(save(&path, edit.local_seq + 1, &bytes).is_err());
        assert!(!path.exists());
        save(&path, edit.local_seq, &bytes).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(save(&path, edit.local_seq, &bytes).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(
            serde_json::from_slice::<vapor_proto::SyncOp>(&original).unwrap(),
            edit
        );
    }
}
