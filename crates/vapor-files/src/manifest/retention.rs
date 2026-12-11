// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

const DAY: i64 = 24 * 60 * 60;
const MASS_FILES: i64 = 200;
const MASS_BYTES: i64 = 1 << 30;

pub enum TrashBy<'a> {
    Person {
        actor: &'a str,
        host: &'a str,
    },
    Rule {
        name: &'a str,
        actor: &'a str,
        host: &'a str,
    },
}

impl<'a> TrashBy<'a> {
    fn checked(&self, db: &Connection) -> io::Result<(&'a str, &'a str, Option<&'a str>)> {
        let (actor, host, rule) = match *self {
            Self::Person { actor, host } => (actor, host, None),
            Self::Rule { name, actor, host } => {
                let enabled: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM file_retention_rule WHERE name=?1 AND enabled=1)",
                    [name],
                    |row| row.get(0),
                ).map_err(sql)?;
                if !enabled {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "retention rule is not registered and enabled",
                    ));
                }
                (actor, host, Some(name))
            }
        };
        label(actor)?;
        label(host)?;
        Ok((actor, host, rule))
    }
}

/// A design owning a retention rule supplies its visible setting and user-facing explanation.
pub fn register_rule(
    db: &Connection,
    name: &str,
    setting: &str,
    description: &str,
    enabled: bool,
) -> io::Result<()> {
    for value in [name, setting, description] {
        label(value)?;
    }
    db.execute(
        "INSERT INTO file_retention_rule(name,setting,description,enabled) VALUES(?1,?2,?3,?4)
        ON CONFLICT(name) DO UPDATE SET setting=excluded.setting, description=excluded.description",
        params![name, setting, description, enabled],
    )
    .map_err(sql)?;
    Ok(())
}

pub fn set_rule_enabled(db: &Connection, name: &str, enabled: bool) -> io::Result<()> {
    let changed = db
        .execute(
            "UPDATE file_retention_rule SET enabled=?1 WHERE name=?2",
            params![enabled, name],
        )
        .map_err(sql)?;
    if changed == 0 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "retention rule not found",
        ));
    }
    Ok(())
}

fn has_live_reference(db: &Connection, id: &FileId) -> io::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM file_holder WHERE file_id=?1 AND active=1)
        OR EXISTS(SELECT 1 FROM file_pin WHERE file_id=?1)",
        [id.as_str()],
        |r| r.get(0),
    )
    .map_err(sql)
}

fn add_trash(db: &Connection, id: &FileId, by: &TrashBy<'_>, at: i64) -> io::Result<TrashEntry> {
    if at < 0 {
        return Err(invalid("negative trash timestamp"));
    }
    let (actor, host, rule) = by.checked(db)?;
    let file = get(db, id)?.ok_or_else(absent)?;
    if let Some(trash) = file.trash {
        return Ok(trash);
    }
    if has_live_reference(db, id)? {
        return Err(conflict(
            "a live holder or device pin still needs this file",
        ));
    }
    db.execute(
        "INSERT INTO file_trash(file_id,at,actor,host,rule) VALUES(?1,?2,?3,?4,?5)",
        params![id.as_str(), at, actor, host, rule],
    )
    .map_err(sql)?;
    let cycle = db.last_insert_rowid();
    db.execute(
        "UPDATE file_manifest SET trash_cycle=?1 WHERE id=?2",
        params![cycle, id.as_str()],
    )
    .map_err(sql)?;
    update_mass_pause(db, at, cycle, actor, host)?;
    Ok(TrashEntry {
        cycle,
        at,
        actor: actor.to_owned(),
        host: host.to_owned(),
        rule: rule.map(str::to_owned),
        noticed_at: None,
    })
}

// spec[impl files.delete.person-or-rule]
pub fn trash(
    db: &mut Connection,
    id: &FileId,
    by: TrashBy<'_>,
    now: i64,
) -> io::Result<TrashEntry> {
    trash_with(db, id, by, now, |_| Ok(()))
}

/// Recheck a request's authenticated owner in the same write transaction as the
/// reversible trash entry, live-reference check and captured mass-deletion batch.
pub fn trash_with(
    db: &mut Connection,
    id: &FileId,
    by: TrashBy<'_>,
    now: i64,
    authorized: impl FnOnce(&Connection) -> io::Result<()>,
) -> io::Result<TrashEntry> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    authorized(&tx)?;
    let row = add_trash(&tx, id, &by, now)?;
    tx.commit().map_err(sql)?;
    Ok(row)
}

