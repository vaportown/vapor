// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A namespace is the unit of concurrent editing. Only its opaque entity key and JSON value
//! enter sync; provider account records, repository paths and immutable Forum posts stay separate.
use super::*;
use serde_json::json;

pub type FacetBag = BTreeMap<String, Value>;
type EntityBags = BTreeMap<String, FacetBag>;

/// Projects under the home directory use its relative suffix, so equivalent checkouts on
/// different machines share an ID. An external directory keeps its distinct identity locally.
pub fn project_id(path: &Path, home: &Path) -> String {
    let (domain, identity) = match path.strip_prefix(home) {
        Ok(relative) => (b"home:".as_slice(), relative),
        Err(_) => (b"path:".as_slice(), path),
    };
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update(identity.as_os_str().as_encoded_bytes());
    hex_encode(&digest.finalize())
}

fn private_text(s: &str) -> bool {
    s.contains("file://")
        || s.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '=' | '(' | ')' | '[' | ']' | '"' | '\'' | '{' | '}' | ','
                )
        })
        .any(|word| {
            word.starts_with('/')
                || word.starts_with('\\')
                || word.starts_with("~/")
                || word.as_bytes().get(1) == Some(&b':')
                    && matches!(word.as_bytes().get(2), Some(b'/' | b'\\'))
        })
}

fn private_value(value: &Value) -> bool {
    match value {
        Value::String(s) => private_text(s),
        Value::Array(a) => a.iter().any(private_value),
        Value::Object(o) => o.iter().any(|(k, v)| {
            private_text(k)
                || scrub_text_secrets(k).1 != 0
                || matches!(
                    k.to_ascii_lowercase().replace(['_', '-'], "").as_str(),
                    "config"
                        | "configuration"
                        | "credentials"
                        | "credential"
                        | "auth"
                        | "token"
                        | "cwd"
                        | "projectpath"
                        | "vaporblob"
                )
                || private_value(v)
        }),
        _ => false,
    }
}

pub(super) const MAX_VALUE_BYTES: usize = 64 * 1024;

pub fn validate_value(value: &Value) -> Result<(), String> {
    if value.to_string().len() > MAX_VALUE_BYTES
        || private_value(value)
        || scrub_secrets(&mut value.clone()) != 0
    {
        return Err("Invalid facet value".into());
    }
    Ok(())
}

pub fn validate_key(kind: &str, id: &str, ns: &str) -> Result<(), String> {
    let valid_id = !id.is_empty()
        && id.len() <= 192
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:@+".contains(&c));
    let valid_ns = !ns.is_empty()
        && ns.len() <= 96
        && !ns.starts_with('/')
        && !ns.ends_with('/')
        && ns.split('/').all(|s| {
            !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.:@".contains(&c))
        });
    if !matches!(kind, "account" | "project" | "forum_post" | "session")
        || !valid_id
        || !valid_ns
        || scrub_text_secrets(id).1 != 0
        || scrub_text_secrets(ns).1 != 0
        || kind == "project"
            && !(id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    {
        return Err("Invalid facet key".into());
    }
    Ok(())
}

pub(super) fn read_many<'a>(
    conn: &SqliteConn,
    kind: &str,
    ids: impl Iterator<Item = &'a String>,
) -> Result<EntityBags, String> {
    let ids: Vec<_> = ids.collect();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows=conn.query("SELECT entity_id,namespace,value_json FROM core_record_facets
        WHERE kind=?1 AND entity_id IN (SELECT value FROM json_each(?2)) AND value_json IS NOT NULL",
        &[SqlVal::from(kind), SqlVal::from(json!(ids).to_string())])?;
    let mut bags = EntityBags::new();
    for row in rows {
        let value = row
            .json(2)
            .map_err(|e| format!("invalid stored facet: {e}"))?;
        bags.entry(row.get_string(0))
            .or_default()
            .insert(row.get_string(1), value);
    }
    Ok(bags)
}

