// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read a successful turn's identifier and finish time for one authorized local wrapper.
use super::{binding, unavailable};
use crate::{state::DaemonState, trail::revisions::pipe};
use axum::{
    Json,
    http::header,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use vapor_proto::chapters::ChapterQuery;
use vapor_search::SearchIndex;
use vapor_store::ChapterBinding;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    exchange_id: String,
    ended_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultBody {
    // A supported reader explicitly says null when it found no success.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    latest_completed: Option<Receipt>,
}

pub(super) fn parse(data: &[u8], now_ms: u64) -> Option<Option<Receipt>> {
    let reply: ResultBody = serde_json::from_slice(data).ok()?;
    if let Some(r) = &reply.latest_completed {
        let id = r.exchange_id.strip_prefix("e_")?;
        if id.len() != 24
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || r.ended_at_ms == 0
            || r.ended_at_ms > now_ms
        {
            return None;
        }
    }
    Some(reply.latest_completed)
}

async fn permitted(path: &Path, host: &str, sid: &str) -> Result<bool, ()> {
    let (path, host, sid) = (path.to_owned(), host.to_owned(), sid.to_owned());
    crate::blocking::run(move || {
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return match std::fs::symlink_metadata(path.parent().ok_or(())?) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
                    Ok(dir)
                        if dir.is_dir()
                            && vapor_os::private_file::is_private(&dir) == Some(true) =>
                    {
                        Ok(true)
                    }
                    _ => Err(()),
                };
            }
            Err(_) => return Err(()),
            Ok(_) => (),
        }
        SearchIndex::open_history(&path, false)
            .and_then(|db| db.history_session_has_exclusions(&host, &sid))
            .map(|excluded| !excluded)
            .map_err(|_| ())
    })
    .await
    .map_err(|_| ())?
}

pub(super) async fn read(
    state: &DaemonState,
    query: ChapterQuery,
    selected: &(ChapterBinding, String),
    path: PathBuf,
) -> Response {
    let sid = &selected.1;
    match permitted(&path, &query.host_id, sid).await {
        Ok(true) => (),
        Ok(false) => return unavailable("withheld"),
        Err(()) => return unavailable("host_unavailable"),
    }
    let Some(bin) = crate::trail::executable() else {
        return unavailable("reader_unavailable");
    };
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["chapters", "--from-session", sid, "--completion-only"]);
    let Some(bytes) = pipe(cmd, None, 1024).await else {
        return unavailable("source_unavailable");
    };
    let Some(now_ms) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
    else {
        return unavailable("host_unavailable");
    };
    let Some(receipt) = parse(&bytes, now_ms) else {
        return unavailable("source_unavailable");
    };
    if !matches!(binding(state,&query).await, Ok(Some(ref now)) if now==selected) {
        return unavailable("scope_changed");
    }
    match permitted(&path, &query.host_id, sid).await {
        Ok(true) => (),
        Ok(false) => return unavailable("withheld"),
        Err(()) => return unavailable("host_unavailable"),
    }
    ([(header::CACHE_CONTROL,"no-store")], Json(json!({"state":"ready","host_id":query.host_id,
        "task_id":query.task_id,"session_id":selected.0.wrapper,"trail_session_id":sid,"latest_completed":receipt}))).into_response()
}