/// Moving a specific holder to trash leaves independently held files live. Each
/// holder version remains restorable without guessing which files it referenced.
pub fn trash_holder(
    db: &mut Connection,
    id: &FileId,
    holder: &str,
    by: TrashBy<'_>,
    now: i64,
) -> io::Result<()> {
    if now < 0 {
        return Err(invalid("negative trash timestamp"));
    }
    label(holder)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    by.checked(&tx)?;
    require_file(&tx, id)?;
    let n = tx
        .execute(
            "UPDATE file_holder SET active=0 WHERE file_id=?1 AND holder=?2",
            params![id.as_str(), holder],
        )
        .map_err(sql)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "file holder not found",
        ));
    }
    if !has_live_reference(&tx, id)? {
        add_trash(&tx, id, &by, now)?;
    }
    tx.commit().map_err(sql)
}

// spec[impl files.delete.mass-pause]
fn update_mass_pause(
    db: &Connection,
    at: i64,
    cycle: i64,
    actor: &str,
    host: &str,
) -> io::Result<()> {
    let (confirmed, paused): (i64, Option<i64>) = db
        .query_row(
            "SELECT confirmed_through,paused_through FROM file_purge_pause WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    // Count distinct files in a rolling day, including earlier cycles already restored.
    // A local clock moving backward cannot erase a recent deletion from the count.
    let since = at.saturating_sub(DAY);
    let (count,total):(i64,i64)=db.query_row("SELECT COUNT(*),COALESCE(SUM(f.bytes),0)
        FROM file_manifest f JOIN (SELECT DISTINCT file_id FROM file_trash WHERE cycle>?1 AND at>?2) t ON t.file_id=f.id",
        params![confirmed,since],|r|Ok((r.get(0)?,r.get(1)?))).map_err(sql)?;
    if paused.is_none() && count < MASS_FILES && total < MASS_BYTES {
        return Ok(());
    }
    // Keep the entire captured batch until the person confirms it or restores it.
    db.execute(
        "INSERT INTO file_pause_member(file_id,cycle)
        SELECT f.id,f.trash_cycle FROM file_manifest f JOIN file_trash t ON t.cycle=f.trash_cycle
        WHERE t.cycle>?1 AND t.at>?2 AND f.purged_at IS NULL
        ON CONFLICT(file_id) DO UPDATE SET cycle=excluded.cycle",
        params![confirmed, since],
    )
    .map_err(sql)?;
    db.execute(
        "UPDATE file_purge_pause SET paused_through=?1,actor=?2,host=?3 WHERE singleton=1",
        params![cycle, actor, host],
    )
    .map_err(sql)?;
    refresh_pause_totals(db)
}

/// The rolling-day totals trigger a pause. A confirmation covers every outstanding
/// member, including earlier days, until that exact batch is confirmed or restored.
fn refresh_pause_totals(db: &Connection) -> io::Result<()> {
    db.execute(
        "UPDATE file_purge_pause SET (files,bytes)=(
            SELECT COUNT(*),COALESCE(SUM(f.bytes),0) FROM file_pause_member p
            JOIN file_manifest f ON f.id=p.file_id
        ) WHERE singleton=1",
        [],
    )
    .map_err(sql)?;
    Ok(())
}

pub(super) fn restore_cycle(db: &Connection, id: &FileId) -> io::Result<()> {
    let exists = db
        .execute(
            "UPDATE file_manifest SET trash_cycle=NULL WHERE id=?1 AND purged_at IS NULL",
            [id.as_str()],
        )
        .map_err(sql)?;
    if exists == 0 {
        return Err(absent());
    }
    let restored = db
        .execute(
            "DELETE FROM file_pause_member WHERE file_id=?1",
            [id.as_str()],
        )
        .map_err(sql)?;
    if restored != 0 {
        refresh_pause_totals(db)?;
        db.execute(
            "UPDATE file_purge_pause SET confirmed_through=paused_through,paused_through=NULL,
            files=0,bytes=0,actor=NULL,host=NULL WHERE singleton=1 AND paused_through IS NOT NULL
            AND NOT EXISTS(SELECT 1 FROM file_pause_member)",
            [],
        )
        .map_err(sql)?;
    }
    Ok(())
}