impl VaporStore {
    pub fn record_facets<'a>(
        &self,
        kind: &str,
        ids: impl Iterator<Item = &'a String>,
    ) -> Result<EntityBags, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        read_many(&guard.conn, kind, ids)
    }
    pub fn record_facet(
        &self,
        kind: &str,
        id: &str,
        namespace: &str,
    ) -> Result<Option<Value>, String> {
        validate_key(kind, id, namespace)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.query("SELECT value_json FROM core_record_facets WHERE kind=?1 AND entity_id=?2 AND namespace=?3 AND value_json IS NOT NULL",
            &[kind.into(),id.into(),namespace.into()])?.first().map(|row|row.json(0).map_err(|e|e.to_string())).transpose()
    }

    /// Atomically replaces one namespace value. JSON null removes that entry; the delete clock
    /// remains durable so a delayed earlier write cannot resurrect it after reconnect.
    pub fn patch_record_facet(
        &self,
        kind: &str,
        id: &str,
        ns: &str,
        value: &Value,
        now_ms: u64,
    ) -> Result<(), String> {
        validate_key(kind, id, ns)?;
        validate_value(value)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let stamp = guard.stamp(now_ms)?;
            put(conn, kind, id, ns, value, &stamp)
        })
    }

    /// Whether session facets travel as `session` rows: the `sync.session_facets` setting,
    /// which is on by default once [`Self::session_facets_dry_run`] has run on this device.
    pub fn session_facets_enabled(&self) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        session_rows_on(&guard.conn)
    }

    /// Sets `sync.session_facets` (`Some(true)` on, `Some(false)` off), or returns it to
    /// its default (`None`). Off: no ingestion and no rebuild; the bag merges as one column.
    /// Turning it on, or back to its default, runs the dry run again.
    pub fn set_session_facets(&self, on: Option<bool>) -> Result<(), String> {
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            set_session_facets_locked(&guard.conn, on)?;
        }
        if on != Some(false) {
            self.session_facets_dry_run()?;
        }
        Ok(())
    }

    /// The local dry run that precedes session rows: what every stored bag would give,
    /// refused namespaces by name only. Writes nothing but its own report, which also
    /// turns the setting's default on. Vapor runs it at each start, so its counts follow
    /// a downgrade and upgrade, and when the setting is turned on.
    pub fn session_facets_dry_run(&self) -> Result<SessionFacetsReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        dry_run_locked(&guard.conn)
    }
}

fn set_session_facets_locked(conn: &SqliteConn, on: Option<bool>) -> Result<(), String> {
    match on {
        Some(on) => conn.execute(
            "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES(?1,?2)",
            &[
                SESSION_FACETS_KEY.into(),
                if on { "on" } else { "off" }.into(),
            ],
        )?,
        None => conn.execute(
            "DELETE FROM _vapor_meta WHERE key=?1",
            &[SESSION_FACETS_KEY.into()],
        )?,
    };
    Ok(())
}

fn dry_run_locked(conn: &SqliteConn) -> Result<SessionFacetsReport, String> {
    let mut report = SessionFacetsReport::default();
    let tasks = conn.query(
        "SELECT id, record_json FROM core_tasks WHERE deleted = 0",
        &[],
    )?;
    let rows = conn.query(
        "SELECT entity_id, namespace FROM core_record_facets
             WHERE kind='session' AND value_json IS NOT NULL",
        &[],
    )?;
    let mut live: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows {
        live.entry(row.get_string(0))
            .or_default()
            .insert(row.get_string(1));
    }
    report.rows_present = live.values().map(BTreeSet::len).sum();
    for task in tasks {
        let id = task.get_string(0);
        let bag = task
            .json::<Value>(1)
            .ok()
            .and_then(|record| record.get("facets").and_then(Value::as_object).cloned())
            .unwrap_or_default();
        if !bag.is_empty() {
            report.bags += 1;
        }
        for (ns, value) in &bag {
            report.namespaces += 1;
            if row_value(&id, ns, value) {
                report.would_become_rows += 1;
            } else {
                *report.refused.entry(ns.clone()).or_default() += 1;
            }
        }
        for ns in live.get(&id).into_iter().flatten() {
            if !bag.contains_key(ns) {
                *report.rows_missing_from_bag.entry(ns.clone()).or_default() += 1;
            }
        }
    }
    conn.execute(
        "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES(?1,?2)",
        &[
            SESSION_FACETS_REPORT_KEY.into(),
            serde_json::to_string(&report)
                .map_err(|e| e.to_string())?
                .into(),
        ],
    )?;
    Ok(report)
}

