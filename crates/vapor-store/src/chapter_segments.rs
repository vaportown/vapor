// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session can go on in another native conversation, for example after a switch of its
//! login. This keeps which conversations it had before, so that the screen can show the
//! chapters of all of them. It keeps only their ids.

use crate::{SqliteConn, VaporStore, get_task_locked, history::chapter_binding_from};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::{RESUME_FACET, TaskRecord, chapters::valid_trail_id};

/// How many earlier conversations a session keeps. Each has chapters of its own, and somebody
/// who changes the login at every limit adds several in a day. A receipt has room for about 40.
const LIMIT: usize = 32;

const TABLE: &str = "CREATE TABLE IF NOT EXISTS _vapor_chapter_sources(
    host TEXT NOT NULL, task TEXT NOT NULL, receipt TEXT NOT NULL,
    PRIMARY KEY(host,task)) WITHOUT ROWID";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    scope: String,
    process: String,
    account: String,
    native: String,
    trail: String,
    earlier: Vec<String>,
    after: u64,
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Exclude display changes like a rename. Include the original instruction,
// project, wrapper and workflow, even when two sessions have the same title.
// Receipts on disk hold this digest, so its input keeps its shape.
fn scope(task: &TaskRecord) -> Result<String, String> {
    // note_conversation replaces the resume target on a verified copy.
    // Its native ID and account are independently checked on both sides.
    let mut resume = task.facets.get(RESUME_FACET).cloned();
    if let Some(fields) = resume.as_mut().and_then(Value::as_object_mut) {
        fields.remove("id");
        fields.remove("account_id");
    }
    let visit = (
        &task.host_id,
        &task.id,
        &task.session_id,
        task.created_at_secs,
        task.origin,
        &task.cwd,
        &task.project,
        &task.prompt,
        task.facets.get("vapor.mission"),
        task.facets.get("vapor.workflow"),
        resume,
    );
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &visit).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", digest.finalize()))
}

fn identity(host: &str, task: &TaskRecord) -> Option<(String, String)> {
    if task.host_id.as_ref()?.0 != host || task.session_id.as_ref()?.0.is_empty() {
        return None;
    }
    let account = &task.account_id.as_ref()?.0;
    let native = task.facets.get(vapor_proto::NATIVE_SESSION_FACET)?;
    let id = native["id"].as_str()?;
    if !vapor_proto::is_conversation_id(id)
        || account.is_empty()
        || native["provider"] != task.provider.as_str()
        || native["account_id"] != *account
    {
        return None;
    }
    Some((digest(account), conversation(task, id)))
}

fn conversation(task: &TaskRecord, id: &str) -> String {
    digest(format!("{}:{id}", task.provider.as_str()))
}

