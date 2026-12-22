// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Cloud sync is gone. What is left opens a database that earlier releases
//! wrote, reads its local outbox, and names the types other code still uses.
use crate::{SqliteConn, hex_encode, sqlite_ffi::SqlRow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::{HlcStamp, SyncOp};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncQueueStatus {
    pub pending: usize,
    pub deferred: usize,
    pub conflicts: usize,
    #[serde(default)]
    pub pending_icons: usize,
    pub oldest_pending_ms: Option<u64>,
    pub cursor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncIssue {
    pub local_seq: i64,
    pub namespace: String,
    pub table: String,
    pub pk: String,
    pub reason: String,
    pub retryable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum UploadKind {
    Sessions = 1,
    Forum = 2,
    Plugins = 4,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadCategory {
    pub category: UploadKind,
    /// Includes deferred edits, which require a separate retry.
    pub queued: u64,
    /// Stored UTF-8 envelope bytes. Excludes detached objects and framing.
    pub bytes: u64,
    pub deferred: u64,
    /// Includes any approved edits waiting for a retry.
    pub approved: u64,
    pub future: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPreview {
    pub origin: Option<String>,
    pub account: Option<String>,
    pub legacy_off: bool,
    /// An opaque, local comparison value. A choice covers the edits this view
    /// counted. Edits queued afterward follow the future set alone.
    pub revision: String,
    pub categories: Vec<UploadCategory>,
    pub unclassified: u64,
}

const INVALID_KEY: &str = "invalid queued key";

fn facet_key(pk: &str) -> bool {
    serde_json::from_str::<[String; 3]>(pk).is_ok_and(|[kind, id, name]| {
        crate::facets::validate_key(&kind, &id, &name).is_ok()
            && serde_json::to_string(&[&kind, &id, &name]).is_ok_and(|canonical| canonical == pk)
    })
}

pub(crate) fn queued_op(row: &SqlRow) -> Result<SyncOp, &'static str> {
    let columns: Vec<String> = row.json(7).map_err(|_| "invalid queued columns")?;
    let mut envelope: Value = row.json(8).map_err(|_| "invalid queued envelope")?;
    if !envelope.is_object() {
        return Err("invalid queued envelope");
    }
    let namespace = row.get_string(1);
    let table = row.get_string(2);
    let pk = row.get_string(3);
    let op = row.get_string(4);
    // A key is sent as written. Rows queued before facet keys were checked
    // can hold a local path where an identifier belongs.
    if namespace == "core" && table == "core_record_facets" && !facet_key(&pk) {
        return Err(INVALID_KEY);
    }
    let hlc = HlcStamp(row.get_string(5));
    if namespace == "plugin:forum" && op == "upsert" {
        // Some v1 triggers encoded the per-field clock object as JSON text.
        if let Some(clocks) = envelope.get_mut("_col_hlcs")
            && let Some(raw) = clocks.as_str()
            && let Ok(Value::Object(fields)) = serde_json::from_str(raw)
            && fields.values().all(Value::is_string)
        {
            *clocks = Value::Object(fields);
        }
    }
    if namespace == "core" && table == "core_tasks" && op == "upsert" {
        crate::scrub::scrub_task_envelope(&pk, &mut envelope);
    } else {
        crate::scrub_secrets(&mut envelope);
    }
    crate::blank_sent_envelope(&namespace, &table, &pk, &mut envelope);
    if namespace == "core"
        && table == "core_plugins"
        && op == "upsert"
        && (columns != ["package"] || !crate::offers::sendable(&pk, &envelope))
    {
        return Err("package needs review");
    }
    let mut changed_cols = columns
        .into_iter()
        .filter(|key| key != "pid")
        .map(|key| {
            let value = envelope.get(&key).cloned().unwrap_or(Value::Null);
            (key, value)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    if namespace == "plugin:forum" && op == "upsert" {
        let release = table == "tasks"
            && envelope.get("assignee").is_none()
            && matches!(
                envelope["status"].as_str(),
                Some("ready" | "released" | "open" | "todo" | "done")
            );
        // An omitted optional field means "no change" to a v1 relay. A release
        // and an answer without a promotion both require an explicit clear.
        if release || (table == "questions" && envelope["answer"].is_string()) {
            if !envelope["_col_hlcs"].is_object() {
                envelope["_col_hlcs"] = serde_json::json!({});
            }
            let fields: &[&str] = if release {
                &["assignee"]
            } else {
                crate::forum_answers::ANSWER_FIELDS
            };
            let stamp = if release {
                hlc.as_str()
            } else {
                envelope["_col_hlcs"]["answer"]
                    .as_str()
                    .unwrap_or(hlc.as_str())
            }
            .to_owned();
            for &key in fields {
                let value = envelope[key].clone();
                envelope[key] = value.clone();
                envelope["_col_hlcs"][key] = Value::String(stamp.clone());
                changed_cols.insert(key.to_owned(), value);
            }
        }
    }
    Ok(SyncOp {
        local_seq: row.get_i64(0),
        namespace,
        table,
        pk,
        op,
        hlc,
        fence: row.get_i64(6),
        changed_cols,
        envelope,
    })
}

fn source_id(key: &str) -> String {
    hex_encode(&Sha256::digest(key.as_bytes()))
}

// Only look for earlier downloads on a bound store with an applied page.
// Freeze that binding at migration. An empty value marks a completed scan.
pub(crate) fn prepare_icon_recovery(conn: &SqliteConn) -> Result<(), String> {
    let row = conn.query(
        "SELECT (SELECT value FROM _vapor_meta WHERE key='sync_account'
            AND (SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key='sync_watermark_seq')>0)
         WHERE NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='legacy_icon_scan')",
        &[],
    )?;
    if let Some(row) = row.first() {
        let start = row
            .get_opt_string(0)
            .map(|key| serde_json::json!([source_id(&key), "", ""]).to_string())
            .unwrap_or_default();
        conn.execute(
            "INSERT INTO _vapor_meta(key,value) VALUES('legacy_icon_scan',?1)",
            &[start.into()],
        )?;
    }
    Ok(())
}

pub(crate) mod uploads {
    //! The upload review tables, which stay for one release.
    use crate::{SqliteConn, hex_encode};
    use sha2::{Digest, Sha256};

    /// The account identifiers an upload review can name. Binding refuses any
    /// other, so a store never holds a pin that leaves uploads off for good.
    pub(crate) fn account_id(account: &str) -> bool {
        (1..=256).contains(&account.len()) && account.bytes().all(|b| b.is_ascii_graphic())
    }

    /// Nothing is under review without sync.
    pub(crate) fn keep_thread(_conn: &SqliteConn, _id: &str) -> Result<bool, String> {
        Ok(false)
    }

    // SQLite compiles an outbox trigger for every writer, even when its WHEN
    // clause is false. Install the upload rules when this store adopts review.
    const READY: &str =
        "CREATE TRIGGER IF NOT EXISTS trg_upload_ready AFTER INSERT ON _vapor_outbox
     WHEN EXISTS(SELECT 1 FROM _vapor_upload_grant WHERE NEW.local_seq>through AND future<>0)
     BEGIN
        INSERT OR IGNORE INTO _vapor_upload_ready
            SELECT local_seq FROM _vapor_upload_selection
            WHERE local_seq=NEW.local_seq AND approved;
     END;";

    /// `CREATE ... IF NOT EXISTS` keeps the body a store was created with. Replace
    /// the compiled views and triggers whenever their text changes, so a later
    /// category or a corrected rule reaches every store at its next open.
    ///
    /// `fresh` marks a database this open created: its bodies are this build's.
    pub(crate) fn migrate(conn: &SqliteConn, fresh: bool) -> Result<(), String> {
        let [queue, answers, review] = crate::schema::upload_scripts()?;
        static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let version = VERSION
            .get_or_init(|| hex_encode(&Sha256::digest([queue, answers, review, READY].concat())));
        let record = |conn: &SqliteConn| {
            conn.execute_cached(
                "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('upload_schema',?1)",
                &[version.as_str().into()],
            )
            .map(drop)
        };
        if fresh {
            return record(conn);
        }
        let stored = conn.query_cached(
            "SELECT 1 FROM _vapor_meta WHERE key='upload_schema' AND value=?1",
            &[version.as_str().into()],
        )?;
        if !stored.is_empty() {
            return Ok(());
        }
        // Every view and trigger the scripts define, so none keeps an earlier body.
        let mut drops = String::new();
        for line in [queue, answers, review, READY]
            .into_iter()
            .flat_map(|sql| sql.lines())
        {
            let mut words = line.split_whitespace();
            if let (Some("CREATE"), Some(kind @ ("VIEW" | "TRIGGER")), Some(name)) =
                (words.next(), words.next(), words.nth(3))
            {
                drops.push_str(&format!("DROP {kind} IF EXISTS {name};"));
            }
        }
        conn.exec_batch(&drops)?;
        if conn
            .query(
                "SELECT 1 FROM pragma_table_info('_vapor_upload_grant') WHERE name='seen'",
                &[],
            )?
            .is_empty()
        {
            conn.exec_batch(&format!(
                "ALTER TABLE _vapor_upload_grant ADD COLUMN seen INTEGER NOT NULL DEFAULT 0;
             UPDATE _vapor_upload_grant SET seen=max(through,{HIGH});"
            ))?;
        }
        for sql in [queue, answers] {
            conn.exec_batch(sql)?;
        }
        if let Some(grant) = conn
            .query("SELECT future FROM _vapor_upload_grant", &[])?
            .first()
        {
            conn.exec_batch(review)?;
            if grant.get_i64(0) != 0 {
                conn.exec_batch(READY)?;
            }
        }
        record(conn)
    }

    const HIGH: &str = "coalesce((SELECT seq FROM sqlite_sequence WHERE name='_vapor_outbox'),0)";
}
