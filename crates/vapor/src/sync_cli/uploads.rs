// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Disclose the destination and exact scope before the person opts in.

use super::{USAGE, request};
use serde_json::json;
use vapor_store::replication::{UploadKind, UploadPreview};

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
    format!("Uploads   {approved} queued edits approved   {future} categories for future edits")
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
        let name = match row.category {
            UploadKind::Sessions => "sessions",
            UploadKind::Forum => "forum",
            UploadKind::Plugins => "plugins",
        };
        let _ = write!(
            text,
            "\n{name}   {} queued   {} bytes   {} approved   {} deferred   future {}",
            row.queued,
            row.bytes,
            row.approved,
            row.deferred,
            if row.future { "on" } else { "off" }
        );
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
        let _ = write!(text, "\nPreview ID {}", view.revision);
    }
    text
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
    let view: UploadPreview = serde_json::from_slice(&bytes)
        .map_err(|_| "Invalid upload preview. Run 'vapor sync preview' again.")?;
    if !is_revision(&view.revision) {
        return Err("The upload preview has an invalid ID.".into());
    }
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
}
