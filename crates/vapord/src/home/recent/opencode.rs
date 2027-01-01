// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] OpenCode 2.6.4 writes a request on its message, but the
//! answer lives in separate parts. A cancelled stream can have text too.
//! Read the last completed exchanges for the screen, without importing them.

use super::Place;
use std::path::Path;
use std::time::Duration;
use vapor_os::private_file;
use vapor_proto::home::{MOMENTS, Moment, MomentKind, Secs};
use vapor_store::sqlite_ffi::SqliteConn;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Source {
    Local,
    OpenRouter,
    // A shell start can have a model name valid on either source.
    Unknown,
}

pub(super) fn read(home: &Path, place: &Place, detail: bool) -> Option<Vec<Moment>> {
    exchanges(selected(home, place)?, &place.id, detail, detail)
}

/// The pane needs only this turn, even when the answer is expanded.
pub(super) fn latest(home: &Path, place: &Place, expanded: bool) -> Option<Moment> {
    exchanges(selected(home, place)?, &place.id, false, expanded)?.pop()
}

fn selected(home: &Path, place: &Place) -> Option<SqliteConn> {
    let home = home.canonicalize().ok()?;
    let source = place.opencode?;
    let folder = Path::new(&place.folder).canonicalize().ok();
    let actual = folder
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or(&place.folder);
    let mut found = None;
    for local in [true, false] {
        if (local && source == Source::OpenRouter) || (!local && source == Source::Local) {
            continue;
        }
        let Some(path) = vapor::opencode_data(&home, local) else {
            continue;
        };
        let path = path.join("opencode/opencode.db");
        if !path.try_exists().ok()? {
            continue;
        }
        // Refuse aliases below the managed root, including links to a
        // profile that belongs to a different sign-in.
        if path.canonicalize().ok()? != path
            || private_file::owned_single_file(&path).ok()?.is_none()
        {
            return None;
        }
        let db = SqliteConn::open_read_only(&path).ok()?;
        db.set_busy_timeout(Duration::ZERO).ok()?;
        db.exec_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN")
            .ok()?;
        let rows = db.query(
            "SELECT 1 FROM session_v2 WHERE id=?1 AND directory IN (?2,?3) AND parent_id IS NULL AND revert IS NULL LIMIT 1",
            &[place.id.as_str().into(), place.folder.as_str().into(), actual.into()],
        ).ok()?;
        if rows.is_empty() {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(db);
    }
    found
}

// Read the last request and result even when hundreds of tool calls stand
// between them. The preceding message must be an assistant reply from this
// turn. A second idle event cannot relabel an earlier, interrupted answer.
const EVENTS: &str = "
    SELECT e.type, e.time_created, e.data, a.id, a.time_created, a.data
    FROM session_message e
    LEFT JOIN session_message a
        ON e.type='idle' AND a.session_id=?1 AND a.type='assistant' AND a.seq=(
            SELECT seq FROM session_message
            WHERE session_id=?1 AND seq<e.seq AND type IN ('assistant','user','idle')
            ORDER BY seq DESC LIMIT 1)
    WHERE e.session_id=?1 AND e.type IN ('user','idle')
    ORDER BY e.seq DESC LIMIT ?2";

fn exchanges(db: SqliteConn, id: &str, history: bool, detail: bool) -> Option<Vec<Moment>> {
    let db = db.into_companion_connection();
    let mut events = db.prepare(EVENTS).ok()?;
    let mut parts = db
        .prepare(
            "SELECT data FROM session_part WHERE session_id=?1 AND message_id=?2 AND type='text'
         ORDER BY ordinal LIMIT 65",
        )
        .ok()?;
    let mut rows = events.query((id, MOMENTS as i64)).ok()?;
    let mut words = Vec::new();
    let mut remaining: usize = 8 << 20;
    while let Some(row) = rows.next().ok()? {
        let mut json = |data: &str| {
            if data.len() > remaining {
                remaining = 0;
                return None;
            }
            remaining -= data.len();
            serde_json::from_str::<serde_json::Value>(data).ok()
        };
        let field = |column: usize| row.get_ref(column).ok()?.as_str().ok();
        let data = field(2).and_then(&mut json);
        let at = |column: usize| {
            Secs::try_from(row.get::<_, i64>(column).ok()?)
                .ok()
                .map(|millis| millis / 1000)
        };
        if field(0) == Some("user") {
            // A damaged request separates turns too. Keep newer results,
            // but never attribute an older success to this request.
            let text = data.as_ref().and_then(|d| d["text"].as_str());
            let Some((at, text)) = at(1).zip(text.filter(|t| !t.trim().is_empty())) else {
                break;
            };
            words.push((at, MomentKind::Asked, text.to_owned()));
            // Rows and previews need only the current turn. History opens
            // the selected session with the full window.
            if !history {
                break;
            }
            continue;
        }
        let status = match data.as_ref().and_then(|d| d["outcome"].as_str()) {
            Some("interrupted") => "OpenCode was interrupted before it finished.",
            Some("failed") => {
                "OpenCode failed to finish this turn. Open the pane in Rex for details."
            }
            Some("succeeded") => "",
            _ => continue,
        };
        if !status.is_empty() {
            if let Some(at) = at(1) {
                words.push((at, MomentKind::Update, status.to_owned()));
            }
            continue;
        }
        let Some(answer) = field(5).and_then(&mut json) else {
            continue;
        };
        if answer["finish"] != "stop" {
            continue;
        }
        let (Some(message), Some(at)) = (field(3), at(4)) else {
            continue;
        };
        let mut text = String::new();
        let mut blocks = parts.query([id, message]).ok()?;
        let mut count = 0;
        while let Some(block) = blocks.next().ok()? {
            count += 1;
            let part = block.get_ref(0).ok()?.as_str().ok().and_then(&mut json);
            let Some(part) = part.filter(|p| p["type"] == "text" && p["text"].is_string()) else {
                text.clear();
                break;
            };
            text.push_str(part["text"].as_str()?);
        }
        if count <= 64 && !text.is_empty() {
            words.push((at, MomentKind::Said, text));
        }
    }
    Some(vapor_providers::recent::opencode(
        words.into_iter().rev(),
        detail,
    ))
}
