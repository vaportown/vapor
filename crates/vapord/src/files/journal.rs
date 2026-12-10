// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use service::{Service, sql};
use vapor_events::{Append, Draft, Origin, Subject, Trust};
use vapor_files::{
    manifest::{AdmissionChange, AdmissionLimit, FileMeta},
    screening::Hold,
};
use vapor_notify::{Content, How, Kind, Need, Urgency};
use vapor_os::rusqlite::{Connection, params};

pub(super) fn admitted(
    db: &Connection,
    row: &FileMeta,
    change: AdmissionChange,
    hold: Option<Hold>,
) -> io::Result<()> {
    if change == AdmissionChange::Added {
        for (kind, data) in [
            (
                "file.added",
                json!({"id":row.id,"kind":row.kind,"bytes":row.bytes,"way":row.way}),
            ),
            ("file.available", json!({"id":row.id,"device":row.origin})),
        ] {
            db.execute(
                "INSERT INTO local_file_intent(kind,file_id,data) VALUES(?1,?2,?3)",
                params![kind, row.id.as_str(), data.to_string()],
            )
            .map_err(sql)?;
        }
    }
    if let Some(hold) = hold {
        let reason = serde_json::to_value(hold)?;
        let key = format!(
            "hold/{}/{}",
            row.id,
            reason
                .as_str()
                .ok_or_else(|| io::Error::other("unknown screening result"))?
        );
        db.execute(
            "INSERT INTO local_file_intent(once_key,kind,file_id,data)
             VALUES(?1,'screen-notice',?2,?3) ON CONFLICT(once_key) DO NOTHING",
            params![key, row.id.as_str(), json!({"reason":reason}).to_string()],
        )
        .map_err(sql)?;
    }
    Ok(())
}

pub(super) fn quota(
    db: &mut Connection,
    limit: AdmissionLimit,
    actor: &str,
    host: &str,
    now: i64,
) -> io::Result<()> {
    let scope = match limit {
        AdmissionLimit::Device => "device",
        AdmissionLimit::Actor => "actor",
    };
    let who = if scope == "actor" { actor } else { host };
    let tx = db.transaction().map_err(sql)?;
    let inserted = tx
        .execute(
            "INSERT INTO local_file_quota_notice(day,scope,subject) VALUES(?1,?2,?3)
         ON CONFLICT(day,scope,subject) DO NOTHING",
            params![now / 86400, scope, who],
        )
        .map_err(sql)?;
    if inserted != 0 {
        let id = tx.last_insert_rowid();
        for kind in ["files.quota.changed", "quota-notice"] {
            tx.execute(
                "INSERT INTO local_file_intent(kind,file_id,cycle,data) VALUES(?1,'storage',?2,?3)",
                params![
                    kind,
                    id,
                    json!({"state":"limited","scope":scope}).to_string()
                ],
            )
            .map_err(sql)?;
        }
    }
    tx.commit().map_err(sql)
}