/// `_vapor_meta` key of the `sync.session_facets` setting: `on` or `off`.
const SESSION_FACETS_KEY: &str = "sync.session_facets";
/// `_vapor_meta` key of the last session facets dry run's report.
const SESSION_FACETS_REPORT_KEY: &str = "sync.session_facets.dry_run";

/// What the session facets dry run found. Namespaces only, never values. It writes no
/// session record, so it never writes another host's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFacetsReport {
    /// Session records with a non-empty bag.
    pub bags: usize,
    /// Namespaces across all bags.
    pub namespaces: usize,
    /// Namespaces whose key and value a `session` row accepts.
    pub would_become_rows: usize,
    /// Namespaces whose value a row refuses, with how many bags hold one. They stay
    /// bag-only.
    pub refused: BTreeMap<String, usize>,
    /// Live `session` rows already present.
    pub rows_present: usize,
    /// Live rows whose namespace the record's latest bag lacks, by namespace: a removal
    /// made with rows off or on a released build. The origin's next write removes such a
    /// row when it wrote the row itself; one written elsewhere comes back in its bag.
    pub rows_missing_from_bag: BTreeMap<String, usize>,
}

fn dry_run_done(conn: &SqliteConn) -> Result<bool, String> {
    Ok(!conn
        .query(
            "SELECT 1 FROM _vapor_meta WHERE key=?1",
            &[SESSION_FACETS_REPORT_KEY.into()],
        )?
        .is_empty())
}

pub(super) fn session_rows_on(conn: &SqliteConn) -> Result<bool, String> {
    let set = conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key=?1",
            &[SESSION_FACETS_KEY.into()],
        )?
        .first()
        .map(|row| row.get_string(0));
    match set.as_deref() {
        Some("on") => Ok(true),
        Some(_) => Ok(false),
        None => dry_run_done(conn),
    }
}

/// Whether `value` of namespace `ns` on session `id` can be a `session` row.
fn row_value(id: &str, ns: &str, value: &Value) -> bool {
    !value.is_null() && validate_key("session", id, ns).is_ok() && validate_value(value).is_ok()
}

/// Writes one row and queues its op, replacing any queued op for the same row.
fn put(
    conn: &SqliteConn,
    kind: &str,
    id: &str,
    ns: &str,
    value: &Value,
    stamp: &HlcStamp,
) -> Result<(), String> {
    let pk = serde_json::to_string(&[kind, id, ns]).map_err(|e| e.to_string())?;
    write(conn, kind, id, ns, value, stamp.as_str())?;
    conn.execute("DELETE FROM _vapor_outbox WHERE namespace='core' AND table_name='core_record_facets' AND pk=?1",&[pk.as_str().into()])?;
    let (op, mut envelope, columns) = if value.is_null() {
        ("delete", json!({}), "[]")
    } else {
        ("upsert", json!({"value":value}), "[\"value\"]")
    };
    // Send time blanks again; this keeps the queued bytes free of readable values too.
    crate::scrub::blank_sent_envelope("core", "core_record_facets", &pk, &mut envelope);
    conn.execute(
        "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,changed_cols_json,envelope_json)
        VALUES('core','core_record_facets',?1,?2,?3,?4,?5)",
        &[
            pk.as_str().into(),
            op.into(),
            stamp.as_str().into(),
            columns.into(),
            envelope.to_string().into(),
        ],
    )?;
    Ok(())
}

