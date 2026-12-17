// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Definitions in `vapor.db`: content-addressed documents, each owner's append-only
//! version history, and each owner's newest version.
//!
//! This uses the kernel's columns so the kernel can adopt these rows as they are.
//! The `routing.scoped` switch writes the host's global definition. A local Mission
//! can own a reviewed limit. Neither operation feeds the replication outbox.
//!
//! No retention applies yet: every version and its diff is kept. While the switch carries
//! today's files, each save that changes them adds a version (an unchanged save adds
//! none). The kernel's store brings retention and the size checks it enforces itself;
//! each caller canonicalizes and bounds what it writes.

use sha2::{Digest, Sha256};

use super::{VaporStore, hex_encode};
use crate::sqlite_ffi::SqliteConn;

/// The owner key of this host's global definition.
pub const GLOBAL_OWNER: &str = "global";

/// The longest reason a version may carry, in characters.
pub const MAX_REASON_CHARS: usize = 280;

/// An owner's newest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionHead {
    pub owner: String,
    pub revision: u64,
    /// `sha256:` and 64 lowercase hex digits over `body`.
    pub hash: String,
    /// Why the version was written: `person`, `self`, `revert`, `default`, `convert`,
    /// `proposal`, or `engine_upgrade`.
    pub cause: String,
    /// The canonical bytes.
    pub body: Vec<u8>,
}

/// A version to append.
#[derive(Debug, Clone, Copy)]
pub struct NewDefinitionVersion<'a> {
    pub owner: &'a str,
    /// The revision the caller read as the newest, `None` when the owner has none. The
    /// version is written only if that is still so.
    pub expected_revision: Option<u64>,
    /// The canonical bytes. The caller canonicalizes; the store hashes what it is given.
    pub body: &'a [u8],
    pub author: &'a str,
    pub author_session: Option<&'a str>,
    pub cause: &'a str,
    pub reason: &'a str,
    /// The RFC 6902 patch from the parent, if the caller has one within 32 KiB.
    pub diff: Option<&'a str>,
    pub decision: Option<&'a str>,
    pub created: u64,
}

/// The hash a definition's canonical bytes are stored under.
#[must_use]
pub fn definition_hash(body: &[u8]) -> String {
    format!("sha256:{}", hex_encode(&Sha256::digest(body)))
}

fn head(conn: &SqliteConn, owner: &str) -> Result<Option<DefinitionHead>, String> {
    let rows = conn.query(
        "SELECT h.revision, h.hash, v.cause, d.body FROM definition_heads h \
         JOIN definition_versions v ON v.owner = h.owner AND v.revision = h.revision \
         JOIN definitions d ON d.hash = h.hash WHERE h.owner = ?1",
        &[owner.into()],
    )?;
    Ok(rows.first().map(|r| DefinitionHead {
        owner: owner.to_owned(),
        revision: r.get_u64(0),
        hash: r.get_string(1),
        cause: r.get_string(2),
        body: r.get_blob(3),
    }))
}

impl VaporStore {
    /// An owner's newest version, if it has any.
    pub fn definition_head(&self, owner: &str) -> Result<Option<DefinitionHead>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        head(&guard.conn, owner)
    }

    /// The hash of an owner's newest version, if it has any, without reading its body.
    pub fn definition_head_hash(&self, owner: &str) -> Result<Option<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT hash FROM definition_heads WHERE owner = ?1",
            &[owner.into()],
        )?;
        Ok(rows.first().map(|r| r.get_string(0)))
    }

    /// Reads the canonical body of a version this owner actually used, including an old head.
    pub fn definition_body_at(&self, owner: &str, hash: &str) -> Result<Option<Vec<u8>>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT d.body FROM definitions d WHERE d.hash=?2 AND EXISTS
             (SELECT 1 FROM definition_versions v WHERE v.owner=?1 AND v.hash=d.hash)",
            &[owner.into(), hash.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let body = row.get_blob(0);
        if definition_hash(&body) != hash {
            return Err("stored definition body differs from its recorded hash".into());
        }
        Ok(Some(body))
    }

    /// Appends a version and makes it the owner's newest, in one transaction. Returns
    /// `None`, and writes nothing, when the owner's newest revision is no longer
    /// `expected_revision`: another writer got there first, and the caller reads again.
    pub fn definition_append(
        &self,
        new: &NewDefinitionVersion<'_>,
    ) -> Result<Option<DefinitionHead>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| append_in_tx(conn, new))
    }
}