fn renew_allowances(db: &mut Connection, day: i64) -> io::Result<()> {
    let tx = db.transaction().map_err(sql)?;
    let due = {
        let mut stmt=tx.prepare("SELECT id,scope FROM local_file_quota_notice WHERE day<?1 AND renewed=0 ORDER BY id LIMIT 64").map_err(sql)?;
        stmt.query_map([day], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?
    };
    for (id, scope) in due {
        for kind in ["files.quota.changed", "quota-cleared"] {
            tx.execute(
                "INSERT INTO local_file_intent(kind,file_id,cycle,data) VALUES(?1,'storage',?2,?3)",
                params![
                    kind,
                    id,
                    json!({"state":"available","scope":scope}).to_string()
                ],
            )
            .map_err(sql)?;
        }
        tx.execute(
            "UPDATE local_file_quota_notice SET renewed=1 WHERE id=?1",
            [id],
        )
        .map_err(sql)?;
    }
    tx.execute(
        "DELETE FROM local_file_quota_notice WHERE id IN
         (SELECT id FROM local_file_quota_notice WHERE renewed=1 AND day<?1 LIMIT 128)",
        [day - 30],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

struct Intent {
    seq: i64,
    kind: String,
    id: String,
    cycle: Option<i64>,
    data: Value,
}
impl Service {
    /// A bounded pass over recorded intents. Stable delivery IDs let another
    /// daemon or a retry finish work abandoned after durable delivery.
    pub(super) fn deliver(&mut self, state: &DaemonState) -> io::Result<()> {
        // One receiver per bound library preserves order between a notice and its
        // resolution even when multiple requests or daemons flush concurrently.
        let _delivery = self.delivery.lock()?;
        let now = DaemonState::now_secs() as i64;
        let pending = {
            let mut q=self.db.prepare(
                "SELECT seq,kind,file_id,cycle,data FROM local_file_intent i WHERE delivered=0 AND retry_at<=?1
                 AND NOT EXISTS(SELECT 1 FROM local_file_intent prior WHERE prior.file_id=i.file_id
                   AND prior.delivered=0 AND prior.retry_at>?1 AND prior.seq<i.seq)
                 ORDER BY seq LIMIT 64"
            ).map_err(sql)?;
            q.query_map([now], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?
        };
        let mut blocked = std::collections::HashSet::new();
        let mut failure = None;
        for (seq, kind, id, cycle, data) in pending {
            if blocked.contains(&id) {
                continue;
            }
            let result = serde_json::from_str(&data)
                .map_err(io::Error::from)
                .and_then(|data| {
                    let item = Intent {
                        seq,
                        kind,
                        id: id.clone(),
                        cycle,
                        data,
                    };
                    self.deliver_one(state, &item)
                });
            if let Err(e) = result {
                self.db
                    .execute(
                        "UPDATE local_file_intent SET retry_at=?2 WHERE seq=?1 AND delivered=0",
                        params![seq, now + 60],
                    )
                    .map_err(sql)?;
                blocked.insert(id);
                failure.get_or_insert(e);
                continue;
            }
            self.db
                .execute(
                    "UPDATE local_file_intent SET delivered=1 WHERE seq=?1 AND delivered=0",
                    [seq],
                )
                .map_err(sql)?;
        }
        state
            .event_log()
            .note_head(self.store.event_head().map_err(sql)?);
        if let Some(err) = failure {
            return Err(err);
        }
        Ok(())
    }

    fn deliver_one(&mut self, state: &DaemonState, i: &Intent) -> io::Result<()> {
        let now = crate::notifications_v2::now();
        let host = &state.host_id().0;
        let attempt = match i.data.get("attempt") {
            Some(value) if i.kind == "purge-notice" => {
                serde_json::from_value::<u32>(value.clone())?
            }
            _ => 0,
        };
        let deliver_id = if attempt == 0 {
            i.seq.to_string()
        } else {
            format!("{}-replacement-{attempt}", i.seq)
        };
        let receipt = format!("local-file/{deliver_id}");
        if let Some((family, spec)) = vapor_events::lookup(&i.kind) {
            if family.name != "files" {
                return Err(io::Error::other("unknown local file event"));
            }
            let subject = if i.id == "storage" {
                Subject::new("storage", host)
            } else {
                Subject::new("file", &i.id)
            }
            .map_err(sql)?;
            let mut refs = vapor_events::Refs::default();
            if i.kind == "file.trashed" {
                let actor: String = self
                    .db
                    .query_row(
                        "SELECT actor FROM file_trash WHERE file_id=?1 AND cycle=?2",
                        params![i.id, i.cycle],
                        |r| r.get(0),
                    )
                    .map_err(sql)?;
                refs.session = actor.strip_prefix("session/").map(str::to_owned);
            }
            let mut append = Append::built_in(
                Draft {
                    event_type: spec.name,
                    subject,
                    refs,
                    time: None,
                    data: i.data.clone(),
                },
                host,
                Origin::INTERNAL,
                now,
            )
            .map_err(sql)?;
            append.id = Some(receipt);
            append.check().map_err(sql)?;
            self.store.append_event(&append).map_err(sql)?;
            return Ok(());
        }
        if i.kind == "pause-cleared" || i.kind == "quota-cleared" {
            let key = if i.kind == "quota-cleared" {
                format!(
                    "files.quota/{}",
                    i.cycle
                        .ok_or_else(|| io::Error::other("missing quota receipt"))?
                )
            } else {
                "files.purge.paused".to_owned()
            };
            let Some(row) = self.store.unresolved_notification(&key).map_err(sql)? else {
                return Ok(());
            };
            let write = vapor_store::notifications::Write {
                host,
                request_id: Some(&receipt),
                writer: "local-files",
                trust: Trust::Internal,
                now,
            };
            self.store
                .notification_step(
                    write,
                    &row.id,
                    &vapor_store::notifications::Step::Resolve(vapor_notify::Reason::Cleared),
                )
                .map_err(sql)?
                .map_err(|_| io::Error::other("could not clear the pause notification"))?;
            return Ok(());
        }
        let (key, title, body, need, signal) = match i.kind.as_str() {
            "purge-notice" => {
                let id = FileId::try_from(i.id.clone())?;
                let Some(file) = manifest::get(&self.db, &id)? else {
                    return Ok(());
                };
                if !file
                    .trash
                    .as_ref()
                    .is_some_and(|t| Some(t.cycle) == i.cycle && t.noticed_at.is_none())
                {
                    return Ok(());
                }
                if file
                    .trash
                    .as_ref()
                    .is_some_and(|t| t.at > now.millis() as i64 / 1000)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "trash time is ahead of the local clock",
                    ));
                }
                let Some(notice) = manifest::PurgeNotice::for_attempt(&file, attempt) else {
                    return Ok(());
                };
                (
                    notice.key,
                    notice.title,
                    notice.body,
                    None,
                    "files.purge.notice",
                )
            }
            "screen-notice" => {
                let Some(file) = manifest::get(&self.db, &FileId::try_from(i.id.clone())?)? else {
                    return Ok(());
                };
                let reason = i.data["reason"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing screen reason"))?;
                (
                    format!("files.screen/{}", i.id),
                    "File stays on this device".into(),
                    format!(
                        "{} ({}) was held by the file screen ({reason}).",
                        file.name, i.id
                    ),
                    Some(Need::Review),
                    "files.screen",
                )
            }
            "pause-notice" => (
                "files.purge.paused".into(),
                "File removal is paused".into(),
                format!(
                    "{} files ({} bytes) are in the captured trash batch. The latest change was made by {} on {}. Review or restore these files.",
                    i.data["files"]
                        .as_u64()
                        .ok_or_else(|| io::Error::other("invalid pause count"))?,
                    i.data["bytes"]
                        .as_u64()
                        .ok_or_else(|| io::Error::other("invalid pause size"))?,
                    i.data["actor"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("invalid trash actor"))?,
                    i.data["host"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("invalid trash host"))?,
                ),
                Some(Need::Review),
                "files.purge.paused",
            ),
            "quota-notice" => (
                format!(
                    "files.quota/{}",
                    i.cycle
                        .ok_or_else(|| io::Error::other("missing quota receipt"))?
                ),
                "File admission limit reached".into(),
                "The daily file allowance was reached. Retry when the allowance renews.".into(),
                Some(Need::Limit),
                "files.quota.changed",
            ),
            _ => return Err(io::Error::other("unknown file intent")),
        };
        let content = Content {
            kind: if need.is_some() {
                Kind::NeedsYou
            } else {
                Kind::Report
            },
            need,
            origin: vapor_notify::Origin {
                how: How::Detected,
                signal: signal.into(),
            },
            urgency: if need.is_some() {
                Urgency::Active
            } else {
                Urgency::Passive
            },
            title,
            body: Some(body),
            detail: None,
            request: None,
            group: None,
            refs: Default::default(),
        };
        let write = vapor_store::notifications::Write {
            host,
            request_id: Some(&receipt),
            writer: "local-files",
            trust: Trust::Internal,
            now,
        };
        let new_id = format!("local-file-{deliver_id}");
        let answer = self
            .store
            .open_notification(write, &new_id, &key, content)
            .map_err(sql)?
            .map_err(|_| io::Error::other("notification was refused"))?;
        if i.kind == "purge-notice" {
            let id = answer["notification"]["id"]
                .as_str()
                .ok_or_else(|| io::Error::other("missing notification id"))?;
            let file = FileId::try_from(i.id.clone())?;
            let cycle = i
                .cycle
                .ok_or_else(|| io::Error::other("missing trash cycle"))?;
            if !manifest::record_notice_attempt(&mut self.db, &file, cycle, id, attempt)? {
                // A restore or later trash has superseded the intent. Only a still-current
                // unnotified cycle needs a fresh key and request receipt on the next pass.
                let next = attempt
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("notice retries exhausted"))?;
                let current = self.db.execute(
                    "UPDATE local_file_intent SET data=json_set(data,'$.attempt',?2) WHERE seq=?1
                     AND EXISTS(SELECT 1 FROM file_manifest f JOIN file_trash t ON f.trash_cycle=t.cycle
                       WHERE f.id=?3 AND t.cycle=?4 AND t.noticed_at IS NULL AND f.purged_at IS NULL)",
                    params![i.seq, i64::from(next),file.as_str(),cycle],
                ).map_err(sql)?;
                if current != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "new purge notice scheduled",
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn maintenance(state: &DaemonState) -> io::Result<()> {
    let Some(path) = state.database_path() else {
        return Ok(());
    };
    // Files are opt-in. Startup does not initialize an unclaimed library.
    if !path
        .with_file_name("files")
        .join("library-id")
        .try_exists()?
    {
        return Ok(());
    }
    let mut s = Service::open(state)?;
    let first_delivery = s.deliver(state);
    let now = DaemonState::now_secs() as i64;
    renew_allowances(&mut s.db, now / 86400)?;
    let due: bool =
        s.db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM local_file_audit WHERE scanned_at>?1)",
            [now - 86400],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if due {
        s.library.audit(&s.db)?;
        let data = path
            .parent()
            .ok_or_else(|| io::Error::other("missing file root"))?;
        let files = vapor_os::object_dir::ObjectDir::open(data, "files")?;
        let unknown = files.existing_child("unknown".as_ref())?.0.entries()?.len() as i64;
        s.db.execute(
            "INSERT INTO local_file_audit VALUES(1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET
             scanned_at=excluded.scanned_at,unknown_entries=excluded.unknown_entries",
            params![now, unknown],
        )
        .map_err(sql)?;
    }
    let candidates = {
        let mut q=s.db.prepare("SELECT f.id,t.cycle FROM file_trash t JOIN file_manifest f ON f.trash_cycle=t.cycle
            WHERE f.purged_at IS NULL AND t.at<=?1 AND t.noticed_at<=?2
            AND NOT EXISTS(SELECT 1 FROM file_purge_pause WHERE paused_through IS NOT NULL)
            ORDER BY t.cycle LIMIT 64").map_err(sql)?;
        q.query_map(params![now - 30 * 86400, now - 7 * 86400], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?
    };
    for (id, cycle) in candidates {
        manifest::purge_due(&mut s.db, &FileId::try_from(id)?, cycle, now)?;
    }
    s.deliver(state)?;
    first_delivery
}