/// The bag the origin host writes for `task`: each namespace this write changed against
/// the stored record becomes a `session` row (a removed one a row tombstone), then the
/// bag is rebuilt from the live rows. Values a row refuses stay bag-only. `None` when the
/// setting is off or the record is another host's, which this device never rebuilds.
pub(super) fn origin_bag(
    conn: &SqliteConn,
    stamp: &HlcStamp,
    task: &TaskRecord,
    previous: Option<&serde_json::Map<String, Value>>,
    previous_hlcs: &BTreeMap<String, HlcStamp>,
) -> Result<Option<FacetBag>, String> {
    if !session_rows_on(conn)? {
        return Ok(None);
    }
    let device = stamp.as_str().rsplit('-').next().unwrap_or_default();
    let own = match previous {
        Some(record) => own_record(record, previous_hlcs, device),
        // Created here: its `id` field clock will carry this device.
        None => task
            .host_id
            .as_ref()
            .is_none_or(|host| normalize_device_hex16(&host.0) == device),
    };
    if !own {
        return Ok(None);
    }
    let before = previous
        .and_then(|record| record.get("facets"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let rows = read_rows(conn, &task.id)?;
    // A row this host wrote that its bag dropped later, while rows were off or under a
    // released build, is removed.
    if let Some(bag_stamp) = previous_hlcs.get("facets") {
        let mine = format!("-{device}");
        for (ns, (value, hlc)) in read_stamped_rows(conn, &task.id)? {
            if !value.is_null()
                && hlc.ends_with(&mine)
                && bag_stamp.as_str() > hlc.as_str()
                && !before.contains_key(&ns)
                && !task.facets.contains_key(&ns)
            {
                put(conn, "session", &task.id, &ns, &Value::Null, stamp)?;
            }
        }
    }
    for (ns, value) in &task.facets {
        if before.get(ns) == Some(value) {
            continue;
        }
        if row_value(&task.id, ns, value) {
            put(conn, "session", &task.id, ns, value, stamp)?;
        } else if rows.get(ns).is_some_and(|row| !row.is_null()) {
            // The namespace leaves the rows and stays bag-only.
            put(conn, "session", &task.id, ns, &Value::Null, stamp)?;
        }
    }
    for ns in before.keys().filter(|ns| !task.facets.contains_key(*ns)) {
        if rows.get(ns).is_some_and(|row| !row.is_null()) {
            put(conn, "session", &task.id, ns, &Value::Null, stamp)?;
        }
    }
    Ok(Some(rebuilt(
        &task.id,
        task.facets.clone(),
        read_rows(conn, &task.id)?,
    )))
}

/// `bag` with every `session` row laid over it: a live row sets its namespace and a
/// tombstone removes it, except where the bag holds a value no row accepts.
fn rebuilt(id: &str, mut bag: FacetBag, rows: FacetBag) -> FacetBag {
    for (ns, value) in rows {
        if bag
            .get(&ns)
            .is_some_and(|current| !row_value(id, &ns, current))
        {
            continue;
        }
        if value.is_null() {
            bag.remove(&ns);
        } else {
            bag.insert(ns, value);
        }
    }
    bag
}

/// Every `session` row of `id`, tombstones as null.
fn read_rows(conn: &SqliteConn, id: &str) -> Result<FacetBag, String> {
    Ok(read_stamped_rows(conn, id)?
        .into_iter()
        .map(|(ns, (value, _))| (ns, value))
        .collect())
}

/// Every `session` row of `id` with its stamp, tombstones as null.
fn read_stamped_rows(
    conn: &SqliteConn,
    id: &str,
) -> Result<BTreeMap<String, (Value, String)>, String> {
    let mut rows = BTreeMap::new();
    for row in conn.query(
        "SELECT namespace, value_json, hlc FROM core_record_facets WHERE kind='session' AND entity_id=?1",
        &[id.into()],
    )? {
        let value = match row.get_opt_string(1) {
            Some(json) => serde_json::from_str(&json).map_err(|e| e.to_string())?,
            None => Value::Null,
        };
        rows.insert(row.get_string(0), (value, row.get_string(2)));
    }
    Ok(rows)
}

/// Ingests a winning incoming bag of session `id` as `session` rows at the bag's stamp,
/// keeping any newer row. A namespace missing from the bag is not removed. No outbox op.
pub(super) fn ingest(
    conn: &SqliteConn,
    id: &str,
    bag: Option<&Value>,
    stamp: &HlcStamp,
) -> Result<(), String> {
    if !session_rows_on(conn)? {
        return Ok(());
    }
    for (ns, value) in bag.and_then(Value::as_object).into_iter().flatten() {
        if row_value(id, ns, value) {
            write(conn, "session", id, ns, value, stamp.as_str())?;
        }
    }
    Ok(())
}

/// Notes that this host's record `id` must rebuild its bag from its rows. `restamp`: an
/// incoming bag differed from the stored one, so the rebuilt bag is sent again with a new
/// stamp even when it is unchanged here, and other devices take the origin's bag.
pub(super) fn queue_rebuild(conn: &SqliteConn, id: &str, restamp: bool) -> Result<(), String> {
    if !session_rows_on(conn)? {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO _vapor_session_rebuild(id, restamp) VALUES(?1, ?2)
         ON CONFLICT(id) DO UPDATE SET restamp = MAX(restamp, excluded.restamp)",
        &[id.into(), i64::from(restamp).into()],
    )?;
    Ok(())
}

/// What one pass over the queued rebuilds did.
#[derive(Debug, Default)]
pub(super) struct Rebuilds {
    /// Records whose bag changed or was sent again.
    pub rebuilt: Vec<String>,
    /// Records whose rebuild failed. They stay queued for the next pass.
    pub failed: Vec<String>,
}

/// Rebuilds the bags of this host's queued records through `write_task`, which sends the
/// record when its bag changed or must be sent again. Run with the sync-suppress mark
/// cleared. A record whose rebuild fails is rolled back alone and stays queued, so the
/// pulled page still applies.
pub(super) fn rebuild_queued(
    conn: &SqliteConn,
    fts_enabled: bool,
    device: &str,
    now_ms: u64,
) -> Result<Rebuilds, String> {
    let queued: Vec<(String, bool)> = conn
        .query(
            "SELECT id, restamp FROM _vapor_session_rebuild ORDER BY id",
            &[],
        )?
        .iter()
        .map(|row| (row.get_string(0), row.get_i64(1) != 0))
        .collect();
    let mut done = Rebuilds::default();
    let on = session_rows_on(conn)?;
    for (id, restamp) in queued {
        if on {
            conn.exec_batch("SAVEPOINT session_rebuild")?;
            match rebuild_one(conn, fts_enabled, device, now_ms, &id, restamp) {
                Ok(changed) => {
                    conn.exec_batch("RELEASE session_rebuild")?;
                    if changed {
                        done.rebuilt.push(id.clone());
                    }
                }
                Err(_) => {
                    conn.exec_batch("ROLLBACK TO session_rebuild; RELEASE session_rebuild")?;
                    done.failed.push(id);
                    continue;
                }
            }
        }
        conn.execute(
            "DELETE FROM _vapor_session_rebuild WHERE id=?1",
            &[id.as_str().into()],
        )?;
    }
    Ok(done)
}

fn rebuild_one(
    conn: &SqliteConn,
    fts_enabled: bool,
    device: &str,
    now_ms: u64,
    id: &str,
    restamp: bool,
) -> Result<bool, String> {
    let Some(task) = get_task_locked(conn, id)? else {
        return Ok(false);
    };
    let before = serde_json::to_string(&task.facets).map_err(|e| e.to_string())?;
    let stamp = reserve_stamp(conn, device, now_ms.min(9_999_999_999_999) * 10_000)?;
    write_task_with(conn, fts_enabled, stamp, &task, 0, restamp, None)?;
    let after = get_task_locked(conn, id)?.map(|t| t.facets);
    Ok(restamp
        || after.is_some_and(|bag| serde_json::to_string(&bag).ok().as_deref() != Some(&before)))
}

fn write(
    conn: &SqliteConn,
    kind: &str,
    id: &str,
    ns: &str,
    value: &Value,
    stamp: &str,
) -> Result<usize, String> {
    conn.execute("INSERT INTO core_record_facets(kind,entity_id,namespace,value_json,hlc) VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(kind,entity_id,namespace) DO UPDATE SET value_json=excluded.value_json,hlc=excluded.hlc
        WHERE excluded.hlc > core_record_facets.hlc",
        &[kind.into(),id.into(),ns.into(),(!value.is_null()).then(||value.to_string()).into(),stamp.into()])
}

pub(super) fn apply(
    conn: &SqliteConn,
    device: &str,
    change: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let Ok([kind, id, ns]) = serde_json::from_slice::<[String; 3]>(change.pk.as_bytes()) else {
        return Ok(());
    };
    if validate_key(&kind, &id, &ns).is_err()
        || serde_json::to_string(&[&kind, &id, &ns]).map_err(|e| e.to_string())? != change.pk
    {
        return Ok(());
    }
    let (value, stamp) = match change.op.as_str() {
        "delete" => (&Value::Null, &change.hlc),
        "upsert" => {
            let Some(v) = change.envelope.get("value") else {
                return Ok(());
            };
            if validate_value(v).is_err() {
                return Ok(());
            }
            (v, change.col_hlcs.get("value").unwrap_or(&change.hlc))
        }
        _ => return Ok(()),
    };
    if stamp.parse_parts().is_none() {
        return Ok(());
    }
    let own = if kind == "session" {
        // With rows off, a session row is dropped as a released build drops it.
        if !session_rows_on(conn)? {
            return Ok(());
        }
        let rows = conn.query(
            "SELECT record_json, field_hlcs_json FROM core_tasks WHERE id=?1 AND deleted=0",
            &[id.as_str().into()],
        )?;
        let record = rows.first().and_then(|row| match row.json::<Value>(0) {
            Ok(Value::Object(record))
                if own_record(&record, &row.json(1).unwrap_or_default(), device) =>
            {
                Some(record)
            }
            _ => None,
        });
        // On its own record the origin applies another device's row or tombstone only
        // where it holds nothing of its own: it wrote no stored row for the namespace,
        // and its bag either lacks the namespace or holds the stored foreign row's value.
        if let Some(record) = &record
            && !foreign_namespace(conn, record, &id, &ns, device)?
        {
            report.skipped_stale_fields += 1;
            return Ok(());
        }
        record.is_some()
    } else {
        false
    };
    let count = write(conn, &kind, &id, &ns, value, stamp.as_str())?;
    report.applied_rows += count;
    report.skipped_stale_fields += usize::from(count == 0);
    // Only the origin host rebuilds a bag, after the change is applied.
    if count > 0 && own {
        queue_rebuild(conn, &id, false)?;
    }
    Ok(())
}

/// Whether namespace `ns` of this host's record holds nothing of this host's own: no
/// stored row this device wrote, and a bag that lacks `ns` or holds the stored row's value.
fn foreign_namespace(
    conn: &SqliteConn,
    record: &serde_json::Map<String, Value>,
    id: &str,
    ns: &str,
    device: &str,
) -> Result<bool, String> {
    let stored = conn.query(
        "SELECT hlc, value_json FROM core_record_facets WHERE kind='session' AND entity_id=?1 AND namespace=?2",
        &[id.into(), ns.into()],
    )?;
    let stored = stored.first();
    if stored.is_some_and(|row| row.get_string(0).ends_with(&format!("-{device}"))) {
        return Ok(false);
    }
    let Some(in_bag) = record.get("facets").and_then(|bag| bag.get(ns)) else {
        return Ok(true);
    };
    let row_value = stored
        .and_then(|row| row.get_opt_string(1))
        .and_then(|json| serde_json::from_str::<Value>(&json).ok());
    Ok(row_value.as_ref() == Some(in_bag))
}

/// An older client may already have advanced its cursor after caching this table as opaque.
/// Replay those exact rows in bounded server-sequence order. All local copies remain recoverable.
pub(super) fn restore_older_client_records(conn: &SqliteConn) -> Result<(), String> {
    loop {
        let count=conn.with_tx(|conn| {
            let rows = conn.query("SELECT pk,server_seq,hlc,op,envelope_json,col_hlcs FROM _vapor_sync_envelopes
                WHERE namespace='core' AND table_name='core_record_facets'
                AND server_seq > COALESCE((SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key='legacy_record_facets_seq'),0)
                ORDER BY server_seq LIMIT 64", &[])?;
            for row in &rows {
                let change = SyncChange {
                    namespace: "core".into(), table: "core_record_facets".into(), pk: row.get_string(0),
                    server_seq: row.get_i64(1), hlc: HlcStamp(row.get_string(2)), op: row.get_string(3),
                    envelope: row.json(4).map_err(|e|e.to_string())?,
                    col_hlcs: row.json(5).map_err(|e|e.to_string())?,
                    fence:0,changed_cols: vec![], device_id:None
                };
                apply(conn,"",&change,&mut ApplySyncReport::default())?;
            }
            if let Some(last)=rows.last() {
                conn.execute("INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('legacy_record_facets_seq',?1)",
                &[last.get_i64(1).to_string().into()])?;
            }
            Ok(rows.len())
        })?;
        if count < 64 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(op: SyncOp, seq: i64) -> SyncChange {
        SyncChange {
            server_seq: seq,
            namespace: op.namespace,
            table: op.table,
            pk: op.pk,
            op: op.op,
            hlc: op.hlc,
            fence: op.fence,
            changed_cols: op.changed_cols.into_keys().collect(),
            col_hlcs: BTreeMap::new(),
            envelope: op.envelope,
            device_id: None,
        }
    }

    #[test]
    fn facets_converge_after_pull_retry_tombstone_and_reopen() {
        let first = VaporStore::open_in_memory("a").unwrap();
        let path = std::env::temp_dir().join(format!(
            "vapor-facet-reopen-{}-{}.db",
            std::process::id(),
            now_ms_system()
        ));
        let second = VaporStore::open(&path, "b").unwrap();
        let home = Path::new("/private/users/one");
        let project = project_id(&home.join("src/vapor"), home);
        assert_eq!(
            project,
            project_id(Path::new("/home/two/src/vapor"), Path::new("/home/two"))
        );
        assert_ne!(project, project_id(&home.join("else/vapor"), home));
        for (kind, id, ns, v) in [
            (
                "project",
                project.as_str(),
                "example/label",
                json!({"label":"blue"}),
            ),
            ("account", "example:main", "a", json!([1, 2])),
            ("forum_post", "post-01", "b", json!(true)),
        ] {
            first.patch_record_facet(kind, id, ns, &v, 1000).unwrap();
        }
        let ops = first.pending_outbox_ops(10).unwrap();
        assert_eq!(ops.len(), 3);
        assert!(!serde_json::to_string(&ops).unwrap().contains("/private/"));
        let mut changes: Vec<_> = ops
            .into_iter()
            .enumerate()
            .map(|(i, op)| remote(op, i as i64 + 1))
            .collect();
        second.apply_remote_changes(&changes, 1100).unwrap();
        second.apply_remote_changes(&changes, 1101).unwrap();
        assert_eq!(second.outbox_len().unwrap(), 0);
        second
            .patch_record_facet("project", &project, "sibling", &json!(17), 1200)
            .unwrap();
        first
            .patch_record_facet("project", &project, "example/label", &Value::Null, 1400)
            .unwrap();
        let deleted = first
            .pending_outbox_ops(10)
            .unwrap()
            .into_iter()
            .find(|x| x.op == "delete")
            .unwrap();
        second
            .apply_remote_changes(&[remote(deleted, 4)], 1444)
            .unwrap();
        changes[0].server_seq = 5;
        second.apply_remote_changes(&changes[..1], 1445).unwrap();
        drop(second);
        let reopened = VaporStore::open(&path, "b").unwrap();
        assert_eq!(
            reopened
                .record_facet("project", &project, "example/label")
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .record_facet("project", &project, "sibling")
                .unwrap(),
            Some(json!(17))
        );
        assert_eq!(
            reopened
                .record_facet("account", "example:main", "a")
                .unwrap(),
            Some(json!([1, 2]))
        );
        assert_eq!(
            reopened.record_facet("forum_post", "post-01", "b").unwrap(),
            Some(json!(true))
        );
        reopened
            .bind_sync_account("https://relay.test", "one")
            .unwrap();
        assert!(
            reopened
                .bind_sync_account("https://relay.test", "two")
                .is_err()
        );
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn upgrade_replays_opaque_facets_without_restarting_the_account_cursor() {
        let db = VaporStore::open_in_memory("upgrade").unwrap();
        let incoming = HlcStamp::format(20, 0, "1111111111111111");
        let guard = db.inner.lock().unwrap();
        let key = json!(["forum_post", "post-1", "labels"]).to_string();
        guard
            .conn
            .execute(
                "INSERT INTO _vapor_sync_envelopes
            (namespace,table_name,pk,server_seq,hlc,fence,op,col_hlcs,envelope_json)
            VALUES('core','core_record_facets',?1,42,?2,0,'upsert','{}',?3)",
                &[
                    key.into(),
                    incoming.as_str().into(),
                    json!({"value":"kept"}).to_string().into(),
                ],
            )
            .unwrap();
        guard
            .conn
            .execute(
                "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('sync_watermark_seq','57')",
                &[],
            )
            .unwrap();
        restore_older_client_records(&guard.conn).unwrap();
        restore_older_client_records(&guard.conn).unwrap();
        drop(guard);
        assert_eq!(
            db.record_facet("forum_post", "post-1", "labels").unwrap(),
            Some(json!("kept"))
        );
        assert_eq!(db.sync_watermark_seq().unwrap(), 57);
        assert_eq!(db.outbox_len().unwrap(), 0);
    }

    #[test]
    fn wire_contains_only_scoped_values_and_refuses_private_inputs() {
        let db = VaporStore::open_in_memory("privacy").unwrap();
        for value in [
            json!({"config_dir":"/profiles/owner"}),
            json!({"config":{"hidden":1}}),
            json!({"nested":["open /mnt/private/checkout"]}),
            json!("C:\\private\\repo"),
            json!({"authorization":"private"}),
            json!({"_vapor_blob":{}}),
        ] {
            assert!(
                db.patch_record_facet("account", "one", "label", &value, 10)
                    .is_err()
            );
        }
        assert!(
            db.patch_record_facet("project", "/outside/home", "label", &json!(true), 10)
                .is_err()
        );
        assert!(
            db.patch_record_facet("account", "one", "../../escape", &json!(1), 10)
                .is_err()
        );
        assert!(db.pending_outbox_ops(1).unwrap().is_empty());
    }
}
