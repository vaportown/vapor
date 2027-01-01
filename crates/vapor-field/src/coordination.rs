// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::fmt::Write;
use vapor_os::time::rfc3339;
use vapor_proto::field::{Board, ConflictKind, Entry, Kind, StatusPage};

fn writer(e: &Entry, out: &mut String) {
    out.push_str(e.session.as_deref().unwrap_or("local terminal"));
    if let Some(worker) = &e.worker {
        let _ = write!(out, " ({worker})");
    }
}

/// [field.project] Leave information to recover from a conflict on both
/// transports. Old readers look for the same error string on a 409.
pub fn conflict_message(board: &Board) -> String {
    let mut out = String::new();
    if board.replayed {
        out.push_str("This request succeeded earlier. Some reservations have ended. Check status before editing.");
    }
    for c in &board.conflicts {
        if !out.is_empty() {
            out.push('\n');
        }
        let reason = match c.kind {
            ConflictKind::AlreadyYours => "is yours",
            ConflictKind::Reserved => "is active",
            ConflictKind::WrongWriter => "belongs to another writer",
            ConflictKind::Stale => "has a newer or different revision",
            ConflictKind::Ended => "has ended",
            ConflictKind::Missing => "was not found in this project",
        };
        let _ = write!(out, "Reservation #{} {reason}.", c.id);
        if let Some(e) = &c.entry {
            let _ = write!(
                out,
                " {}:{}  {}  ",
                e.id,
                e.revision.unwrap_or(1),
                e.draft.file.as_deref().unwrap_or_default()
            );
            writer(e, &mut out);
            if let Some(end) = e.ended {
                let _ = write!(out, "  ended {}", rfc3339(end));
            } else if let Some(end) = e.expires {
                let _ = write!(out, "  until {}", rfc3339(end));
            }
        }
    }
    out.push_str("\nNo reservations changed.");
    out
}

pub fn conflict_reply(board: &Board) -> serde_json::Value {
    let mut reply = serde_json::json!({
        "error":conflict_message(board),
        "project":board.project,
        "conflicts":board.conflicts,
    });
    if board.replayed {
        reply["replayed"] = true.into();
        reply["entries"] = serde_json::json!(board.entries);
    }
    reply
}

// [field.project] Keep active work to one line per path. Use the ordinary
// entries in JSON so a caller can apply a delta without parsing this display.
pub(super) fn status(board: &Board, page: &StatusPage, out: &mut String) {
    let _ = write!(out, " · {}", rfc3339(page.at));
    for e in &board.entries {
        let d = &e.draft;
        if d.kind == Kind::Work {
            let _ = write!(
                out,
                "\n#{}:{}  {}  ",
                e.id,
                e.revision.unwrap_or(1),
                d.file.as_deref().unwrap_or_default()
            );
            writer(e, out);
            if let Some(end) = e.expires {
                let _ = write!(out, "  until {}", rfc3339(end));
            }
            let _ = write!(out, "  {}", d.topic);
        } else {
            let _ = write!(out, "\n#{}  {}  {}  ", e.id, d.kind.name(), d.topic);
            writer(e, out);
            if let Some(path) = &d.file {
                let _ = write!(out, "  {path}");
            }
            let _ = write!(out, "\n  {}", d.text);
        }
    }
    if !page.removed.is_empty() {
        out.push_str("\nLeft this view");
        for n in &page.removed {
            let _ = write!(out, "  #{n}");
        }
    }
    if board.entries.is_empty() && page.removed.is_empty() {
        out.push_str("\nNo entries to show.");
    }
    if page.more_notes {
        out.push_str("\nOlder notes available with find --kind note.");
    }
    if let Some(next) = &page.next {
        let _ = write!(out, "\nNext page with the same filters  --next {next}");
    }
    if let Some(cursor) = &page.cursor {
        let _ = write!(out, "\nChanges with the same filters  --after {cursor}");
    }
}
