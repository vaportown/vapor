// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! When a session goes on with another login, the client copies its conversation. The copy
//! repeats every turn, and what a model wrote about a turn is right for its copy too.
use super::*;
use vapor_search::{SearchError, history::DigestTurn};

impl PartialEq for Attachment {
    /// A copy gives the same file another ID.
    fn eq(&self, other: &Self) -> bool {
        (&self.kind, &self.label) == (&other.kind, &other.label)
    }
}

impl Job<'_> {
    /// Publishes what is known about this turn from an earlier conversation of the session.
    /// It returns false when none of them has the turn, so that a model has to read it.
    pub(super) async fn reuse(
        &self,
        record: &DigestSource,
        generation: u64,
        previous: u64,
    ) -> Result<bool, &'static str> {
        let told = self.told(record).await;
        if told.is_empty() {
            return Ok(false);
        }
        let ours = source(&self.path, &self.history, &self.host, &self.grant, false).await?;
        for (original, text) in told {
            // Two turns can start in the same second, so their words are compared too.
            let theirs = source(&self.path, &self.history, &self.host, &original, false).await;
            if theirs.is_ok_and(|theirs| theirs.segments == ours.segments) {
                self.verify_context(record, generation, previous).await?;
                let record = record.clone();
                let done = self.publish(record, generation, previous, text).await;
                return Ok(matches!(
                    done,
                    Ok(DigestCommit::Applied { .. } | DigestCommit::Cached)
                ));
            }
        }
        Ok(false)
    }

    /// The turns that started when this one did, and what was written about them. The newest
    /// conversation comes first.
    async fn told(&self, record: &DigestSource) -> Vec<(Request, DigestText)> {
        let Authority::Automatic(approval) = &self.authority else {
            return vec![];
        };
        let Some(wrapper) = approval.binding.wrapper.clone() else {
            return vec![];
        };
        let (store, host, task) = (
            self.db.clone(),
            self.host.clone(),
            approval.job.record.clone(),
        );
        let (record, grant) = (record.clone(), self.grant.clone());
        let told = history_op(&self.history, move |db| {
            let earlier = store
                .earlier_chapter_sources(&host, &task, &wrapper, &record.session_id)
                .map_err(SearchError::Store)?;
            let mut told = Vec::new();
            for session in earlier.iter().rev() {
                let Ok(Some(lane)) = db.digest_lane(&host, session) else {
                    continue;
                };
                for (n, turn) in lane.iter().enumerate() {
                    if turn.started_at_secs == record.started_at_secs
                        && let Some(text) = text(&lane, n, record.turn)
                    {
                        let mut original = grant.clone();
                        original.session_id.clone_from(session);
                        original.exchange_id.clone_from(&turn.exchange_id);
                        original.source_revision.clone_from(&turn.source_revision);
                        told.push((original, text));
                    }
                }
                // An older conversation can't say more about the same turn.
                if !told.is_empty() {
                    break;
                }
            }
            Ok(told)
        });
        told.await.unwrap_or_default()
    }
}