/// The Mission control and its new immutable version must commit together.
pub(crate) fn append_in_tx(
    conn: &SqliteConn,
    new: &NewDefinitionVersion<'_>,
) -> Result<Option<DefinitionHead>, String> {
    if new.reason.chars().count() > MAX_REASON_CHARS {
        return Err(format!(
            "a version's reason is at most {MAX_REASON_CHARS} characters"
        ));
    }
    let hash = definition_hash(new.body);
    let current = head(conn, new.owner)?;
    if current.as_ref().map(|h| h.revision) != new.expected_revision {
        return Ok(None);
    }
    let revision = new.expected_revision.map_or(1, |r| r + 1);
    let inserted = conn.execute(
        "INSERT INTO definitions (hash, kind, body, bytes, created) \
         VALUES (?1, 'definition', ?2, ?3, ?4) ON CONFLICT(hash) DO NOTHING",
        &[
            hash.as_str().into(),
            new.body.to_vec().into(),
            (new.body.len() as u64).into(),
            new.created.into(),
        ],
    )?;
    // Owners share immutable documents. A damaged row at the expected hash
    // must never become another owner's newly approved version.
    if inserted == 0
        && conn.query(
            "SELECT 1 FROM definitions WHERE hash=?1 AND kind='definition' AND body=?2 AND bytes=?3",
            &[hash.as_str().into(), new.body.to_vec().into(), (new.body.len() as u64).into()],
        )?.is_empty()
    {
        return Err("stored definition differs from the reviewed document".into());
    }
    conn.execute(
        "INSERT INTO definition_versions (owner, revision, hash, parent_hash, author, \
         author_session, cause, reason, diff, decision, created) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        &[
            new.owner.into(),
            revision.into(),
            hash.as_str().into(),
            current.map(|h| h.hash).into(),
            new.author.into(),
            new.author_session.map(str::to_owned).into(),
            new.cause.into(),
            new.reason.into(),
            new.diff.map(str::to_owned).into(),
            new.decision.map(str::to_owned).into(),
            new.created.into(),
        ],
    )?;
    conn.execute(
        "INSERT INTO definition_heads (owner, revision, hash) VALUES (?1, ?2, ?3) \
         ON CONFLICT(owner) DO UPDATE SET revision = excluded.revision, hash = excluded.hash",
        &[new.owner.into(), revision.into(), hash.as_str().into()],
    )?;
    Ok(Some(DefinitionHead {
        owner: new.owner.to_owned(),
        revision,
        hash: hash.clone(),
        cause: new.cause.to_owned(),
        body: new.body.to_vec(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version<'a>(expected: Option<u64>, body: &'a [u8]) -> NewDefinitionVersion<'a> {
        NewDefinitionVersion {
            owner: GLOBAL_OWNER,
            expected_revision: expected,
            body,
            author: "host",
            author_session: None,
            cause: "convert",
            reason: "Seeded from the files.",
            diff: None,
            decision: None,
            created: 7,
        }
    }

    #[test]
    fn a_pinned_body_belongs_to_the_owner_and_matches_its_content_hash() {
        let db = VaporStore::open_in_memory("test").unwrap();
        let first = db
            .definition_append(&version(None, b"{}"))
            .unwrap()
            .unwrap();
        db.definition_append(&version(Some(1), br#"{"revision":2}"#))
            .unwrap()
            .unwrap();
        assert_eq!(
            db.definition_body_at(GLOBAL_OWNER, &first.hash)
                .unwrap()
                .unwrap(),
            b"{}"
        );
        assert_eq!(
            db.definition_body_at("another-owner", &first.hash).unwrap(),
            None
        );
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE definitions SET body=?1 WHERE hash=?2",
                &[b"[]".to_vec().into(), first.hash.as_str().into()],
            )
            .unwrap();
        assert!(db.definition_body_at(GLOBAL_OWNER, &first.hash).is_err());
    }

    #[test]
    fn versions_append_in_order_and_only_on_the_head_the_writer_read() {
        let db = VaporStore::open_in_memory("test").unwrap();
        assert_eq!(db.definition_head(GLOBAL_OWNER).unwrap(), None);
        let first = db
            .definition_append(&version(None, b"{}"))
            .unwrap()
            .unwrap();
        assert_eq!(first.revision, 1);
        assert_eq!(
            first.hash,
            "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
        // A writer that read no head, or an older one, writes nothing.
        assert_eq!(
            db.definition_append(&version(None, b"{\"a\":1}")).unwrap(),
            None
        );
        let second = db
            .definition_append(&NewDefinitionVersion {
                diff: Some(r#"[{"op":"add","path":"/a","value":1}]"#),
                ..version(Some(1), b"{\"a\":1}")
            })
            .unwrap()
            .unwrap();
        assert_eq!(second.revision, 2);
        assert_eq!(
            db.definition_append(&version(Some(1), b"{}")).unwrap(),
            None
        );
        assert_eq!(
            db.definition_head(GLOBAL_OWNER).unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            db.definition_head_hash(GLOBAL_OWNER).unwrap(),
            Some(second.hash.clone())
        );
        assert_eq!(db.definition_head_hash("project:none").unwrap(), None);
        // Going back to an earlier body is a new version over the same stored body.
        let third = db
            .definition_append(&version(Some(2), b"{}"))
            .unwrap()
            .unwrap();
        assert_eq!((third.revision, third.hash), (3, first.hash.clone()));

        let guard = db.inner.lock().unwrap();
        let rows = guard
            .conn
            .query(
                "SELECT revision, hash, parent_hash, cause, diff FROM definition_versions \
                 WHERE owner = 'global' ORDER BY revision",
                &[],
            )
            .unwrap();
        let parents: Vec<Option<String>> = rows.iter().map(|r| r.get_opt_string(2)).collect();
        assert_eq!(
            parents,
            [None, Some(first.hash.clone()), Some(second.hash.clone())]
        );
        assert_eq!(
            rows[1].get_opt_string(4).as_deref(),
            Some(r#"[{"op":"add","path":"/a","value":1}]"#)
        );
        let bodies = guard
            .conn
            .query("SELECT count(*) FROM definitions", &[])
            .unwrap();
        assert_eq!(bodies[0].get_u64(0), 2);
        drop(guard);
        let long = "x".repeat(MAX_REASON_CHARS + 1);
        assert!(
            db.definition_append(&NewDefinitionVersion {
                reason: &long,
                ..version(Some(3), b"{}")
            })
            .is_err()
        );
    }

    /// A database made by the schema before these tables opens, keeps every row it had,
    /// and gains the tables empty.
    #[test]
    fn a_store_made_before_the_definition_tables_opens_and_keeps_its_rows() {
        let dir =
            std::env::temp_dir().join(format!("vapor-definitions-before-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vapor.db");
        {
            let db = VaporStore::open(&path, "test").unwrap();
            let guard = db.inner.lock().unwrap();
            guard
                .conn
                .exec_batch(
                    "INSERT INTO _vapor_meta(key, value) VALUES ('kept', 'yes'); \
                     DROP TABLE definition_heads; DROP TABLE definition_versions; \
                     DROP TABLE definitions;",
                )
                .unwrap();
        }
        let tables = |db: &VaporStore| {
            let guard = db.inner.lock().unwrap();
            guard
                .conn
                .query(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'definition%' \
                     ORDER BY name",
                    &[],
                )
                .unwrap()
                .iter()
                .map(|r| r.get_string(0))
                .collect::<Vec<_>>()
        };
        let reopened = VaporStore::open(&path, "test").unwrap();
        assert_eq!(
            tables(&reopened),
            ["definition_heads", "definition_versions", "definitions"]
        );
        assert_eq!(reopened.definition_head(GLOBAL_OWNER).unwrap(), None);
        let kept = reopened
            .inner
            .lock()
            .unwrap()
            .conn
            .query("SELECT value FROM _vapor_meta WHERE key = 'kept'", &[])
            .unwrap();
        assert_eq!(kept[0].get_string(0), "yes");
        reopened
            .definition_append(&version(None, b"{}"))
            .unwrap()
            .unwrap();
        drop(reopened);
        // Opening again changes nothing that is there.
        let again = VaporStore::open(&path, "test").unwrap();
        assert_eq!(
            again
                .definition_head(GLOBAL_OWNER)
                .unwrap()
                .unwrap()
                .revision,
            1
        );
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
