// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local person's annotations on a retained Forum post. Only the comment and
//! a revision-bound range are saved. Every quote is read from the owning post.

use super::{SqlVal, VaporStore, scrub_text_secrets};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_SELECTION_BYTES: usize = 4096;
// Search reads a bounded window and returns its continuation even when no row matches.
const WINDOW: usize = 16;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FieldOrigin {
    pub kind: FieldKind,
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Session,
    Mission,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuoteSurface {
    /// Where the person selected the passage. This supplies no access to the session or mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<FieldOrigin>,
    pub view_id: String,
    pub instance_id: String,
    pub revision: u32,
    pub component_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuoteSelection {
    pub host_id: String,
    pub surface: QuoteSurface,
    pub request_id: String,
    pub post_id: String,
    pub thread_id: String,
    pub project: String,
    pub body_sha256: String,
    pub source_revision: String,
    pub start_utf8: u32,
    pub end_utf8: u32,
    pub comment: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ForumQuote {
    pub selection: QuoteSelection,
    pub text: String,
}

#[derive(Debug, Default, Serialize)]
pub struct QuotePage {
    pub items: Vec<ForumQuote>,
    /// Exclusive row boundary in descending insertion order.
    pub next_before: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QuoteWrite {
    Saved,
    Unavailable,
    Conflict,
    Invalid,
}

fn valid_request_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// A forgotten request remembers neither the input ID nor its host in clear text.
fn request_digest(host: &str, id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"vapor.forum-quote.forget.v1\0");
    hash.update(host.as_bytes());
    hash.update([0]);
    hash.update(id.as_bytes());
    format!("{:x}", hash.finalize())
}

pub(crate) fn valid_project(project: &str) -> bool {
    !project.trim().is_empty()
        && project != "*"
        && project.len() <= 1024
        && !project.chars().any(char::is_control)
}

fn valid_field_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

/// Capture provenance on a local person's quote, independent of access to a session.
pub enum QuoteScope<'a> {
    Project,
    Request(&'a str),
    OriginSession(&'a str),
}

impl QuoteSelection {
    pub fn valid(&self) -> bool {
        !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
            && self.surface.revision > 0
            && self
                .surface
                .field
                .as_ref()
                .is_none_or(|field| valid_field_id(&field.id))
            && [
                &self.surface.view_id,
                &self.surface.instance_id,
                &self.surface.component_id,
            ]
            .iter()
            .all(|s| vapor_proto::valid_forum_post_id(s))
            && valid_request_id(&self.request_id)
            && valid_request_id(&self.source_revision)
            && vapor_proto::valid_forum_post_id(&self.post_id)
            && vapor_proto::valid_forum_post_id(&self.thread_id)
            && valid_project(&self.project)
            && self.body_sha256.len() == 64
            && self
                .body_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && self.start_utf8 < self.end_utf8
            && self.end_utf8 as usize <= MAX_SOURCE_BYTES
            && (self.end_utf8 - self.start_utf8) as usize <= MAX_SELECTION_BYTES
            && self.comment.len() <= MAX_SELECTION_BYTES
            && !self.comment.contains('\0')
            && scrub_text_secrets(&self.comment).1 == 0
    }

    fn permitted(&self, check: &TextCheck<'_>) -> Result<bool, String> {
        let wire = serde_json::to_string(self).map_err(|_| "Invalid quote selection")?;
        for text in [
            &self.comment,
            &self.host_id,
            &self.project,
            &self.post_id,
            &self.thread_id,
            &self.surface.view_id,
            &self.surface.instance_id,
            &self.surface.component_id,
            &self.request_id,
            &self.body_sha256,
            &self.source_revision,
            &wire,
        ] {
            if !check(text)? {
                return Ok(false);
            }
        }
        if let Some(field) = &self.surface.field {
            return check(&field.id);
        }
        Ok(true)
    }

    fn text<'a>(&self, body: &'a str) -> Option<&'a str> {
        if body.len() > MAX_SOURCE_BYTES
            || scrub_text_secrets(body).1 != 0
            || format!("{:x}", Sha256::digest(body.as_bytes())) != self.body_sha256
        {
            return None;
        }
        body.get(self.start_utf8 as usize..self.end_utf8 as usize)
    }
}

pub type TextCheck<'a> = dyn Fn(&str) -> Result<bool, String> + 'a;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteSource {
    pub host_id: String,
    pub project: String,
    pub thread_id: String,
    pub post_id: String,
    pub body_sha256: String,
}

impl VaporStore {
    pub fn prepare_forum_quote(
        &self,
        source: &QuoteSource,
        check: &TextCheck<'_>,
    ) -> Result<Option<String>, String> {
        if !valid_project(&source.project)
            || !vapor_proto::valid_forum_post_id(&source.post_id)
            || !vapor_proto::valid_forum_post_id(&source.thread_id)
            || source.body_sha256.len() != 64
        {
            return Ok(None);
        }
        let locked = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        locked.conn.with_tx(|conn| {
            let args = [&source.post_id, &source.thread_id, &source.project].map(|s| SqlVal::from(s.as_str()));
            let rows = conn.query_cached("SELECT p.body FROM plugin_forum__posts p JOIN plugin_forum__threads t
                ON t.id=p.thread_id AND t.project=p.project WHERE p.id=?1 AND t.id=?2 AND t.project=?3
                AND length(CAST(p.body AS BLOB))<=262144", &args)?;
            let Some(row) = rows.first() else { return Ok(None); };
            let body = row.get_string(0);
            if format!("{:x}", Sha256::digest(body.as_bytes())) != source.body_sha256 || scrub_text_secrets(&body).1 != 0 {
                return Ok(None);
            }
            for text in [&body, &source.host_id, &source.project, &source.post_id, &source.thread_id, &source.body_sha256] {
                if !check(text)? { return Ok(None); }
            }
            conn.execute_cached("INSERT INTO _vapor_quote_sources(post_id,thread_id,revision)
                VALUES(?1,?2,lower(hex(randomblob(16)))) ON CONFLICT(post_id) DO NOTHING", &args[..2])?;
            let rows = conn.query_cached("SELECT revision FROM _vapor_quote_sources WHERE post_id=?1 AND thread_id=?2", &args[..2])?;
            Ok(rows.first().map(|r| r.get_string(0)))
        })
    }

    /// The caller has authenticated the person and matched this host. Verify the
    /// exact input and its current parent and commit the reference in one transaction.
    pub fn save_forum_quote_checked(
        &self,
        selection: &QuoteSelection,
        check: &TextCheck<'_>,
    ) -> Result<QuoteWrite, String> {
        if !selection.valid() {
            return Ok(QuoteWrite::Invalid);
        }
        if !selection.permitted(check)? {
            return Ok(QuoteWrite::Unavailable);
        }
        let locked = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        locked.conn.with_tx(|conn| {
            let digest = request_digest(&selection.host_id, &selection.request_id);
            if !conn.query_cached("SELECT 1 FROM _vapor_forgotten_quote_ids WHERE request_digest=?1", &[digest.as_str().into()])?.is_empty() {
                return Ok(QuoteWrite::Conflict);
            }
            let input = [&selection.post_id, &selection.thread_id, &selection.project, &selection.source_revision].map(|s| SqlVal::from(s.as_str()));
            let rows = conn.query_cached(
                "SELECT p.hlc,p.body FROM plugin_forum__posts p JOIN plugin_forum__threads t
                 ON t.id=p.thread_id AND t.project=p.project
                 JOIN _vapor_quote_sources r ON r.post_id=p.id AND r.thread_id=t.id AND r.revision=?4
                 WHERE p.id=?1 AND t.id=?2 AND t.project=?3 AND length(CAST(p.body AS BLOB))<=262144", &input)?;
            let Some(row) = rows.first() else { return Ok(QuoteWrite::Unavailable); };
            let body = row.get_string(1);
            if !check(&body)? || selection.text(&body).is_none() { return Ok(QuoteWrite::Unavailable); }
            let surface_json = serde_json::to_string(&selection.surface).map_err(|e| e.to_string())?;
            let args = [
                selection.request_id.as_str().into(), selection.post_id.as_str().into(),
                selection.thread_id.as_str().into(), selection.project.as_str().into(),
                row.get_string(0).into(), selection.body_sha256.as_str().into(),
                i64::from(selection.start_utf8).into(), i64::from(selection.end_utf8).into(),
                selection.comment.as_str().into(), selection.host_id.as_str().into(), surface_json.into(), selection.source_revision.as_str().into(), digest.into(),
            ];
            let count = conn.execute_cached(
                "INSERT INTO _vapor_forum_quotes(request_id,post_id,thread_id,project,source_clock,body_sha256,byte_start,byte_end,comment,host_id,surface_json,source_revision,request_digest)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) ON CONFLICT(host_id,request_id) DO NOTHING", &args)?;
            if count == 1 { return Ok(QuoteWrite::Saved); }
            let matches = conn.query_cached(
                "SELECT 1 FROM _vapor_forum_quotes WHERE request_id=?1 AND post_id=?2 AND thread_id=?3 AND project=?4
                 AND source_clock=?5 AND body_sha256=?6 AND byte_start=?7 AND byte_end=?8 AND comment=?9 AND host_id=?10 AND surface_json=?11 AND source_revision=?12 AND request_digest=?13", &args)?;
            Ok(if matches.is_empty() { QuoteWrite::Conflict } else { QuoteWrite::Saved })
        })
    }

    pub fn forget_forum_quote(&self, host: &str, request_id: &str) -> Result<bool, String> {
        if !valid_request_id(request_id) {
            return Ok(false);
        }
        let locked = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        locked.conn.with_tx(|conn| {
            let key = [host.into(), request_id.into()];
            conn.execute_cached(
                "INSERT INTO _vapor_forgotten_quote_ids(request_digest) VALUES(?1)
                ON CONFLICT(request_digest) DO NOTHING",
                &[request_digest(host, request_id).into()],
            )?;
            conn.execute_cached(
                "DELETE FROM _vapor_forum_quotes WHERE host_id=?1 AND request_id=?2",
                &key,
            )?;
            Ok(true)
        })
    }

    pub fn forum_quotes_checked(
        &self,
        host: &str,
        project: &str,
        query: &str,
        before: Option<i64>,
        request_id: Option<&str>,
        check: &TextCheck<'_>,
    ) -> Result<Option<QuotePage>, String> {
        self.scoped_forum_quotes_checked(
            host,
            project,
            query,
            before,
            request_id.map_or(QuoteScope::Project, QuoteScope::Request),
            check,
        )
    }

    pub fn scoped_forum_quotes_checked(
        &self,
        host: &str,
        project: &str,
        query: &str,
        before: Option<i64>,
        scope: QuoteScope<'_>,
        check: &TextCheck<'_>,
    ) -> Result<Option<QuotePage>, String> {
        let locked = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::forum_quotes_on(&locked.conn, host, project, query, before, scope, check)
    }

    pub(crate) fn forum_quotes_on(
        conn: &super::SqliteConn,
        host: &str,
        project: &str,
        query: &str,
        before: Option<i64>,
        scope: QuoteScope<'_>,
        check: &TextCheck<'_>,
    ) -> Result<Option<QuotePage>, String> {
        if !valid_project(project)
            || query.len() > 256
            || before.is_some_and(|n| n <= 0)
            || matches!(scope, QuoteScope::Request(id) if !valid_request_id(id) || !query.is_empty() || before.is_some())
            || matches!(scope, QuoteScope::OriginSession(id) if !valid_field_id(id))
        {
            return Ok(None);
        }
        let term = query.trim().to_lowercase();
        let mut args = vec![
            project.into(),
            before.unwrap_or(i64::MAX).into(),
            ((WINDOW + 1) as i64).into(),
            host.into(),
        ];
        let id_filter = match scope {
            QuoteScope::Project => "",
            QuoteScope::Request(id) => {
                args.push(id.into());
                " AND q.request_id=?5"
            }
            QuoteScope::OriginSession(id) => {
                args.push(id.into());
                " AND json_valid(q.surface_json) AND json_extract(q.surface_json,'$.field.kind')='session'
                  AND json_extract(q.surface_json,'$.field.id')=?5"
            }
        };
        let rows = conn.query_cached(
            &format!("SELECT q.seq,q.request_id,q.post_id,q.thread_id,q.project,q.body_sha256,q.byte_start,q.byte_end,q.comment,p.body,q.surface_json,q.source_revision
             FROM _vapor_forum_quotes q JOIN plugin_forum__posts p ON p.id=q.post_id
             AND p.hlc=q.source_clock AND p.project=q.project AND p.thread_id=q.thread_id
             JOIN plugin_forum__threads t ON t.id=p.thread_id AND t.project=p.project
             JOIN _vapor_quote_sources r ON r.post_id=p.id AND r.thread_id=t.id AND r.revision=q.source_revision
             WHERE q.project=?1 AND q.seq<?2 AND q.host_id=?4 {id_filter} AND length(CAST(p.body AS BLOB))<=262144 ORDER BY q.seq DESC LIMIT ?3"), &args)?;
        let mut page = QuotePage::default();
        if rows.len() > WINDOW {
            page.next_before = Some(rows[WINDOW - 1].get_i64(0));
        }
        for row in rows.into_iter().take(WINDOW) {
            let (Ok(start_utf8), Ok(end_utf8)) =
                (u32::try_from(row.get_i64(6)), u32::try_from(row.get_i64(7)))
            else {
                continue;
            };
            let Ok(surface) = serde_json::from_str(&row.get_string(10)) else {
                continue;
            };
            let selection = QuoteSelection {
                surface,
                host_id: host.to_owned(),
                request_id: row.get_string(1),
                post_id: row.get_string(2),
                thread_id: row.get_string(3),
                project: row.get_string(4),
                body_sha256: row.get_string(5),
                source_revision: row.get_string(11),
                start_utf8,
                end_utf8,
                comment: row.get_string(8),
            };
            if !selection.valid() || !selection.permitted(check)? {
                continue;
            }
            let body = row.get_string(9);
            if !check(&body)? {
                continue;
            }
            let Some(text) = selection.text(&body) else {
                continue;
            };
            if term.is_empty()
                || text.to_lowercase().contains(&term)
                || selection.comment.to_lowercase().contains(&term)
            {
                page.items.push(ForumQuote {
                    selection,
                    text: text.to_owned(),
                });
            }
        }
        Ok(Some(page))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    impl VaporStore {
        fn save_forum_quote(&self, s: &QuoteSelection) -> Result<QuoteWrite, String> {
            self.save_forum_quote_checked(s, &|_| Ok(true))
        }
        fn forum_quotes(
            &self,
            host: &str,
            project: &str,
            query: &str,
            before: Option<i64>,
        ) -> Result<Option<QuotePage>, String> {
            self.forum_quotes_checked(host, project, query, before, None, &|_| Ok(true))
        }
    }

    fn fixture(store: &VaporStore) -> QuoteSelection {
        let body = "First café and last café.\n";
        let (thread, post) = store
            .forum_post("books", None, "Reading", "reader", body, 1)
            .unwrap();
        let revision = store
            .prepare_forum_quote(
                &QuoteSource {
                    host_id: "desk".into(),
                    post_id: post.id.clone(),
                    thread_id: thread.id.clone(),
                    project: "books".into(),
                    body_sha256: format!("{:x}", Sha256::digest(body)),
                },
                &|_| Ok(true),
            )
            .unwrap()
            .unwrap();
        let start = body.rfind("café").unwrap() as u32;
        QuoteSelection {
            host_id: "desk".into(),
            surface: QuoteSurface {
                field: Some(FieldOrigin {
                    kind: FieldKind::Session,
                    id: "reading-session".into(),
                }),
                view_id: "forum".into(),
                instance_id: "forum-local".into(),
                component_id: "post-body".into(),
                revision: 1,
            },
            request_id: format!("{:032x}", 1),
            source_revision: revision,
            post_id: post.id,
            thread_id: thread.id,
            project: "books".into(),
            body_sha256: format!("{:x}", Sha256::digest(body)),
            start_utf8: start,
            end_utf8: start + "café".len() as u32,
            comment: "Second mention".into(),
        }
    }

    #[test]
    fn field_claim_rechecks_each_saved_quote_even_when_both_quote_the_same_occurrence() {
        use vapor_proto::field_memory::*;
        let dir =
            std::env::temp_dir().join(format!("vapor-field-quote-lineage-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("field.db");
        let db = VaporStore::open(&path, "desk").unwrap();
        let first = fixture(&db);
        let second = QuoteSelection {
            request_id: format!("{:032x}", 2),
            ..first.clone()
        };
        for quote in [&first, &second] {
            assert_eq!(db.save_forum_quote(quote).unwrap(), QuoteWrite::Saved);
        }
        let save = |name: &str, body: MemoryBody| {
            let write = MemoryWrite {
                project: "books".into(),
                scope: "annotations".into(),
                operation_id: name.replace('/', "-"),
                reference: name.into(),
                expected_revision: 0,
                reported_at: None,
                effective_at: Some(1),
                body,
            };
            assert!(matches!(
                db.write_field_memory("desk", None, &write, || 2, &|_| Ok(true))
                    .unwrap(),
                MemoryWriteResult::Saved { .. }
            ));
        };
        for (name, quote) in [("observation/a", &first), ("observation/b", &second)] {
            save(
                name,
                MemoryBody::Observation {
                    text: "I marked the passage".into(),
                    source: MemorySource::Quote {
                        request_id: quote.request_id.clone(),
                    },
                },
            );
        }
        save(
            "claim/reading",
            MemoryBody::Claim {
                proposition: "passage".into(),
                statement: "Both notes cite the second mention".into(),
                evidence: ["observation/a#r1", "observation/b#r1"]
                    .map(|observation| MemoryEdge {
                        observation: observation.into(),
                        relation: Relation::Supports,
                    })
                    .into(),
            },
        );
        let read = |store: &VaporStore, reference: &str| {
            store
                .read_field_memory(
                    "desk",
                    None,
                    &MemoryRead {
                        project: "books".into(),
                        reference: reference.into(),
                        known_through: None,
                        effective_at: None,
                        purpose: None,
                    },
                    || 4,
                    &|_| Ok(true),
                )
                .unwrap()
        };
        let witnesses = read(&db, "claim/reading").unwrap().witnesses;
        assert_eq!(
            witnesses,
            [format!(
                "post/{}#{}:{}-{}",
                first.post_id, first.source_revision, first.start_utf8, first.end_utf8
            )]
        );
        assert!(db.forget_forum_quote("desk", &first.request_id).unwrap());
        assert!(read(&db, "claim/reading").is_none());
        drop(db);
        let reopened = VaporStore::open(&path, "desk").unwrap();
        assert!(read(&reopened, "claim/reading#r1").is_none());
        assert!(read(&reopened, "observation/a#r1").is_none());
        assert_eq!(
            read(&reopened, "observation/b#r1").unwrap().witnesses,
            witnesses
        );
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exact_repeat_and_personal_view_survive_reopen_and_never_enter_sync() {
        let directory =
            std::env::temp_dir().join(format!("vapor-forum-quotes-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("vapor.db");
        let db = VaporStore::open(&path, "desk").unwrap();
        let selection = fixture(&db);
        let outbox = || {
            db.inner
                .lock()
                .unwrap()
                .conn
                .query("SELECT COUNT(*) FROM _vapor_outbox", &[])
                .unwrap()[0]
                .get_i64(0)
        };
        let count = outbox();
        assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        assert_eq!(
            db.save_forum_quote(&QuoteSelection {
                comment: "Different".into(),
                ..selection.clone()
            })
            .unwrap(),
            QuoteWrite::Conflict
        );
        assert_eq!(outbox(), count);
        drop(db);
        let db = VaporStore::open(&path, "desk").unwrap();
        let page = db
            .forum_quotes("desk", "books", "CAFÉ", None)
            .unwrap()
            .unwrap();
        assert_eq!(
            page.items,
            vec![ForumQuote {
                selection: selection.clone(),
                text: "café".into()
            }]
        );
        assert!(
            db.forum_quotes("other", "books", "", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            db.forum_quotes("desk", "elsewhere", "", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            db.forum_quotes("desk", "books", "First", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            db.forget_forum_quote("desk", &selection.request_id)
                .unwrap()
        );
        assert_eq!(
            db.save_forum_quote(&selection).unwrap(),
            QuoteWrite::Conflict
        );
        assert!(
            db.forum_quotes("desk", "books", "", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ambiguous_ranges_stale_sources_and_invalid_parents_never_become_quotes() {
        let db = VaporStore::open_in_memory("desk").unwrap();
        let selection = fixture(&db);
        for stale in [
            QuoteSelection {
                end_utf8: selection.end_utf8 - 1,
                ..selection.clone()
            },
            QuoteSelection {
                body_sha256: "f".repeat(64),
                ..selection.clone()
            },
            QuoteSelection {
                thread_id: "another".into(),
                ..selection.clone()
            },
            QuoteSelection {
                project: "unrelated".into(),
                ..selection.clone()
            },
        ] {
            assert_eq!(
                db.save_forum_quote(&stale).unwrap(),
                QuoteWrite::Unavailable
            );
        }
        assert!(
            db.forum_quotes("desk", "books", "", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        // Replay that Forum ignores does not withdraw the annotation. A real materialized edit does,
        // even under replication suppression and even if its text is subsequently restored.
        let lock = db.inner.lock().unwrap();
        lock.conn
            .execute("UPDATE _vapor_sync_suppress SET suppress=1 WHERE id=1", &[])
            .unwrap();
        lock.conn.execute("INSERT OR IGNORE INTO plugin_forum__posts SELECT * FROM plugin_forum__posts WHERE id=?1",
                          &[selection.post_id.as_str().into()]).unwrap();
        assert_eq!(
            lock.conn
                .query("SELECT count(*) FROM _vapor_forum_quotes", &[])
                .unwrap()[0]
                .get_i64(0),
            1
        );
        lock.conn
            .execute(
                "UPDATE plugin_forum__threads SET project='moved' WHERE id=?1",
                &[selection.thread_id.as_str().into()],
            )
            .unwrap();
        lock.conn
            .execute(
                "UPDATE plugin_forum__threads SET project='books' WHERE id=?1",
                &[selection.thread_id.as_str().into()],
            )
            .unwrap();
        drop(lock);
        assert!(
            db.forum_quotes("desk", "books", "", None)
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            db.save_forum_quote(&selection).unwrap(),
            QuoteWrite::Conflict
        );
    }

    #[test]
    fn materialized_replacement_cannot_reinstate_a_selection_from_an_earlier_source() {
        for table in ["plugin_forum__posts", "plugin_forum__threads"] {
            let db = VaporStore::open_in_memory("desk").unwrap();
            let selection = fixture(&db);
            assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
            let id = if table.ends_with("posts") {
                &selection.post_id
            } else {
                &selection.thread_id
            };
            db.inner
                .lock()
                .unwrap()
                .conn
                .execute(
                    &format!("INSERT OR REPLACE INTO {table} SELECT * FROM {table} WHERE id=?1"),
                    &[id.as_str().into()],
                )
                .unwrap();
            assert!(
                db.forum_quotes("desk", "books", "", None)
                    .unwrap()
                    .unwrap()
                    .items
                    .is_empty()
            );
            assert_eq!(
                db.save_forum_quote(&selection).unwrap(),
                QuoteWrite::Conflict
            );
        }
    }

    #[test]
    fn originating_session_pages_by_recorded_kind_and_id_before_matching_text() {
        let db = VaporStore::open_in_memory("desk").unwrap();
        let mut selection = fixture(&db);
        let session = "réading";
        for i in 0..=WINDOW {
            selection.request_id = format!("{i:032x}");
            selection.surface.field = Some(FieldOrigin {
                kind: FieldKind::Session,
                id: session.into(),
            });
            assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        }
        for (i, origin) in [
            None,
            Some(FieldOrigin {
                kind: FieldKind::Mission,
                id: session.into(),
            }),
            Some(FieldOrigin {
                kind: FieldKind::Session,
                id: "re\u{301}ading".into(),
            }),
        ]
        .into_iter()
        .enumerate()
        {
            selection.request_id = format!("{:032x}", WINDOW + 1 + i);
            selection.surface.field = origin;
            assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        }
        let search = |host, project, q, before| {
            db.scoped_forum_quotes_checked(
                host,
                project,
                q,
                before,
                QuoteScope::OriginSession(session),
                &|_| Ok(true),
            )
            .unwrap()
            .unwrap()
        };
        let first = search("desk", "books", "SECOND", None);
        assert_eq!(first.items.len(), WINDOW);
        assert!(first.items.iter().all(|q| {
            q.selection
                .surface
                .field
                .as_ref()
                .is_some_and(|f| f.kind == FieldKind::Session && f.id == session)
        }));
        let before = first.next_before.unwrap();
        let second = search("desk", "books", "café", Some(before));
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].selection.request_id, format!("{:032x}", 0));
        assert!(second.next_before.is_none());
        let miss = search("desk", "books", "no match", None);
        assert!(miss.items.is_empty());
        assert_eq!(miss.next_before, Some(before));
        assert!(search("other-host", "books", "", None).items.is_empty());
        assert!(search("desk", "other-project", "", None).items.is_empty());
        let hidden = db
            .scoped_forum_quotes_checked(
                "desk",
                "books",
                "",
                None,
                QuoteScope::OriginSession(session),
                &|s| Ok(!s.contains("First café")),
            )
            .unwrap()
            .unwrap();
        assert!(hidden.items.is_empty());
        db.inner.lock().unwrap().conn.execute(
            "INSERT OR REPLACE INTO plugin_forum__posts SELECT * FROM plugin_forum__posts WHERE id=?1",
            &[selection.post_id.as_str().into()],
        ).unwrap();
        assert!(search("desk", "books", "", None).items.is_empty());
    }

    #[test]
    fn withdrawing_an_unacknowledged_write_prevents_a_later_save() {
        let db = VaporStore::open_in_memory("desk").unwrap();
        let selection = fixture(&db);
        assert!(
            db.forget_forum_quote("desk", &selection.request_id)
                .unwrap()
        );
        assert_eq!(
            db.save_forum_quote(&selection).unwrap(),
            QuoteWrite::Conflict
        );
    }

    #[test]
    fn an_identical_replacement_withdraws_the_unsaved_reader_generation() {
        let db = VaporStore::open_in_memory("desk").unwrap();
        let selection = fixture(&db);
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute(
                "INSERT OR REPLACE INTO plugin_forum__posts
            SELECT * FROM plugin_forum__posts WHERE id=?1",
                &[selection.post_id.as_str().into()],
            )
            .unwrap();
        assert_eq!(
            db.save_forum_quote(&selection).unwrap(),
            QuoteWrite::Unavailable
        );
    }

    #[test]
    fn bounded_search_pages_advance_across_rows_with_no_match() {
        let db = VaporStore::open_in_memory("desk").unwrap();
        let mut selection = fixture(&db);
        for n in 1..=WINDOW + 1 {
            selection.request_id = format!("{n:032x}");
            selection.comment = if n == 1 { "old match" } else { "" }.into();
            assert_eq!(db.save_forum_quote(&selection).unwrap(), QuoteWrite::Saved);
        }
        let newest = db
            .forum_quotes("desk", "books", "old match", None)
            .unwrap()
            .unwrap();
        assert!(newest.items.is_empty());
        let older = db
            .forum_quotes(
                "desk",
                "books",
                "old match",
                Some(newest.next_before.unwrap()),
            )
            .unwrap()
            .unwrap();
        assert_eq!(older.items.len(), 1);
        assert!(older.next_before.is_none());
    }
}
