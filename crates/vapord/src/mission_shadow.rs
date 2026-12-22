// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The removed mission actor's worker. Chapter summaries are still declared below it.

use crate::state::DaemonState;

#[path = "mission_executor.rs"]
mod executor;
pub(crate) use executor::digest::generate;

pub(crate) fn start(_: &DaemonState) -> Result<Option<tokio::task::JoinHandle<()>>, String> {
    Ok(None)
}

/// The removed actor's files still hold the summary chain. This runs its stored half
/// with the actor off: a finished turn is queued, paid for, and given a chapter.
#[cfg(test)]
mod tests {
    use serde_json::json;
    use vapor_events::{Append, Class, EventType, Subject, Timestamp, Trust};
    use vapor_search::{SearchIndex, history};
    use vapor_store::{
        VaporStore,
        mission_effects::{
            automatic::Approval,
            digest::{self, Measured, Reserved},
        },
    };

    #[test]
    fn a_finished_turn_gets_a_chapter_with_a_summary() {
        const HOST: &str = "local-host";
        const SESSION: &str = "claude:0123456789abcdef01234567";
        const EXCHANGE: &str = "e_0123456789abcdef01234567";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vapor.db");
        let db = VaporStore::open(&path, HOST).unwrap();
        db.set_auto_summary(HOST, "all", 20, 2, 10).unwrap();
        db.upsert_task(
            &serde_json::from_value(json!({
                "id": "task", "prompt": "review", "title": "review", "provider": "claude",
                "cwd": "/fixture", "project": "fixture", "rex_session": "s",
                "session_id": "wrapper", "host_id": HOST, "state": "idle", "headline": "",
                "created_at_secs": 11, "updated_at_secs": 12
            }))
            .unwrap(),
        )
        .unwrap();
        db.append_event(&Append {
            id: None,
            source: "test".into(),
            event_type: EventType::parse("session.updated").unwrap(),
            class: Class::State,
            time: Timestamp::from_secs(12),
            received: Timestamp::from_secs(12),
            host: HOST.into(),
            subject: Subject::parse("session/task").unwrap(),
            refs: Default::default(),
            cause: None,
            depth: 0,
            trust: Trust::Internal,
            data: json!({}),
        })
        .unwrap();

        let job = db.next_summary(HOST, 13).unwrap().expect("a queued turn");
        let approval = Approval {
            binding: db.task_chapter_binding(HOST, "task").unwrap().unwrap(),
            session: SESSION.into(),
            job,
        };
        let grant = digest::request(&json!({
            "session_id": SESSION, "exchange_id": EXCHANGE, "source_revision": "a".repeat(64),
            "context": "session_chapter_summaries", "retain": "local_summaries",
            "vendors": ["claude"], "max_microfuel": 2_000_000
        }))
        .unwrap();
        let source = history::DigestSource {
            session_id: SESSION.into(),
            exchange_id: EXCHANGE.into(),
            source_revision: "a".repeat(64),
            previous_exchange_id: None,
            member_exchange_ids: vec![EXCHANGE.into()],
            local_status: None,
            started_at_secs: 11,
            turn: 1,
            project: None,
        };
        let index = SearchIndex::open_history(&history::path(&path), true).unwrap();
        let history::DigestState::Ready {
            generation,
            expected_previous_revision,
            ..
        } = index.prepare_digest(HOST, &source).unwrap()
        else {
            panic!("the first turn has nothing to wait for");
        };
        let lineage = (generation, expected_previous_revision);
        let quote = db.summary_capacity(HOST, 13).unwrap();
        let reserved = db
            .reserve_summary(
                (&approval, &grant),
                lineage,
                ("claude-sonnet-4", "low"),
                quote,
                14,
                |_, _| Ok(Some(())),
            )
            .unwrap();
        assert!(matches!(reserved, Reserved::Granted));
        let cost = Measured {
            microfuel: 100,
            basis: "fixture",
        };
        assert!(db.charge_summary(HOST, &grant, lineage, cost, 15).unwrap());
        let commit = db
            .with_summary_approval(&approval, 16, || {
                let text = history::DigestText {
                    short_turn: "Fixed the failing login test".into(),
                    chapter: history::ChapterText {
                        title: "Login repair".into(),
                        summary: "The login test passes again.".into(),
                    },
                    finalized: None,
                };
                index.commit_digest(HOST, &source, lineage.0, lineage.1, text)
            })
            .unwrap()
            .expect("the person's permission still holds")
            .unwrap();
        assert!(matches!(commit, history::DigestCommit::Applied { .. }));

        let lane = index.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(lane[0].chapter_title.as_deref(), Some("Login repair"));
        // The next turn is handed the stored summary of this chapter.
        let next = history::DigestSource {
            exchange_id: "e_111111111111111111111111".into(),
            member_exchange_ids: vec!["e_111111111111111111111111".into()],
            previous_exchange_id: Some(EXCHANGE.into()),
            turn: 2,
            ..source
        };
        let history::DigestState::Ready {
            current_chapter_summary,
            ..
        } = index.prepare_digest(HOST, &next).unwrap()
        else {
            panic!("the second turn follows the first");
        };
        assert!(
            current_chapter_summary
                .unwrap()
                .contains("The login test passes again.")
        );
    }
}