/// What the copy of this turn says, as the given turn of its own conversation. Only the last
/// turn of a chapter has the chapter's title and summary.
fn text(lane: &[DigestTurn], n: usize, turn: u64) -> Option<DigestText> {
    let chapter = |last: &DigestTurn| {
        Some(ChapterText {
            title: last.chapter_title.clone()?,
            summary: last.chapter_so_far.clone(),
        })
    };
    let later = lane[n + 1..].iter().take_while(|turn| !turn.starts_chapter);
    let finalized = match lane[..n].last() {
        Some(before) if lane[n].starts_chapter && turn > 1 => Some(chapter(before)?),
        _ => None,
    };
    Some(DigestText {
        short_turn: lane[n].short_turn.clone(),
        chapter: chapter(later.last().unwrap_or(&lane[n]))?,
        finalized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::sessions::tests::{Book, native, task};
    use vapor_proto::{AccountId, NativeSessionCopy, PoolEvent};

    /// Answers like Trail. What it says about a turn is in a file beside it.
    const TRAIL: &str = r#"#!/bin/sh
asked=$(cat)
if [ "$1" = summary-verify ]; then
  count=$(printf %s "$asked" | grep -o '"exchange_id"' | wc -l)
  echo "{\"action\":\"verified\",\"count\":$((count))}"
else
  turn=$(printf %s "$asked" | sed 's/.*"exchange_id":"\([^"]*\)".*/\1/')
  cat "$0.$turn"
fi
"#;

    #[tokio::test]
    async fn no_model_reads_a_turn_again_after_the_session_moved_to_another_login() {
        let book = Book::new();
        let state = &book.state;
        let host = state.host_id().0.clone();
        let db = state.vapor_store().unwrap();
        db.set_auto_summary(&host, "all", 20, 2, 0).unwrap();

        let mut task = task("a");
        task.session_id = Some(SessionId("wrapper".into()));
        let claude = |login| (ProviderKind::Claude, login);
        let first = book.register(&mut task, claude("claude:one"), 1).await;
        book.write(&first, 1, "Search", None);
        book.write(&first, 2, "Found the race", None);
        book.write(&first, 3, "Fix it", Some("Found the race"));
        book.report(&PoolEvent::NativeSessionCopied(NativeSessionCopy {
            session_id: SessionId("wrapper".into()),
            account_id: AccountId("claude:two".into()),
            provider: ProviderKind::Claude,
            from_id: native(1),
            to_id: Some(native(2)),
            copied_at_secs: 4,
            outcome: Default::default(),
        }));
        let copy = book.register(&mut task, claude("claude:two"), 2).await;
        book.report(&PoolEvent::TaskUpdated(task));
        let work = db.next_summary(&host, 5).unwrap().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trail");
        vapor_test_support::write_executable(&path, TRAIL, 0o755);
        let says = |session: &str, first: u64, turn: u64, words: &str| {
            let id = |turn: u64| format!("e_{:024x}", first + turn);
            let answer = json!({
                "action": "ready", "session_id": session, "exchange_id": id(turn),
                "source_revision": format!("{:064x}", first + turn), "turn": turn,
                "member_exchange_ids": [id(turn)], "status": "Completed",
                "previous_exchange_id": (turn > 1).then(|| id(turn - 1)),
                "started_at_secs": turn,
                "segments": [{"prompt": words, "final_reply": "Done."}],
            });
            let file = format!("{}.{}", path.display(), id(turn));
            std::fs::write(file, answer.to_string()).unwrap();
        };
        for turn in 1..=3 {
            says(&first, 0, turn, &format!("Turn {turn}"));
        }

        let summarize = async |turn: u64| {
            let job = Job {
                state,
                db: &db,
                authority: Authority::Automatic(Approval {
                    job: work.clone(),
                    binding: db.task_chapter_binding(&host, "a").unwrap().unwrap(),
                    session: copy.clone(),
                }),
                grant: digest::request(&json!({
                    "session_id": copy, "exchange_id": format!("e_{:024x}", 100 + turn),
                    "source_revision": format!("{:064x}", 100 + turn),
                    "context": "session_chapter_summaries", "retain": "local_summaries",
                    "vendors": ["claude"], "max_microfuel": 2_000_000,
                }))
                .unwrap(),
                path: path.clone(),
                history: history::path(&state.database_path().unwrap()),
                host: host.clone(),
            };
            job.produce(None).await.map(drop)
        };
        // No login is set up here, so a turn that a model has to read waits for one.
        let waits = Err("capacity");
        says(&copy, 100, 1, "Another turn in the same second");
        assert_eq!(summarize(1).await, waits);
        for turn in 1..=3 {
            says(&copy, 100, turn, &format!("Turn {turn}"));
            assert_eq!(summarize(turn).await, Ok(()));
        }
        let lane = |session: &str| -> Vec<_> {
            let turns = book.index.digest_lane(&host, session).unwrap().unwrap();
            let told = turns.into_iter().map(|turn| {
                let chapter = (turn.starts_chapter, turn.chapter_title, turn.chapter_so_far);
                (turn.started_at_secs, turn.short_turn, chapter)
            });
            told.collect()
        };
        assert_eq!(lane(&copy), lane(&first));
        assert_eq!(lane(&copy).len(), 3);

        says(&copy, 100, 4, "Release it");
        assert_eq!(summarize(4).await, waits);
    }
}
