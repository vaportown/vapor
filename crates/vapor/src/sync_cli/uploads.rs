// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Disclose the destination and exact scope before the person opts in.

use super::{USAGE, request};
use serde_json::json;
use vapor_store::replication::{UploadCategory, UploadKind, UploadPreview};

#[derive(Debug, PartialEq)]
pub(super) enum Command<'a> {
    Preview {
        json: bool,
    },
    Choose {
        revision: &'a str,
        queued: Vec<UploadKind>,
        future: Vec<UploadKind>,
    },
    Pause,
}

fn categories(names: &str) -> Result<Vec<UploadKind>, String> {
    let mut items = vec![];
    for name in names.split(',') {
        let kind = match name {
            "sessions" => UploadKind::Sessions,
            "forum" => UploadKind::Forum,
            "plugins" => UploadKind::Plugins,
            _ => return Err(USAGE.into()),
        };
        if items.contains(&kind) {
            return Err(USAGE.into());
        }
        items.push(kind);
    }
    Ok(items)
}

fn is_revision(revision: &str) -> bool {
    revision.len() == 64
        && revision
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(super) fn parse<'a>(args: &'a [&'a str]) -> Result<Command<'a>, String> {
    Ok(match args {
        ["preview"] => Command::Preview { json: false },
        ["preview", "--json"] => Command::Preview { json: true },
        ["pause"] => Command::Pause,
        ["uploads", revision, tail @ ..] if is_revision(revision) && !tail.is_empty() => {
            let (mut queued, mut future) = (vec![], vec![]);
            let mut rest = tail;
            while !rest.is_empty() {
                match rest {
                    ["--queued", names, more @ ..] if queued.is_empty() => {
                        queued = categories(names)?;
                        rest = more;
                    }
                    ["--future", names, more @ ..] if future.is_empty() => {
                        future = categories(names)?;
                        rest = more;
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            Command::Choose {
                revision,
                queued,
                future,
            }
        }
        _ => return Err(USAGE.into()),
    })
}

pub(super) fn summary(view: &UploadPreview) -> String {
    if view.legacy_off {
        return "Device group requires encrypted sync. Legacy uploads blocked.".into();
    }
    let approved: u64 = view.categories.iter().map(|c| c.approved).sum();
    let future = view.categories.iter().filter(|c| c.future).count();
    let mut text = format!(
        "Uploads   {} approved",
        count(approved, "queued edit", "queued edits")
    );
    let waiting = waiting(view);
    if waiting > 0 {
        text.push_str(&format!("   {waiting} waiting for your choice"));
    }
    text.push_str(&format!(
        "   {} for future edits",
        count(future as u64, "category", "categories")
    ));
    text
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Queued edits no choice covers yet, in one category.
fn unchosen(row: &UploadCategory) -> u64 {
    row.queued.saturating_sub(row.approved)
}

fn waiting(view: &UploadPreview) -> u64 {
    view.categories.iter().map(unchosen).sum()
}

fn name(kind: UploadKind) -> &'static str {
    match kind {
        UploadKind::Sessions => "sessions",
        UploadKind::Forum => "forum",
        UploadKind::Plugins => "plugins",
    }
}

/// What a refusal on an upload route means. `write` marks a request that would have
/// changed the choices. A daemon from an earlier release sends a status and no code.
pub(super) fn failure(status: u16, write: bool, body: &[u8]) -> String {
    let code = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("code")?.as_str().map(str::to_owned));
    let reason = match (code.as_deref(), status) {
        (Some("stale"), _) => "The preview is out of date. Run 'vapor sync preview' again.",
        (Some("unlinked"), _) => {
            "This host has no verified sync destination. Start vapord with --sync and sign in."
        }
        (Some("encrypted"), _) => {
            "This store switched to encrypted sync, and uploads the relay can read stay off. Retrying will not change that."
        }
        (Some("moved"), _) => "The database file moved while Vapor had it open. Restart Vapor.",
        (Some("busy"), _) => "The store was busy. Try again.",
        (_, 404) => {
            return "This vapord is older than this command. Restart it so it updates, for example with 'vapor daemon restart'.".into();
        }
        (_, 409) => "Check the account and pending edits with 'vapor sync preview'.",
        _ => return format!("The local daemon returned HTTP {status}."),
    };
    if write {
        format!("Uploads unchanged. {reason}")
    } else {
        reason.into()
    }
}

fn render(view: &UploadPreview) -> String {
    use std::fmt::Write;
    let mut text = match (&view.origin, &view.account) {
        (Some(origin), Some(account)) => format!(
            "Vapor account {}\nRelay {}", account.escape_debug(), origin.escape_debug()),
        _ => "No verified sync account. Start vapord with --sync to connect before approving uploads.".into(),
    };
    let _ = write!(text, "\n{}", summary(view));
    for row in &view.categories {
        let _ = write!(
            text,
            "\n{}   {} queued   {} bytes   {} approved   {} deferred   future {}",
            name(row.category),
            row.queued,
            row.bytes,
            row.approved,
            row.deferred,
            if row.future { "on" } else { "off" }
        );
        if unchosen(row) > 0 {
            let _ = write!(text, "   {} waiting for your choice", unchosen(row));
        }
    }
    if view.unclassified > 0 {
        let _ = write!(
            text,
            "\n{} unrecognized edits stay here.",
            view.unclassified
        );
    }
    text.push_str("\nBytes cover queued JSON. Separate objects and transfer overhead are extra. Deferred edits need review.");
    if view.account.is_some() && !view.legacy_off {
        text.push_str("\nThe relay can read these uploads. Sessions include IDs and status. Forum includes posts and answers. Plugins include packages and account and project fields.");
        text.push_str("\nA choice replaces both lists. Omitted categories stay here. Future edits to skipped records stay here until reviewed.");
        text.push_str("\nThis preview ID stays valid when new edits are queued after it. An edit queued after this preview uploads only when its category is in the future list.");
        text.push_str("\nA category chosen for future edits alone keeps every record queued at the time of the choice here until the next review.");
        let _ = write!(text, "\nPreview ID {}", view.revision);
    }
    text
}

/// Reads the daemon's answer to a request it accepted.
fn accepted(command: &Command<'_>, bytes: &[u8]) -> Result<UploadPreview, String> {
    // The daemon answered 200, so a write took effect even when its reply is unreadable.
    let unreadable = match command {
        Command::Preview { .. } => "Invalid upload preview. Run 'vapor sync preview' again.",
        Command::Choose { .. } => {
            "The daemon's reply could not be read, so the choice may have been saved. Check with 'vapor sync preview'."
        }
        Command::Pause => {
            "The daemon's reply could not be read, so uploads may be paused. Check with 'vapor sync preview'."
        }
    };
    serde_json::from_slice::<UploadPreview>(bytes)
        .ok()
        .filter(|view| is_revision(&view.revision))
        .ok_or_else(|| unreadable.into())
}

/// What a saved choice approved and what it left waiting.
fn result_line(view: &UploadPreview) -> String {
    let approved: u64 = view.categories.iter().map(|c| c.approved).sum();
    let mut text = format!(
        "Choice saved. {} approved",
        count(approved, "queued edit", "queued edits")
    );
    let waiting = waiting(view);
    if waiting > 0 {
        text.push_str(&format!(", {waiting} waiting for your choice"));
    }
    let future: Vec<_> = view
        .categories
        .iter()
        .filter(|c| c.future)
        .map(|c| name(c.category))
        .collect();
    text.push_str(&match future.as_slice() {
        [] => ". Future edits stay here.".to_string(),
        [one] => format!(". Future {one} edits upload."),
        [one, two] => format!(". Future {one} and {two} edits upload."),
        [most @ .., last] => format!(". Future {}, and {last} edits upload.", most.join(", ")),
    });
    text
}

/// Whether the daemon's status says it runs without `--sync`.
fn sync_is_off(status: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(status)
        .ok()
        .is_some_and(|v| v["activity"]["enabled"] == false)
}

pub(super) async fn run(command: Command<'_>) -> Result<(), String> {
    let path = "/v2/sync/uploads";
    let bytes = match &command {
        Command::Preview { .. } => request(path, None).await?,
        Command::Choose {
            revision,
            queued,
            future,
        } => {
            request(
                path,
                Some(json!({"revision":revision,"queued":queued,"future":future})),
            )
            .await?
        }
        Command::Pause => request("/v2/sync/uploads/pause", Some(json!({}))).await?,
    };
    let view = accepted(&command, &bytes)?;
    if matches!(command, Command::Preview { json: true }) {
        println!(
            "{}",
            serde_json::to_string_pretty(&view).map_err(|e| e.to_string())?
        );
    } else {
        if matches!(command, Command::Pause) {
            if view.categories.iter().any(|c| c.approved > 0 || c.future) {
                return Err("Could not confirm the pause. Run 'vapor sync preview'.".into());
            }
            println!(
                "Uploads paused. A request in progress may finish. Downloads and live access are unchanged."
            );
        }
        if matches!(command, Command::Choose { .. }) {
            println!("{}", result_line(&view));
            // The choice is saved either way, so a failed read stays quiet.
            if let Ok(status) = request("/v2/sync/status?after=0", None).await
                && sync_is_off(&status)
            {
                println!(
                    "Sync is off on this daemon. Nothing uploads until vapord runs with --sync."
                );
            }
        }
        println!("{}", render(&view));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_store::VaporStore;

    #[test]
    fn review_identifies_the_destination_without_previewing_private_content() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let empty = render(&db.sync_upload_preview().unwrap());
        assert!(empty.contains("No verified sync account"));
        assert!(!empty.contains("Preview ID"));
        db.bind_sync_account("https://relay.invalid/", "owner")
            .unwrap();
        db.forum_post(
            "private-folder",
            None,
            "private-title",
            "name",
            "private-answer",
            2,
        )
        .unwrap();
        let view = db.sync_upload_preview().unwrap();
        let text = render(&view);
        for required in [
            "owner",
            "https://relay.invalid/",
            "forum   2 queued",
            "0 approved",
            "The relay can read",
            "replaces both",
            &view.revision,
        ] {
            assert!(text.contains(required), "{required}");
        }
        assert!(!text.contains("private-"));
        let args = [
            "uploads",
            &view.revision,
            "--queued",
            "forum",
            "--future",
            "sessions",
        ];
        let Command::Choose {
            revision,
            queued,
            future,
        } = parse(&args).unwrap()
        else {
            panic!("missing upload choice")
        };
        let saved = db.set_sync_uploads(revision, &queued, &future).unwrap();
        assert!(summary(&saved).contains("2 queued edits approved"));
        assert_eq!(saved.categories.iter().filter(|c| c.future).count(), 1);
        assert!(
            saved
                .categories
                .iter()
                .any(|c| c.category == UploadKind::Sessions && c.future)
        );
        let paused = db.pause_sync_uploads().unwrap();
        assert!(
            paused
                .categories
                .iter()
                .all(|c| c.approved == 0 && !c.future)
        );
        assert_ne!(view.revision, paused.revision);
        assert_eq!(db.outbox_len().unwrap(), 2);
    }

    fn view(rows: [(UploadKind, u64, u64, bool); 3]) -> UploadPreview {
        UploadPreview {
            origin: Some("https://relay.invalid/".into()),
            account: Some("owner".into()),
            legacy_off: false,
            revision: "1a".repeat(32),
            categories: rows
                .into_iter()
                .map(|(category, queued, approved, future)| {
                    vapor_store::replication::UploadCategory {
                        category,
                        queued,
                        bytes: 10,
                        deferred: 0,
                        approved,
                        future,
                    }
                })
                .collect(),
            unclassified: 0,
        }
    }

    #[test]
    fn a_saved_choice_reports_what_is_approved_and_what_waits() {
        use UploadKind::{Forum, Plugins, Sessions};
        let mixed = view([
            (Sessions, 4, 1, true),
            (Forum, 2, 2, true),
            (Plugins, 1, 0, false),
        ]);
        assert_eq!(
            result_line(&mixed),
            "Choice saved. 3 queued edits approved, 4 waiting for your choice. Future sessions and forum edits upload."
        );
        let all = view([
            (Sessions, 1, 1, true),
            (Forum, 0, 0, true),
            (Plugins, 0, 0, true),
        ]);
        assert_eq!(
            result_line(&all),
            "Choice saved. 1 queued edit approved. Future sessions, forum, and plugins edits upload."
        );
        let none = view([
            (Sessions, 2, 0, false),
            (Forum, 0, 0, false),
            (Plugins, 0, 0, false),
        ]);
        assert_eq!(
            result_line(&none),
            "Choice saved. 0 queued edits approved, 2 waiting for your choice. Future edits stay here."
        );

        // The summary and the table show the same wait.
        assert_eq!(
            summary(&mixed),
            "Uploads   3 queued edits approved   4 waiting for your choice   2 categories for future edits"
        );
        assert_eq!(
            summary(&all),
            "Uploads   1 queued edit approved   3 categories for future edits"
        );
        let table = render(&mixed);
        assert!(table.contains("1 approved   0 deferred   future on   3 waiting for your choice"));
        assert!(table.contains("plugins   1 queued   10 bytes   0 approved   0 deferred   future off   1 waiting for your choice"));
        assert!(
            table.contains("forum   2 queued   10 bytes   2 approved   0 deferred   future on\n")
        );
    }

    #[test]
    fn the_preview_says_what_happens_to_edits_queued_after_it() {
        use UploadKind::{Forum, Plugins, Sessions};
        let text = render(&view([
            (Sessions, 0, 0, false),
            (Forum, 0, 0, false),
            (Plugins, 0, 0, false),
        ]));
        for required in [
            "This preview ID stays valid when new edits are queued after it.",
            "An edit queued after this preview uploads only when its category is in the future list.",
            "A category chosen for future edits alone keeps every record queued at the time of the choice here until the next review.",
        ] {
            assert!(text.contains(required), "{required}\n{text}");
        }
        // An unlinked host has no ID to keep, so it shows no rule about one.
        let mut unlinked = view([
            (Sessions, 0, 0, false),
            (Forum, 0, 0, false),
            (Plugins, 0, 0, false),
        ]);
        unlinked.account = None;
        assert!(!render(&unlinked).contains("preview ID stays valid"));
    }

    #[test]
    fn an_accepted_choice_with_an_unreadable_reply_is_not_called_a_failure() {
        let revision = "1a".repeat(32);
        let choose = Command::Choose {
            revision: &revision,
            queued: vec![],
            future: vec![],
        };
        for body in [&b""[..], b"{}", b"<html>", br#"{"revision":"short"}"#] {
            let text = accepted(&choose, body).unwrap_err();
            assert!(text.contains("may have been saved"), "{text}");
            assert!(text.contains("'vapor sync preview'"), "{text}");
            assert!(
                !text.contains("Invalid") && !text.contains("fail"),
                "{text}"
            );
            let text = accepted(&Command::Pause, body).unwrap_err();
            assert!(
                text.contains("may be paused") && text.contains("'vapor sync preview'"),
                "{text}"
            );
            // A read saved nothing.
            let text = accepted(&Command::Preview { json: false }, body).unwrap_err();
            assert!(!text.contains("may have been"), "{text}");
        }
        use UploadKind::{Forum, Plugins, Sessions};
        let saved = view([
            (Sessions, 0, 0, false),
            (Forum, 0, 0, false),
            (Plugins, 0, 0, false),
        ]);
        let body = serde_json::to_vec(&saved).unwrap();
        assert_eq!(accepted(&choose, &body).unwrap(), saved);
    }

    #[test]
    fn a_choice_warns_when_the_daemon_runs_without_sync() {
        assert!(sync_is_off(
            br#"{"activity":{"enabled":false,"relay_enabled":true}}"#
        ));
        assert!(!sync_is_off(br#"{"activity":{"enabled":true}}"#));
        // No answer is no evidence that sync is off.
        for body in [
            &b""[..],
            b"{}",
            br#"{"activity":{}}"#,
            br#"{"activity":{"enabled":"no"}}"#,
        ] {
            assert!(!sync_is_off(body));
        }
    }
}
