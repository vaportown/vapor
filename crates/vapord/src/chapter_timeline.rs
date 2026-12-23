// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The wrapper's current native conversation is always the authority for a read.
//! Local registrations can add earlier chapters, never an earlier original.

use super::{
    BatchReceipt, Chapter, ChapterBinding, ChapterQuery, DaemonState, Reader, Turn, View, binding,
    lane, verified,
};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use std::{path::PathBuf, time::Duration};
use vapor_proto::chapters::{MAX_EARLIER_BYTES, MAX_EARLIER_CHAPTERS, MAX_EARLIER_SOURCES};

type Selection = (ChapterBinding, String);
type Page = (Reader, BatchReceipt, Option<Vec<Earlier>>);
const CHANGED: &str = "scope_changed";

#[derive(Serialize)]
pub(super) struct Earlier {
    trail_session_id: String,
    source: String,
    chapters: Vec<Chapter>,
    latest_turn: Option<Turn>,
}

async fn sources(
    state: &DaemonState,
    query: &ChapterQuery,
    selected: &Selection,
) -> Result<Vec<String>, &'static str> {
    let Some(wrapper) = query.session_id.as_ref() else {
        return Err(CHANGED);
    };
    if query.timeline.as_ref() != Some(&selected.1)
        || selected.0.wrapper.as_ref() != Some(wrapper)
        || query.host_id != state.host_id().0
    {
        return Err(CHANGED);
    }
    let db = state.vapor_store().map_err(|_| "host_unavailable")?;
    let (host, task, wrapper, sid) = (
        query.host_id.clone(),
        query.task_id.clone(),
        wrapper.clone(),
        selected.1.clone(),
    );
    let mut list =
        crate::blocking::run(move || db.earlier_chapter_sources(&host, &task, &wrapper, &sid))
            .await
            .map_err(|_| "host_unavailable")?
            .map_err(|_| "host_unavailable")?;
    // Search uses the full history. A timeline and its expansions share only the newest sources.
    list.drain(..list.len().saturating_sub(MAX_EARLIER_SOURCES));
    if query.earlier.as_ref().is_some_and(|s| !list.contains(s)) {
        return Err(CHANGED);
    }
    Ok(list)
}

pub(super) async fn check_source(
    state: &DaemonState,
    query: &ChapterQuery,
    earlier: &Selection,
) -> Result<(), &'static str> {
    let Ok(Some(now)) = binding(state, query).await else {
        return Err(CHANGED);
    };
    if now.0 != earlier.0 || !sources(state, query, &now).await?.contains(&earlier.1) {
        return Err(CHANGED);
    }
    Ok(())
}

fn select(query: &ChapterQuery, source: Option<&str>) -> ChapterQuery {
    let mut read = query.clone();
    if query.earlier.as_deref() != source {
        read.expand = None;
    }
    read
}

fn fits(rows: &[Earlier]) -> bool {
    rows.len() <= MAX_EARLIER_SOURCES
        && rows.iter().map(|r| r.chapters.len()).sum::<usize>() <= MAX_EARLIER_CHAPTERS
        && serde_json::to_vec(rows).is_ok_and(|b| b.len() <= MAX_EARLIER_BYTES)
}

pub(super) async fn read(
    state: &DaemonState,
    query: &ChapterQuery,
    selected: &Selection,
    dir: PathBuf,
) -> Result<Page, &'static str> {
    if query.timeline.is_none() {
        let (reader, receipt) = verified(state, query, selected, dir, View::Detail).await?;
        return Ok((reader, receipt, None));
    }
    let list = sources(state, query, selected).await?;
    let current = select(query, None);
    let (reader, receipt) = verified(state, &current, selected, dir.clone(), View::Detail).await?;
    if list.is_empty() {
        return Ok((reader, receipt, Some(vec![])));
    }
    let earlier = prior_within(
        Duration::from_secs(2),
        query.earlier.is_some(),
        collect(state, query, selected, dir.clone(), &list, &receipt),
    )
    .await?;
    if let Some(rows) = earlier {
        return Ok((reader, receipt, Some(rows)));
    }

    // A former source took too long. Never publish the active result that
    // was waiting on it. An explicit earlier expansion cannot reach this path.
    if !matches!(binding(state,query).await,Ok(Some(ref now)) if now==selected) {
        return Err(CHANGED);
    }
    let (fresh, receipt) = verified(state, &current, selected, dir, View::Detail).await?;
    Ok((fresh, receipt, Some(vec![])))
}