fn receipt(db: &SqliteConn, host: &str, task: &str) -> Result<Option<Receipt>, String> {
    let rows = db.query_cached(
        "SELECT receipt FROM _vapor_chapter_sources
        WHERE host=?1 AND task=?2 AND length(CAST(receipt AS BLOB))<=2048",
        &[host.into(), task.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let r: Receipt = row.json(0).map_err(|_| "invalid local chapter receipt")?;
    Ok((valid_trail_id(&r.trail)
        && r.earlier.len() <= LIMIT
        && r.earlier
            .iter()
            .enumerate()
            .all(|(i, s)| valid_trail_id(s) && *s != r.trail && !r.earlier[..i].contains(s)))
    .then_some(r))
}

// Attach and adopt happen in the wrapper's own process. Its authenticated
// lifecycle report must also name this exact change between registrations.
fn moved(
    db: &SqliteConn,
    task: &TaskRecord,
    old: &Receipt,
    next: &Receipt,
) -> Result<bool, String> {
    let (Some(wrapper), Some(host), Some(account)) =
        (&task.session_id, &task.host_id, &task.account_id)
    else {
        return Ok(false);
    };
    let by = format!("report/{}/", wrapper.0);
    let reports = |kind: &str| -> Result<Vec<Value>, String> {
        let rows = db.query_cached(
            "SELECT id,source,trust,host,data FROM events
            WHERE session=?1 AND seq>?2 AND type=?3
            ORDER BY seq DESC LIMIT 2",
            &[task.id.as_str().into(), old.after.into(), kind.into()],
        )?;
        let data = rows.iter().map(|row| {
            let trusted = row.get_string(0).starts_with(&by)
                && row.get_string(1) == "daemon"
                && row.get_string(2) == "internal"
                && row.get_string(3) == host.0;
            if !trusted {
                return Ok(Value::Null);
            }
            let data: Value = row.json(4).map_err(|_| "invalid report")?;
            Ok(data)
        });
        data.collect()
    };
    if let [switch] = reports("session.switch.committed")?.as_slice()
        && switch["wrapper_session"] == wrapper.0
        && switch["to_provider"] == task.provider.as_str()
        && switch["to_harness"] == account.0
        && switch["from_harness"]
            .as_str()
            .is_some_and(|s| digest(s) == old.account)
    {
        return Ok(true);
    }
    // The client makes a copy of the conversation for another login. The wrapper
    // may find its ID only after it registered there with the original.
    let names = |id: &Value, native: &str| {
        id.as_str()
            .is_some_and(|id| conversation(task, id) == native)
    };
    Ok(reports("session.native.copied")?.iter().any(|copy| {
        copy["wrapper_session"] == wrapper.0
            && copy["harness"] == account.0
            && copy["outcome"] == "continued"
            && names(&copy["from_id"], &old.native)
            && names(&copy["to_id"], &next.native)
    }))
}

impl VaporStore {
    /// Called only for a local registration from the exact wrapper process.
    pub fn remember_chapter_source(
        &self,
        host: &str,
        task: &TaskRecord,
        birth: &str,
        sid: &str,
    ) -> Result<(), String> {
        let Some((account, native)) = identity(host, task) else {
            return Ok(());
        };
        let Some(pid) = task.pid.filter(|pid| *pid != 0) else {
            return Ok(());
        };
        if birth.is_empty()
            || !valid_trail_id(sid)
            || sid != format!("{}:{}", task.provider.as_str(), &native[..24])
        {
            return Ok(());
        }
        let guard = self.inner.lock().map_err(|_| "chapter store unavailable")?;
        let device = guard.clock.device_hex16();
        guard.conn.with_tx(|db| {
            let Some(current) = get_task_locked(db, &task.id)? else {
                return Ok(());
            };
            let selected_scope=scope(task)?;
            if current.pid!=Some(pid) || selected_scope!=scope(&current)?
                || !matches!(identity(host,&current),Some((ref a,ref n)) if a==&account && n==&native)
                || chapter_binding_from(db, device, host, &task.id)?.is_none() {
                return Ok(());
            }
            db.exec_batch(TABLE)?;
            let mut next = Receipt {
                scope:selected_scope,
                process: digest(format!("{pid}:{birth}")),
                account,
                native,
                trail: sid.into(),
                earlier: vec![],
                after: crate::events::head(db)?,
            };
            if let Some(old) = receipt(db, host, &task.id)? {
                let same_visit = old.scope == next.scope && old.process == next.process;
                if old.native == next.native {
                    if same_visit && old.account == next.account {
                        return Ok(());
                    }
                    // A closed session that opens again goes on with its conversation
                    // in a new process. Another login can go on with it too.
                    next.earlier = old.earlier;
                } else if same_visit && moved(db, task, &old, &next)? {
                    next.earlier = old.earlier;
                    next.earlier.push(old.trail);
                    // If the wrapper returns to A after B, the current A already
                    // contains its earlier chapters. Show each source just once.
                    next.earlier.retain(|t| t != sid);
                    if next.earlier.len() > LIMIT {
                        next.earlier.remove(0);
                    }
                }
            }
            let data = serde_json::to_string(&next).map_err(|e| e.to_string())?;
            db.execute_cached(
                "INSERT INTO _vapor_chapter_sources(host,task,receipt)
                VALUES(?1,?2,?3) ON CONFLICT(host,task) DO UPDATE SET receipt=excluded.receipt",
                &[host.into(), task.id.as_str().into(), data.as_str().into()],
            )?;
            Ok(())
        })
    }

    /// The caller supplies the current Trail ID derived from the live task.
    /// Earlier IDs never come from a title, a project, a path, or a client.
    pub fn earlier_chapter_sources(
        &self,
        host: &str,
        task: &str,
        wrapper: &str,
        sid: &str,
    ) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().map_err(|_| "chapter store unavailable")?;
        let db = &guard.conn;
        if db
            .query_cached(
                "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='_vapor_chapter_sources'",
                &[],
            )?
            .is_empty()
        {
            return Ok(vec![]);
        }
        let Some(stamp) = receipt(db, host, task)? else {
            return Ok(vec![]);
        };
        if stamp.trail != sid || stamp.earlier.is_empty() {
            return Ok(vec![]);
        }
        let Some(current) = get_task_locked(db, task)? else {
            return Ok(vec![]);
        };
        let Some((account, native)) = identity(host, &current) else {
            return Ok(vec![]);
        };
        if account != stamp.account
            || native != stamp.native
            || scope(&current)? != stamp.scope
            || current.session_id.as_ref().is_none_or(|id| id.0 != wrapper)
            || chapter_binding_from(db, guard.clock.device_hex16(), host, task)?.is_none()
        {
            return Ok(vec![]);
        }
        Ok(stamp.earlier)
    }
}

#[cfg(test)]
mod tests;