pub fn restore(db: &mut Connection, id: &FileId) -> io::Result<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    restore_cycle(&tx, id)?;
    tx.commit().map_err(sql)
}

pub fn restore_holder(db: &mut Connection, id: &FileId, holder: &str) -> io::Result<()> {
    label(holder)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    require_file(&tx, id)?;
    let n = tx
        .execute(
            "UPDATE file_holder SET active=1 WHERE file_id=?1 AND holder=?2",
            params![id.as_str(), holder],
        )
        .map_err(sql)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "file holder not found",
        ));
    }
    restore_cycle(&tx, id)?;
    tx.commit().map_err(sql)
}

#[derive(Debug, Clone, Serialize)]
pub struct PurgePause {
    pub through_cycle: i64,
    pub files: u64,
    pub bytes: u64,
    pub actor: String,
    pub host: String,
}

fn pause(db: &Connection) -> io::Result<Option<PurgePause>> {
    db.query_row("SELECT paused_through,files,bytes,actor,host FROM file_purge_pause WHERE singleton=1 AND paused_through IS NOT NULL",[],
        |r| Ok(PurgePause {
            through_cycle: r.get(0)?,
            files: unsigned(r, 1)?,
            bytes: unsigned(r, 2)?,
            actor: r.get(3)?,
            host: r.get(4)?,
        })).optional().map_err(sql)
}

/// Call only for an explicit app confirmation. A stale confirmation covers no later deletion.
pub fn confirm_pause(db: &mut Connection, through_cycle: i64) -> io::Result<bool> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let updated = tx
        .execute(
            "UPDATE file_purge_pause SET confirmed_through=paused_through,paused_through=NULL,
        files=0,bytes=0,actor=NULL,host=NULL WHERE singleton=1 AND paused_through=?1",
            [through_cycle],
        )
        .map_err(sql)?;
    if updated != 0 {
        tx.execute("DELETE FROM file_pause_member", [])
            .map_err(sql)?;
    }
    tx.commit().map_err(sql)?;
    Ok(updated != 0)
}

#[derive(Debug, Serialize)]
pub struct PurgeNotice {
    pub key: String,
    pub title: String,
    pub body: String,
}

impl PurgeNotice {
    /// The caller shows this exact entry in a durable local notification. A newer trip
    /// through the trash always creates another key.
    pub fn for_file(file: &FileMeta) -> Option<Self> {
        Self::for_attempt(file, 0)
    }

    /// A conflicting, unverifiable receipt gets a new report for the same cycle.
    pub fn for_attempt(file: &FileMeta, attempt: u32) -> Option<Self> {
        let trash = file.trash.as_ref()?;
        let mut key = format!("files.purge.{}.{}", file.id, trash.cycle);
        if attempt != 0 {
            key.push_str(&format!("/replacement/{attempt}"));
        }
        Some(Self {
            key,
            title: "File scheduled for removal".into(),
            body: format!(
                "{} ({}) is in the trash. It can be removed after 30 days in the trash and 7 days after this notice.",
                file.name, file.id
            ),
        })
    }
}

/// Capture the actual stored notification version, not the API caller's timestamp.
/// An old notice for the same file can never authorize a later trash cycle.
pub fn record_notice(
    db: &mut Connection,
    id: &FileId,
    expected_cycle: i64,
    notification_id: &str,
) -> io::Result<bool> {
    record_notice_attempt(db, id, expected_cycle, notification_id, 0)
}

