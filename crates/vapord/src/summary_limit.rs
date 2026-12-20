// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Advance past a confirmed turn limit only when a later turn is waiting.
//! This is a local status, never a response, an excerpt or an expense.
use super::*;

pub(super) const NO_CHAPTER: &str = "The first turn has no generated summary.";
const ABOVE_LIMIT: &str = "Summary unavailable. This turn exceeds the helper fuel limit.";

pub(super) fn retained_chapter(
    last: Option<history::DigestTurn>,
    previous: u64,
) -> Result<ChapterText, &'static str> {
    match last {
        Some(last) if last.revision == previous => Ok(ChapterText {
            title: last.chapter_title.ok_or("source")?,
            summary: last.chapter_so_far,
        }),
        None if previous == 0 => Ok(ChapterText {
            title: "Summary unavailable".into(),
            summary: NO_CHAPTER.into(),
        }),
        _ => Err("source"),
    }
}

pub(super) fn chapter_input(chapter: &str) -> &str {
    match chapter {
        NO_CHAPTER => "",
        other => other,
    }
}

// Trust only a ready turn or a verified local status. An interruption must
// not strand the next completed turn behind it. Live, suppressed or unrelated
// successors cannot end the retry window for a single expensive turn.
fn waiting(
    next: &Value,
    sid: &str,
    id: &str,
    previous: &DigestSource,
    since: u64,
    now: u64,
) -> bool {
    automatic::outcome(next).is_some()
        && next["session_id"] == sid
        && next["exchange_id"] == id
        && id != previous.exchange_id
        && next["turn"] == previous.turn + 1
        && next["previous_exchange_id"] == previous.exchange_id
        && next["started_at_secs"]
            .as_u64()
            .is_some_and(|at| since < at && at <= now)
        && next["source_revision"]
            .as_str()
            .is_some_and(vapor_proto::session_approval::valid_checkpoint_witness)
}

