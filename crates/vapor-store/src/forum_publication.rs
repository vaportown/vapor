// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local receipt identifies one author and one publication, including
//! replies. Only the ordinary Forum post and thread enter replication.

use super::{
    VaporStore, forum_mutation, forum_post_from_row, history::chapter_binding_from,
    scrub_text_secrets,
};
use sha2::{Digest, Sha256};
use vapor_proto::{
    ForumPost, ProviderKind, TaskRecord, TaskState,
    panel::{Publication, PublicationReceipt},
    valid_forum_post_id,
};

fn digest(value: &impl serde::Serialize) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|_| "Invalid Forum input")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn byline(actor: &str, provider: ProviderKind) -> String {
    format!("{} · {}", provider.as_str(), &actor[..16])
}

/// Only expose the post after matching this request and the authenticated
/// session's byline. A receipt for another post must not become a pin target.
pub fn confirmed_forum_post(
    input: &Publication,
    wrapper: &str,
    receipt: PublicationReceipt,
) -> Option<ForumPost> {
    let actor = digest(&(
        &input.subject,
        wrapper,
        receipt.provider,
        receipt.session_created_at_secs,
    ))
    .ok()?;
    let post = receipt.post;
    (!wrapper.is_empty()
        && input.valid()
        && input.subject == receipt.subject
        && input.request_id == receipt.request_id
        && valid_forum_post_id(&post.id)
        && valid_forum_post_id(&post.thread_id)
        && post.project == input.project
        && post.author == byline(&actor, receipt.provider)
        && post.body == input.body_md
        && post.facets.is_empty()
        && input
            .thread_id
            .as_ref()
            .is_none_or(|t| t == &post.thread_id))
    .then_some(post)
}