pub fn record_notice_attempt(
    db: &mut Connection,
    id: &FileId,
    expected_cycle: i64,
    notification_id: &str,
    attempt: u32,
) -> io::Result<bool> {
    label(notification_id)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let file = get(&tx, id)?.ok_or_else(absent)?;
    let Some(trash) = &file.trash else {
        return Ok(false);
    };
    if trash.cycle != expected_cycle {
        return Ok(false);
    }
    let notice = PurgeNotice::for_attempt(&file, attempt).expect("trash was checked");
    let updated: Option<i64> = tx
        .query_row(
            "SELECT updated FROM notifications WHERE id=?1 AND key=?2 AND
        kind='report' AND origin='detected' AND signal='files.purge.notice'
         AND session IS NULL AND mission IS NULL AND title=?3 AND body=?4",
            params![notification_id, notice.key, notice.title, notice.body],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    let Some(updated) = updated else {
        return Ok(false);
    };
    if updated < 0 || updated / 1000 < trash.at {
        return Ok(false);
    }
    // Round up, so a fractional second cannot make the seven-day wait shorter.
    let shown = updated / 1000 + i64::from(updated % 1000 != 0);
    tx.execute(
        "UPDATE file_trash SET notice_id=?1,noticed_at=?2 WHERE cycle=?3 AND noticed_at IS NULL",
        params![notification_id, shown, expected_cycle],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(true)
}

/// A local logical tombstone. This function never removes object bytes and never
/// produces a signed cross-device deletion. The caller must name the exact cycle.
// spec[impl files.delete.through-trash]
pub fn purge_due(db: &mut Connection, id: &FileId, cycle: i64, now: i64) -> io::Result<bool> {
    if now < 0 {
        return Err(invalid("negative purge timestamp"));
    }
    let n=db.execute("UPDATE file_manifest SET purged_at=?1 WHERE id=?2 AND trash_cycle=?3 AND purged_at IS NULL
        AND EXISTS(SELECT 1 FROM file_trash t WHERE t.cycle=?3 AND t.file_id=?2 AND t.at<=?4 AND t.noticed_at<=?5)
        AND NOT EXISTS(SELECT 1 FROM file_purge_pause WHERE paused_through IS NOT NULL)
        AND NOT EXISTS(SELECT 1 FROM file_holder WHERE file_id=?2 AND active=1)
        AND NOT EXISTS(SELECT 1 FROM file_pin WHERE file_id=?2)",params![now,id.as_str(),cycle,now-30*DAY,now-7*DAY]).map_err(sql)?;
    Ok(n != 0)
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub name: String,
    pub files: u64,
    pub bytes: u64,
}
#[derive(Debug, Serialize)]
pub struct FileStatus {
    pub files: u64,
    pub bytes_local: u64,
    pub trashed: u64,
    pub bytes_in_trash: u64,
    pub by_device: Vec<Usage>,
    pub by_actor: Vec<Usage>,
    pub purge_pause: Option<PurgePause>,
}

pub fn status(db: &Connection) -> io::Result<FileStatus> {
    let tx = db.unchecked_transaction().map_err(sql)?;
    // A successful logical purge retains its bytes here. Key aliases share the
    // same object, so local storage counts one retained payload per digest.
    let (files, bytes_local, trashed, bytes_in_trash) = tx
        .query_row(
            "SELECT COUNT(*),
        (SELECT COALESCE(SUM(size),0) FROM (
            SELECT MAX(bytes) AS size FROM file_manifest GROUP BY json_extract(metadata,'$.sha256')
        )), COUNT(trash_cycle),COALESCE(SUM(CASE WHEN trash_cycle IS NOT NULL THEN bytes ELSE 0 END),0)
        FROM file_manifest WHERE purged_at IS NULL",
            [],
            |r| {
                Ok((
                    unsigned(r, 0)?,
                    unsigned(r, 1)?,
                    unsigned(r, 2)?,
                    unsigned(r, 3)?,
                ))
            },
        )
        .map_err(sql)?;
    let usage = |path: &str| -> io::Result<Vec<Usage>> {
        let mut stmt = tx
            .prepare(
                "SELECT json_extract(metadata,?1),COUNT(*),SUM(bytes) FROM file_manifest
            WHERE purged_at IS NULL GROUP BY 1 ORDER BY 1",
            )
            .map_err(sql)?;
        stmt.query_map([path], |r| {
            Ok(Usage {
                name: r.get(0)?,
                files: unsigned(r, 1)?,
                bytes: unsigned(r, 2)?,
            })
        })
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)
    };
    let result = FileStatus {
        files,
        bytes_local,
        trashed,
        bytes_in_trash,
        by_device: usage("$.origin")?,
        by_actor: usage("$.made_by")?,
        purge_pause: pause(&tx)?,
    };
    tx.commit().map_err(sql)?;
    Ok(result)
}