impl Job<'_> {
    // spec[impl summary.turn.automatic]
    pub(super) async fn note_estimate_limit(
        &self,
        next_id: &str,
        record: DigestSource,
        generation: u64,
        previous: u64,
    ) -> Result<Publication, &'static str> {
        let Authority::Automatic(approval) = &self.authority else {
            return Err("withdrawn");
        };
        let sid = &self.grant.session_id;
        let request = json!({
            "session_id": sid, "exchange_id": next_id,
            "metadata_only": true, "terminal_status": true,
        });
        let next = trail(&self.path, "summary-input", &request)
            .await
            .ok_or(automatic::QUOTE_EXCEEDED)?;
        if !waiting(
            &next,
            sid,
            next_id,
            &record,
            approval.job.policy.since,
            DaemonState::now_secs(),
        ) {
            return Err(automatic::QUOTE_EXCEEDED);
        }
        // Keep a real chapter intact. The next helper gets only its actual
        // summary or empty context. No part of the unsent turn is copied.
        let text = DigestText {
            short_turn: ABOVE_LIMIT.into(),
            chapter: self.local_chapter(previous).await?,
            finalized: None,
        };
        self.verify_context(&record, generation, previous).await?;
        if !automatic::current(self.state, approval).await {
            return Err("withdrawn");
        }
        let approval = approval.clone();
        let grant = self.grant.clone();
        let store = self.db.clone();
        let host = self.host.clone();
        let committed = history_op(&self.history, move |db| {
            store
                .with_unreserved_summary(
                    &approval,
                    &grant,
                    (generation, previous),
                    DaemonState::now_secs(),
                    || db.commit_digest(&host, &record, generation, previous, text),
                )
                .map_err(vapor_search::SearchError::Store)?
                .unwrap_or(Ok(DigestCommit::Withheld))
        })
        .await?;
        match committed {
            DigestCommit::Cached => Ok(Publication::Cached),
            DigestCommit::Applied { .. } => Ok(Publication::EstimateLimit),
            DigestCommit::Stale => Err("source"),
            DigestCommit::Withheld => Err(automatic::QUOTE_EXCEEDED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec[verify summary.turn.automatic]
    #[test]
    fn only_a_verified_terminal_successor_after_consent_can_advance_the_lane() {
        let previous = DigestSource {
            session_id: "claude:0123456789abcdef01234567".into(),
            exchange_id: "first".into(),
            source_revision: "a".repeat(64),
            turn: 1,
            previous_exchange_id: None,
            member_exchange_ids: vec!["first".into()],
            local_status: None,
            started_at_secs: 12,
            project: None,
        };
        let next = json!({
            "session_id":previous.session_id,"exchange_id":"next","turn":2,
            "previous_exchange_id":"first","source_revision":"b".repeat(64),
            "started_at_secs":18,"status":"Completed","action":"ready"
        });
        let eligible = |v: &Value| waiting(v, &previous.session_id, "next", &previous, 10, 20);
        assert!(eligible(&next));
        for (action, status) in [
            ("terminal", "Interrupted"),
            ("terminal", "Failed"),
            ("oversized", "Completed"),
        ] {
            let mut local = next.clone();
            local["action"] = json!(action);
            local["status"] = json!(status);
            assert!(eligible(&local));
            local["segments"] = json!([]);
            assert!(!eligible(&local));
        }
        for (field, invalid) in [
            ("action", json!("suppress")),
            ("action", json!("unavailable")),
            ("status", json!("Interrupted")),
            ("status", json!("Working")),
            ("turn", json!(3)),
            ("turn", json!(1)),
            ("session_id", json!("different")),
            ("exchange_id", json!("other")),
            ("previous_exchange_id", json!("mismatch")),
            ("source_revision", json!("missing")),
            ("source_revision", json!("x".repeat(64))),
            ("segments", json!([])),
            ("started_at_secs", json!(10)),
            ("started_at_secs", json!(21)),
        ] {
            let mut changed = next.clone();
            changed[field] = invalid;
            assert!(!eligible(&changed), "{field}");
        }
        assert!(!waiting(
            &next,
            &previous.session_id,
            "first",
            &previous,
            10,
            20
        ));
    }

    // spec[verify summary.turn.automatic] spec[verify summary.chapter.context]
    #[test]
    fn status_unlocks_the_next_digest_without_becoming_its_context() {
        const HOST: &str = "local";
        let db = SearchIndex::open_in_memory().unwrap();
        let source = |n: u64| DigestSource {
            session_id: "codex:0123456789abcdef01234567".into(),
            exchange_id: format!("e_{n:024x}"),
            source_revision: format!("{n:064x}"),
            turn: n,
            previous_exchange_id: (n > 1).then(|| format!("e_{:024x}", n - 1)),
            member_exchange_ids: vec![format!("e_{n:024x}")],
            local_status: None,
            started_at_secs: n,
            project: None,
        };
        let first = source(1);
        let next = source(2);
        let DigestState::Ready { generation, .. } = db.prepare_digest(HOST, &first).unwrap() else {
            panic!("missing first turn")
        };
        assert!(matches!(
            db.prepare_digest(HOST, &next).unwrap(),
            DigestState::PendingPredecessor
        ));
        let text = DigestText {
            short_turn: ABOVE_LIMIT.into(),
            chapter: retained_chapter(None, 0).unwrap(),
            finalized: None,
        };
        let DigestCommit::Applied { revision } =
            db.commit_digest(HOST, &first, generation, 0, text).unwrap()
        else {
            panic!("local status was not committed")
        };
        assert!(matches!(
            db.prepare_digest(HOST, &first).unwrap(),
            DigestState::Cached
        ));
        let DigestState::Ready {
            expected_previous_revision,
            current_chapter_summary,
            ..
        } = db.prepare_digest(HOST, &next).unwrap()
        else {
            panic!("status stranded an affordable turn")
        };
        assert_eq!(expected_previous_revision, revision);
        assert_eq!(chapter_input(&current_chapter_summary.unwrap()), "");
        let lane = db.digest_lane(HOST, &first.session_id).unwrap().unwrap();
        assert_eq!(lane.len(), 1);
        assert_eq!(lane[0].short_turn, ABOVE_LIMIT);
    }

    // spec[verify summary.chapter.context]
    #[test]
    fn status_is_not_chapter_content_and_the_original_remains_available() {
        let latest = "The previous turn published the changes.";
        let prior = || history::DigestTurn {
            turn: 1,
            exchange_id: "first".into(),
            source_revision: "a".repeat(64),
            revision: 2,
            previous_revision: 0,
            starts_chapter: true,
            started_at_secs: 12,
            short_turn: "Published changes.".into(),
            chapter_title: Some("Release".into()),
            chapter_so_far: latest.into(),
        };
        let kept = retained_chapter(Some(prior()), 2).unwrap();
        assert_eq!(kept.title, "Release");
        assert_eq!(chapter_input(&kept.summary), latest);
        assert!(retained_chapter(Some(prior()), 3).is_err());
        assert!(retained_chapter(None, 2).is_err());
        assert_eq!(
            chapter_input(&retained_chapter(None, 0).unwrap().summary),
            ""
        );
        assert!(ABOVE_LIMIT.starts_with("Summary unavailable."));
        assert!(vapor_proto::chapters::has_original(ABOVE_LIMIT));
        assert!(!ABOVE_LIMIT.contains("Excerpt"));
        let result = "original response ".repeat(20);
        for status in [ABOVE_LIMIT, NO_CHAPTER] {
            assert!(vapor_proto::missions::usable_summary(status, &result).is_none());
        }
    }
}