impl VaporStore {
    /// The daemon supplies the authenticated wrapper and its current task.
    /// Recheck the stored binding in the same transaction as the post.
    // spec[impl forum.page.rich]
    pub fn session_forum_post(
        &self,
        task: &TaskRecord,
        wrapper: &str,
        input: &Publication,
        now: u64,
    ) -> Result<ForumPost, String> {
        let subject = &input.subject;
        let host = subject.host_id.as_str();
        let project = input.project.as_str();
        let title = input.title.as_deref().unwrap_or_default();
        if !input.valid()
            || wrapper.is_empty()
            || task.session_id.as_ref().map(|s| s.0.as_str()) != Some(wrapper)
            || task.host_id.as_ref().map(|h| h.0.as_str()) != Some(host)
            || task.id != subject.id
            || task.project != project
            || matches!(task.state, TaskState::Exited | TaskState::Failed)
            || [project, title, &input.body_md]
                .iter()
                .any(|s| scrub_text_secrets(s).1 != 0)
        {
            return Err("Invalid Forum publication".into());
        }
        let actor = digest(&(subject, wrapper, task.provider, task.created_at_secs))?;
        let author = byline(&actor, task.provider);
        let fingerprint = digest(&(&actor, input))?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        forum_mutation(&mut inner, |guard| {
            let db = &guard.conn;
            let bound = chapter_binding_from(db, guard.clock.device_hex16(), host, &task.id)?;
            if !bound.is_some_and(|b| {
                b.provider == task.provider.as_str()
                    && b.wrapper.as_deref() == Some(wrapper)
                    && b.project == project
            }) || db.query_cached(
                "SELECT 1 FROM core_tasks WHERE id=?1 AND deleted=0
                 AND json_extract(record_json,'$.host_id')=?2
                 AND json_extract(record_json,'$.created_at_secs')=?3
                 AND json_extract(record_json,'$.state') IN ('launching','working','waiting','idle')",
                &[task.id.as_str().into(), host.into(), task.created_at_secs.into()],
            )?.is_empty() {
                return Err("The Forum session changed".into());
            }
            db.exec_batch(
                "CREATE TABLE IF NOT EXISTS _vapor_forum_publications(
                    host TEXT NOT NULL, request_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
                    post_id TEXT NOT NULL UNIQUE, post_hash TEXT NOT NULL,
                    PRIMARY KEY(host, request_id)
                ) WITHOUT ROWID;",
            )?;
            let key = input.request_id.as_str();
            let rows = db.query_cached(
                "SELECT fingerprint, post_id, post_hash FROM _vapor_forum_publications WHERE host=?1 AND request_id=?2",
                &[host.into(), key.into()],
            )?;
            if let Some(saved) = rows.first() {
                if saved.get_string(0) != fingerprint {
                    return Err("Conflicting Forum publication".into());
                }
                // A removed or changed post cannot be returned or recreated by retrying.
                let posts = db.query_cached(
                    "SELECT p.id,p.thread_id,t.project,p.author,p.body,p.created_at_secs
                     FROM plugin_forum__posts p JOIN plugin_forum__threads t
                     ON t.id=p.thread_id AND t.project=p.project
                     WHERE p.id=?1 AND t.project=?2 AND p.author=?3 AND p.body=?4
                     AND ((?5='' AND t.title=?6) OR t.id=?5)",
                    &[
                        saved.get_string(1).into(),
                        project.into(),
                        author.as_str().into(),
                        input.body_md.as_str().into(),
                        input.thread_id.as_deref().unwrap_or_default().into(),
                        title.into(),
                    ],
                )?;
                let post = posts
                    .into_iter()
                    .next()
                    .map(forum_post_from_row)
                    .ok_or("Previous Forum publication changed")?;
                if digest(&post)? != saved.get_string(2) {
                    return Err("Previous Forum publication changed".into());
                }
                return Ok(post);
            }
            let (_, post) = Self::append_forum_post(
                guard,
                project,
                input.thread_id.as_deref(),
                title,
                &author,
                &input.body_md,
                now,
            )?;
            guard.conn.execute_cached(
                "INSERT INTO _vapor_forum_publications(host, request_id, fingerprint, post_id, post_hash)
                 VALUES(?1,?2,?3,?4,?5)",
                &[host.into(), key.into(), fingerprint.into(), post.id.as_str().into(), digest(&post)?.into()],
            )?;
            Ok(post)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{
        HostId, ProviderKind, SessionId,
        panel::{Kind, Subject},
    };

    fn sample() -> (TaskRecord, Publication) {
        let mut task = crate::tests::sample_task("harbor", "Trip", 1_765_000_001);
        task.host_id = Some(HostId("fixture".into()));
        task.session_id = Some(SessionId("wrapper".into()));
        let input = Publication {
            subject: Subject {
                id: task.id.clone(),
                host_id: "fixture".into(),
                kind: Kind::Session,
            },
            request_id: "a".repeat(32),
            project: task.project.clone(),
            title: Some("Harbor".into()),
            thread_id: None,
            body_md: "# Quiet cove\n\n**Low tide** at the *harbor*.".into(),
        };
        (task, input)
    }

    // spec[verify forum.page.rich]
    #[test]
    fn an_acknowledgement_lost_across_restart_does_not_duplicate_a_thread_or_reply() {
        let fixture = crate::mission_shadow::tests::Fixture::new();
        let path = fixture.path();
        let open = || VaporStore::open(&path, "fixture").unwrap();
        let (task, mut input) = sample();
        let db = open();
        db.upsert_task(&task).unwrap();
        let first = db
            .session_forum_post(&task, "wrapper", &input, 100)
            .unwrap();
        assert_eq!(first.body, input.body_md);
        assert!(first.author.starts_with("claude · ") && !first.author.contains("wrapper"));
        drop(db);
        let db = open();
        let replay = db
            .session_forum_post(&task, "wrapper", &input, 101)
            .unwrap();
        assert_eq!(first.id, replay.id);
        assert_eq!(first.created_at_secs, replay.created_at_secs);
        input.body_md.push_str("\n\nMeet at noon.");
        assert!(
            db.session_forum_post(&task, "wrapper", &input, 102)
                .is_err()
        );
        input.title = None;
        input.thread_id = Some(first.thread_id.clone());
        assert!(
            db.session_forum_post(&task, "wrapper", &input, 103)
                .is_err()
        );
        input.request_id = "b".repeat(32);
        let reply = db
            .session_forum_post(&task, "wrapper", &input, 104)
            .unwrap();
        assert_eq!(reply.thread_id, first.thread_id);
        assert_eq!(reply.author, first.author);
        assert_ne!(reply.id, first.id);
        assert_eq!(
            db.session_forum_post(&task, "wrapper", &input, 105)
                .unwrap()
                .id,
            reply.id
        );
        let saved = db.forum_snapshot("vapor").unwrap();
        assert_eq!((saved.posts.len(), saved.threads.len()), (2, 1));
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute_cached(
                "UPDATE plugin_forum__posts SET body='replaced' WHERE id=?1",
                &[reply.id.as_str().into()],
            )
            .unwrap();
        assert!(
            db.session_forum_post(&task, "wrapper", &input, 106)
                .is_err()
        );
        assert_eq!(db.forum_snapshot("vapor").unwrap().posts.len(), 2);
    }

    #[test]
    fn replacement_and_misdirected_receipts_cannot_change_the_pin_target() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let (task, input) = sample();
        db.upsert_task(&task).unwrap();
        let publish = || db.session_forum_post(&task, "wrapper", &input, 101);
        let post = publish().unwrap();
        let receipt = PublicationReceipt {
            subject: input.subject.clone(),
            request_id: input.request_id.clone(),
            provider: task.provider,
            session_created_at_secs: task.created_at_secs,
            post: post.clone(),
        };
        let checked = |r| confirmed_forum_post(&input, "wrapper", r);
        assert_eq!(checked(receipt.clone()), Some(post.clone()));
        assert!(confirmed_forum_post(&input, "other", receipt.clone()).is_none());
        for change in ["host", "task", "key", "session", "author", "thread", "body"] {
            let mut bad = receipt.clone();
            match change {
                "host" => bad.subject.host_id.push('x'),
                "task" => bad.subject.id.push('x'),
                "key" => bad.request_id = "d".repeat(32),
                "session" => bad.session_created_at_secs += 1,
                "author" => bad.post.author = "Owner".into(),
                "thread" => bad.post.thread_id = "other/id".into(),
                _ => bad.post.body.push('x'),
            }
            assert!(checked(bad).is_none());
        }
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute_cached(
                "UPDATE plugin_forum__posts SET created_at_secs=102 WHERE id=?1",
                &[post.id.as_str().into()],
            )
            .unwrap();
        assert!(publish().is_err());
        assert_eq!(db.forum_snapshot("vapor").unwrap().posts.len(), 1);
    }

    #[test]
    fn the_live_wrapper_and_persisted_conversation_must_agree_before_publication_or_replay() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let (task, input) = sample();
        let publish = |task: &TaskRecord, body: &Publication| {
            db.session_forum_post(task, "wrapper", body, 123)
        };
        assert!(publish(&task, &input).is_err());
        db.upsert_task(&task).unwrap();
        assert!(db.session_forum_post(&task, "other", &input, 123).is_err());
        for change in ["kind", "host", "project", "subject", "title", "body", "id"] {
            let mut bad = input.clone();
            match change {
                "kind" => bad.subject.kind = Kind::Mission,
                "host" => bad.subject.host_id = "other".into(),
                "project" => bad.project = "other".into(),
                "subject" => bad.subject.id = "other".into(),
                "title" => bad.title = Some("misleading\u{202e}text".into()),
                "body" => bad.body_md = "-----BEGIN PRIVATE KEY-----".into(),
                _ => bad.request_id = "X".repeat(32),
            }
            assert!(publish(&task, &bad).is_err());
        }
        let (_, foreign) = db
            .forum_post("another", None, "Other", "Reader", "Hello", 88)
            .unwrap();
        let mut wrong = input.clone();
        wrong.title = None;
        wrong.thread_id = Some(foreign.thread_id);
        assert!(publish(&task, &wrong).is_err());
        assert!(db.forum_snapshot("vapor").unwrap().posts.is_empty());
        publish(&task, &input).unwrap();
        for (i, change) in ["wrapper", "provider", "project", "created", "ended"]
            .into_iter()
            .enumerate()
        {
            let mut next = task.clone();
            next.updated_at_secs += i as u64 + 1;
            match change {
                "wrapper" => next.session_id = Some(SessionId("changed".into())),
                "provider" => next.provider = ProviderKind::Codex,
                "project" => next.project = "changed".into(),
                "created" => next.created_at_secs -= 1,
                _ => next.state = TaskState::Exited,
            }
            db.upsert_task(&next).unwrap();
            assert!(publish(&task, &input).is_err(), "{change}");
            let mut fresh = input.clone();
            fresh.request_id = "b".repeat(32);
            assert!(publish(&task, &fresh).is_err(), "{change}");
        }
        assert_eq!(db.forum_snapshot("vapor").unwrap().posts.len(), 1);
    }
}