async fn prior_within(
    limit: Duration,
    requested: bool,
    read: impl Future<Output = Result<Vec<Earlier>, &'static str>>,
) -> Result<Option<Vec<Earlier>>, &'static str> {
    match tokio::time::timeout(limit, read).await {
        Ok(result) => result.map(Some),
        Err(_) if requested => Err("reader_busy"),
        Err(_) => Ok(None),
    }
}

async fn collect(
    state: &DaemonState,
    query: &ChapterQuery,
    selected: &Selection,
    dir: PathBuf,
    list: &[String],
    active: &BatchReceipt,
) -> Result<Vec<Earlier>, &'static str> {
    // Give newer chapters first claim on the byte and chapter limits.
    let reads = stream::iter(list.iter().rev().cloned())
        .map(|sid| {
            let path = dir.clone();
            async move {
                let requested = query.earlier.as_ref() == Some(&sid);
                let prior = (selected.0.clone(), sid.clone());
                check_source(state, query, &prior).await?;
                let q = select(query, Some(&sid));
                let Ok((reader, receipt)) = verified(state, &q, &prior, path, View::Earlier).await
                else {
                    return if requested { Err(CHANGED) } else { Ok(None) };
                };
                if reader.chapters.is_empty()
                    || q.expand.is_some_and(|first| {
                        !reader
                            .chapters
                            .iter()
                            .any(|chapter| chapter.first_turn == first && chapter.turns.is_some())
                    })
                {
                    return if requested { Err(CHANGED) } else { Ok(None) };
                }
                Ok(Some((
                    Earlier {
                        trail_session_id: sid,
                        source: reader.source,
                        chapters: reader.chapters,
                        latest_turn: reader.latest_turn,
                    },
                    receipt,
                )))
            }
        })
        .buffered(2);
    let mut pages = Vec::new();
    let mut receipts = Vec::new();
    tokio::pin!(reads);
    while let Some(result) = reads.next().await {
        if let Some((page, receipt)) = result? {
            pages.push(page);
            if !fits(&pages) {
                if query.earlier.as_ref() == Some(&receipt.binding.1) {
                    return Err(CHANGED);
                }
                pages.pop();
            } else {
                receipts.push(receipt);
            }
        }
    }
    // The active read can finish before a slower former source. A late
    // exclusion or changed digest must invalidate the combined response.
    for receipt in receipts.iter().chain(std::iter::once(active)) {
        let sid = &receipt.binding.1;
        let Ok(Some(snapshot)) = lane(dir.clone(), query.host_id.clone(), sid.clone()).await else {
            return Err(CHANGED);
        };
        if snapshot.exclusions != receipt.exclusions
            || receipt.check_preview(state, snapshot.key.len()) != super::Freshness::Current
            || (sid != &selected.1 && state.chapter_reads().pending(sid).is_some())
            || snapshot.key.last().map_or(0, |r| r.digest_revision) != receipt.last_revision
        {
            return Err(CHANGED);
        }
    }
    if sources(state, query, selected).await? != list
        || !matches!(binding(state,query).await,Ok(Some(ref now)) if now==selected)
    {
        return Err(CHANGED);
    }
    pages.reverse();
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn twenty_conversations_keep_the_newest_sources_on_the_timeline() {
        use serde_json::json;
        use vapor_proto::{
            AccountId, HandoffReceipt, HostId, PoolEvent, ProviderKind, SessionId, SwapEpoch,
        };

        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("fixture".into()))
            .with_home_dir(dir.path().to_owned());
        let db = state.vapor_store().unwrap();
        let host = &state.host_id().0;
        let mut ids = Vec::new();
        for n in 1..=20 {
            let login = format!("claude:{n}");
            if n > 1 {
                let event = PoolEvent::HandoffCommitted(HandoffReceipt {
                    session_id: SessionId("wrapper".into()),
                    swap_epoch: SwapEpoch(n),
                    from_account: AccountId(format!("claude:{}", n - 1)),
                    to_account: AccountId(login.clone()),
                    to_provider: ProviderKind::Claude,
                    committed_at_secs: 3,
                    reason: None,
                });
                state
                    .record_report(&event, Some("task"), &format!("report/wrapper/{n}"))
                    .unwrap();
            }
            let native = format!("{n:08}-1111-1111-1111-111111111111");
            let task = serde_json::from_value(json!({
                "id":"task", "host_id":host, "session_id":"wrapper", "pid":41,
                "provider":"claude", "account_id":login, "title":"Review", "prompt":"",
                "cwd":"", "project":"books", "rex_session":"", "state":"working",
                "headline":"", "created_at_secs":1, "updated_at_secs":2,
                "facets":{vapor_proto::NATIVE_SESSION_FACET:{
                    "provider":"claude", "id":native, "account_id":login
                }}
            }))
            .unwrap();
            db.upsert_task(&task).unwrap();
            let sid = crate::trail::trail_session_id("claude", &native).unwrap();
            db.remember_chapter_source(host, &task, "same-process", &sid)
                .unwrap();
            ids.push(sid);
        }

        let mut query = ChapterQuery {
            host_id: host.clone(),
            task_id: "task".into(),
            session_id: Some("wrapper".into()),
            timeline: ids.pop(),
            earlier: None,
            expand: None,
            completion_only: false,
        };
        let selected = binding(&state, &query).await.unwrap().unwrap();
        let recent = &ids[ids.len() - MAX_EARLIER_SOURCES..];
        assert_eq!(sources(&state, &query, &selected).await.unwrap(), recent);
        query.expand = Some(1);
        query.earlier = recent.first().cloned();
        assert_eq!(sources(&state, &query, &selected).await.unwrap(), recent);
        query.earlier = ids.first().cloned();
        assert_eq!(sources(&state, &query, &selected).await, Err(CHANGED));
        assert_eq!(
            db.earlier_chapter_sources(host, "task", "wrapper", &selected.1)
                .unwrap(),
            ids
        );
    }

    #[tokio::test]
    async fn slow_prior_reads_do_not_hold_the_active_chapter_or_retarget_an_expansion() {
        let ignored = prior_within(Duration::ZERO, false, std::future::pending()).await;
        assert!(matches!(ignored, Ok(None)));
        let quick = prior_within(Duration::from_secs(1), false, async { Ok(vec![]) }).await;
        assert!(quick.is_ok_and(|rows| rows.is_some_and(|v| v.is_empty())));
        let changed = prior_within(Duration::from_secs(1), false, async { Err(CHANGED) }).await;
        assert!(matches!(changed, Err(CHANGED)));
        let expanded = prior_within(Duration::ZERO, true, std::future::pending()).await;
        assert!(matches!(expanded, Err("reader_busy")));
    }

    fn page(count: usize) -> Earlier {
        Earlier {
            trail_session_id: "claude:82ad9c90e8efc1122ff0194a".into(),
            source: "supplied_digests".into(),
            chapters: (1..=count)
                .map(|n| Chapter {
                    first_turn: n as u32,
                    last_turn: n as u32,
                    title: None,
                    summary: "One".into(),
                    turns: None,
                })
                .collect(),
            latest_turn: None,
        }
    }

    #[test]
    fn previous_chapters_share_the_source_count_and_serialized_byte_limits() {
        assert!(fits(&[page(MAX_EARLIER_CHAPTERS)]));
        assert!(!fits(&[page(MAX_EARLIER_CHAPTERS), page(1)]));
        assert!(fits(
            &(0..MAX_EARLIER_SOURCES)
                .map(|_| page(1))
                .collect::<Vec<_>>()
        ));
        assert!(!fits(
            &(0..=MAX_EARLIER_SOURCES)
                .map(|_| page(1))
                .collect::<Vec<_>>()
        ));
        let mut rows = vec![page(1)];
        let free = MAX_EARLIER_BYTES - serde_json::to_vec(&rows).unwrap().len();
        rows[0].chapters[0].summary.push_str(&"a".repeat(free));
        assert!(fits(&rows));
        rows[0].chapters[0].summary.push('b');
        assert!(!fits(&rows));
    }

    #[test]
    fn the_current_conversation_never_receives_an_earlier_expansion_number() {
        let wire: serde_json::Value = serde_json::from_str(include_str!(
            "../../vapor-proto/fixtures/session-timeline-v1.json"
        ))
        .unwrap();
        let request: ChapterQuery = serde_json::from_value(wire["expand_query"].clone()).unwrap();
        assert_eq!(select(&request, None).expand, None);
        assert_eq!(select(&request, request.timeline.as_deref()).expand, None);
        assert_eq!(select(&request, request.earlier.as_deref()).expand, Some(1));
        let active = ChapterQuery {
            earlier: None,
            ..request
        };
        assert_eq!(select(&active, None).expand, Some(1));
        assert_eq!(select(&active, Some("other")).expand, None);
    }
}
