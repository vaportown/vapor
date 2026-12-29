// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Sends the screen's state once, then what changes.

use super::read;
use super::recent::{Eyes, News};
use crate::events_v2::Guard;
use crate::http::Peer;
use crate::state::DaemonState;
use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use std::{collections::HashSet, convert::Infallible, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};
use vapor_proto::home::{FORMAT, Home, HomeChange, HomeEvent};

/// Changes that arrive together travel together.
const SETTLE: Duration = Duration::from_millis(12);
/// While changes keep arriving, the daemon looks no more often than this.
const PACE: Duration = Duration::from_millis(50);

#[derive(serde::Deserialize)]
pub(super) struct Ask {
    format: u32,
}

pub(super) async fn open(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    headers: HeaderMap,
    Query(ask): Query<Ask>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    if let Some(refused) = crate::http::local_person_refusal(&state, &guard, &headers, peer) {
        return refused;
    }
    if ask.format != FORMAT {
        return StatusCode::UPGRADE_REQUIRED.into_response();
    }
    // A daemon that stops waits until its answers have ended, and a screen stays open for days.
    let mut closing = state.event_log().closing();
    let stops = async move {
        let _ = closing.wait_for(|closing| *closing).await;
    };
    let feed = Feed::new(state, peer.map(|peer| peer.named_by(&headers)));
    let id = feed.eyes.feed.clone();
    let lines = futures_util::stream::unfold(feed, |mut feed| async move {
        let mut line = serde_json::to_vec(&feed.next().await?).ok()?;
        line.push(b'\n');
        Some((Ok::<_, Infallible>(Bytes::from(line)), feed))
    });
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
            (
                axum::http::HeaderName::from_static("x-vapor-feed"),
                id.as_str(),
            ),
        ],
        Body::from_stream(lines.take_until(stops)),
    )
        .into_response()
}

/// One open screen.
///
/// The connection asks for the next event when it has room for one. So a screen that reads
/// slowly has no queue here: it gets one change that covers everything it missed. The
/// connection drops this when the screen closes.
pub(super) struct Feed {
    wake: watch::Receiver<u64>,
    /// These hold the words and the live lines of what is in view, so `sent` has none.
    eyes: Eyes,
    state: DaemonState,
    sent: Option<Home>,
    looked: Instant,
}

impl Feed {
    pub(super) fn new(state: DaemonState, screen: Option<Peer>) -> Self {
        Self {
            wake: state.home_signal().subscribe(),
            eyes: Eyes::new(&state, screen),
            state,
            sent: None,
            looked: Instant::now(),
        }
    }

    /// Waits until the screen differs from what was sent last.
    pub(super) async fn next(&mut self) -> Option<HomeEvent> {
        loop {
            if let Some(sent) = &mut self.sent {
                tokio::select! {
                    changed = self.wake.changed() => changed.ok()?,
                    // Even on a quiet machine, the last closed session ages out of the row.
                    () = tokio::time::sleep_until(self.looked + Duration::from_secs(60)),
                        if sent.recently_closed > 0 => {},
                    News { recent, live } = self.eyes.news() => {
                        if recent.is_empty() && live.is_empty() {
                            continue;
                        }
                        sent.version += 1;
                        return Some(HomeEvent::Change(Box::new(HomeChange {
                            version: sent.version,
                            recent,
                            live,
                            ..HomeChange::default()
                        })));
                    },
                }
                let settled = Instant::now() + SETTLE;
                tokio::time::sleep_until(settled.max(self.looked + PACE)).await;
            }
            // Before it reads, so that a change during the read brings it back here.
            self.wake.borrow_and_update();
            self.looked = Instant::now();
            let state = self.state.clone();
            let mut home = crate::blocking::run(move || read(&state)).await.ok()?;
            // Withdraw the old reason with the new request, even during a slow read.
            home.recent = self.eyes.clear_moved();
            let live = self.eyes.sessions(&home.sessions);
            let mut event = event(self.sent.as_ref(), &mut home);
            if event.is_none() && !live.is_empty() {
                event = Some(HomeEvent::Change(Box::new(HomeChange {
                    version: home.version,
                    ..HomeChange::default()
                })));
            }
            if let Some(mut event) = event {
                match &mut event {
                    HomeEvent::All(all) => {
                        all.recent.extend(self.eyes.all());
                        all.live = self.eyes.all_live();
                    }
                    HomeEvent::Change(change) => {
                        // Removing a session already removes its words.
                        let gone = &change.gone;
                        self.eyes.forget(gone);
                        change.recent.retain(|r| !gone.contains(&r.session));
                        change.live = live;
                    }
                }
                home.recent.clear();
                self.sent = Some(home);
                return Some(event);
            }
        }
    }
}

/// What brings a screen from `last` to `next`, or nothing when they show the same.
pub(super) fn event(last: Option<&Home>, next: &mut Home) -> Option<HomeEvent> {
    next.version = last.map_or(0, |last| last.version) + 1;
    match last {
        Some(last) if !lost_a_chapter(last, next) => last
            .change_to(next)
            .map(|change| HomeEvent::Change(Box::new(change))),
        _ => Some(HomeEvent::All(Box::new(next.clone()))),
    }
}

/// A change can't take a chapter away from a session that stays. Withdrawn text has to leave
/// the screen, so the whole state travels again.
fn lost_a_chapter(last: &Home, next: &Home) -> bool {
    let open: HashSet<_> = next.sessions.iter().map(|s| s.id.as_str()).collect();
    let kept: HashSet<_> = next
        .chapters
        .iter()
        .map(|c| (c.session.as_str(), c.number))
        .collect();
    last.chapters.iter().any(|c| {
        open.contains(c.session.as_str()) && !kept.contains(&(c.session.as_str(), c.number))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::recent::tests::Bed;
    use crate::home::sessions::tests::{shown, task};
    use crate::home::touch;
    use axum::http::Request;
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;
    use vapor_proto::home::Chapter;
    use vapor_proto::settings::Setting;

    fn daemon() -> DaemonState {
        DaemonState::new(RoutingPolicy::default(), None, None)
    }

    fn put(state: &DaemonState, id: &str, title: &str) {
        let mut task = task(id);
        task.title = title.into();
        state.hold_tasks().upsert(task);
        touch(state);
    }

    async fn change(feed: &mut Feed) -> HomeChange {
        match feed.next().await {
            Some(HomeEvent::Change(change)) => *change,
            other => panic!("expected a change, got {other:?}"),
        }
    }

    /// Nothing more is sent, however long the screen stays open.
    async fn quiet(feed: &mut Feed) -> bool {
        let hour = Duration::from_secs(3600);
        tokio::time::timeout(hour, feed.next()).await.is_err()
    }

    // [screen.way-back]
    #[tokio::test(start_paused = true)]
    async fn a_quiet_screen_rechecks_the_last_closed_session() {
        let mut feed = Feed::new(daemon(), None);
        assert!(matches!(feed.next().await, Some(HomeEvent::All(_))));
        // The screen still has yesterday's count. No session event wakes this feed.
        feed.sent.as_mut().unwrap().recently_closed = 1;
        let next = tokio::time::timeout(Duration::from_secs(120), change(&mut feed))
            .await
            .unwrap();
        assert_eq!(next.recently_closed, Some(0));
        assert!(quiet(&mut feed).await);
    }

    #[tokio::test(start_paused = true)]
    async fn changes_that_arrive_together_travel_together() {
        let state = daemon();
        let mut feed = Feed::new(state.clone(), None);
        assert!(matches!(feed.next().await, Some(HomeEvent::All(home)) if home.version == 1));
        for round in 0..100 {
            for id in ["a", "b", "c", "d", "e"] {
                put(&state, id, &format!("Round {round}"));
            }
        }
        let change = change(&mut feed).await;
        assert_eq!((change.version, change.sessions.len()), (2, 5));
        assert!(change.sessions.iter().all(|s| s.title == "Round 99"));
        assert!(quiet(&mut feed).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_screen_gets_one_change_for_everything_it_missed() {
        let state = daemon();
        let mut feed = Feed::new(state.clone(), None);
        let Some(HomeEvent::All(mut screen)) = feed.next().await else {
            panic!("the first event is the whole state");
        };
        // The connection asks for nothing while its buffers are full.
        for minute in 0..60 {
            put(&state, "a", &format!("Minute {minute}"));
            put(&state, &format!("session {minute}"), "New");
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        screen.apply(change(&mut feed).await).unwrap();
        assert_eq!(screen.version, 2);
        assert_eq!(screen.session("a").unwrap().title, "Minute 59");
        assert_eq!(screen.sessions.len(), 61);
        assert!(quiet(&mut feed).await);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_when_nothing_changed() {
        let state = daemon();
        put(&state, "a", "One");
        let mut feed = Feed::new(state.clone(), None);
        feed.next().await.unwrap();
        for _ in 0..20 {
            touch(&state);
            assert!(quiet(&mut feed).await);
        }
        // The version counts what was sent, not what was looked at.
        put(&state, "a", "Two");
        assert_eq!(change(&mut feed).await.version, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_daemon_is_read_at_a_steady_pace() {
        let state = daemon();
        let mut feed = Feed::new(state.clone(), None);
        feed.next().await.unwrap();
        // A lone change doesn't wait for the pace.
        tokio::time::sleep(PACE).await;
        let start = Instant::now();
        put(&state, "a", "Lone");
        change(&mut feed).await;
        assert!(start.elapsed() < PACE);

        let start = Instant::now();
        for round in 0..20 {
            put(&state, "a", &format!("Round {round}"));
            change(&mut feed).await;
        }
        assert!(start.elapsed() >= PACE * 19);
    }

    #[tokio::test]
    async fn a_closed_screen_leaves_nothing_behind() {
        let state = daemon();
        let app = crate::http::router_with_auth(state.clone(), Some("fixture".into()));
        let ask = |format: u32, token: &str| {
            let request = Request::get(format!("{}?format={format}", vapor_proto::home::FEED))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(request)
        };
        let screens = || state.home_signal().wake.receiver_count();

        let stranger = ask(FORMAT, "wrong").await.unwrap();
        assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);
        let newer = ask(FORMAT + 1, "fixture").await.unwrap();
        assert_eq!(newer.status(), StatusCode::UPGRADE_REQUIRED);
        // A screen that 0.8.0 or 0.8.1 left open starts itself again, and so becomes this version's.
        for earlier in 1..FORMAT {
            let answer = ask(earlier, "fixture").await.unwrap();
            assert_eq!(answer.status(), StatusCode::UPGRADE_REQUIRED);
        }
        assert_eq!(screens(), 0);

        let answer = ask(FORMAT, "fixture").await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let mut lines = answer.into_body().into_data_stream();
        let first = lines.next().await.unwrap().unwrap();
        assert_eq!(first.iter().filter(|b| **b == b'\n').count(), 1);
        let first: HomeEvent = serde_json::from_slice(&first).unwrap();
        assert!(matches!(first, HomeEvent::All(_)));
        assert_eq!(screens(), 1);
        drop(lines);
        assert_eq!(screens(), 0);

        // The daemon can stop while a screen is open.
        let answer = ask(FORMAT, "fixture").await.unwrap();
        let mut lines = answer.into_body().into_data_stream();
        lines.next().await.unwrap().unwrap();
        state.event_log().close();
        assert!(lines.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_transcript_lets_requests_settings_and_sessions_through() {
        let bed = Bed::new().await;
        let state = &bed.state;
        let mut feed = Feed::new(state.clone(), None);
        feed.next().await.unwrap();
        bed.look(None, &["a"]);
        let release = feed.eyes.hold_read().await;

        let notify = async {
            let mut other = task("b");
            other.attention = Some(vapor_proto::TaskAttention {
                kind: vapor_proto::AttentionKind::Permission,
                message: "Run the tests?".into(),
                since_secs: 1,
            });
            state.hold_tasks().upsert(other.clone());
            state.usage_notes().keep_same_client(true);
            crate::notifications_v2::session_changed(state, &other);
            touch(state);
        };
        // Poll the feed first so the request arrives while it waits for the file.
        let next = tokio::time::timeout(Duration::from_secs(1), change(&mut feed));
        let (update, ()) = tokio::join!(biased; next, notify);
        let update = update.expect("the feed waited for the transcript");
        assert_eq!(update.needs.unwrap()[0].session.as_deref(), Some("b"));
        let settings = update.settings.unwrap();
        assert!(!settings.row(Setting::OtherClients).unwrap().on);
        assert_eq!(update.sessions[0].id, "b");
        assert!(update.recent.is_empty());

        release.send(()).unwrap();
        let words = change(&mut feed).await;
        assert_eq!(words.version, update.version + 1);
        assert_eq!(words.recent[0].moments[0].text, "One");
    }

    #[tokio::test(start_paused = true)]
    async fn the_whole_state_brings_the_words_in_view_along() {
        let bed = Bed::new().await;
        let mut feed = Feed::new(bed.state.clone(), None);
        feed.next().await.unwrap();
        bed.look(None, &["a"]);
        assert_eq!(change(&mut feed).await.recent.len(), 1);
        // The next event is the whole state again, as after a chapter was withdrawn.
        feed.sent = None;
        let Some(HomeEvent::All(home)) = feed.next().await else {
            panic!("expected the whole state");
        };
        assert_eq!(home.recent[0].moments[0].text, "One");
    }

    // [screen.restart] [work.request] Rust and the menu app replay the same output from this producer.
    #[test]
    fn menu_feed_recovers_a_gap_and_distinguishes_an_omitted_list() {
        use vapor_proto::home::{Need, NeedKind, Reply, Rex};
        let need = |name: &str| Need {
            id: name.into(),
            kind: NeedKind::Question,
            from: "Example".into(),
            client: None,
            session: Some(name.into()),
            mission: None,
            text: "Continue?".into(),
            detail: None,
            held: None,
            care: false,
            unchecked: false,
            failed: false,
            reply: Reply::Pane,
            since: 1,
            until: None,
            seen: "1".into(),
        };
        let mut first = Home::empty();
        first.needs = vec![need("a"), need("b")];
        let mut work = vapor_proto::work::Card {
            id: 1,
            owner: vapor_proto::work::Subject::Session("a".into()),
            title: "Restore backups".into(),
            status: "Waiting for review".into(),
            next: "Test recovery".into(),
        };
        first.work.push(work.clone());
        let mut frames = vec![event(None, &mut first).unwrap()];
        let mut connected = first.clone();
        connected.rex = Rex::Connected;
        frames.push(event(Some(&first), &mut connected).unwrap());
        let mut empty = connected.clone();
        empty.needs.clear();
        empty.work.clear();
        frames.push(event(Some(&connected), &mut empty).unwrap());
        let mut skipped = empty.clone();
        skipped.needs.push(Need {
            kind: NeedKind::CheckSession,
            text: "Review the prompt in the session.".into(),
            ..need("c")
        });
        event(Some(&empty), &mut skipped).unwrap();
        let mut latest = skipped.clone();
        latest.needs.push(Need {
            kind: NeedKind::MissionResult,
            session: None,
            mission: Some("m".into()),
            text: "Mission finished".into(),
            ..need("d")
        });
        work.owner = vapor_proto::work::Subject::Mission("m".into());
        latest.work.push(work);
        frames.push(event(Some(&skipped), &mut latest).unwrap());
        frames.push(event(None, &mut latest).unwrap());
        let fixture = serde_json::json!({"format":vapor_proto::home::FORMAT,"events":frames});
        let recorded: serde_json::Value =
            serde_json::from_str(include_str!("../../../vapor-proto/fixtures/home-feed.json"))
                .unwrap();
        assert_eq!(fixture, recorded);
        let mut screen = Home::empty();
        for (i, frame) in frames.into_iter().enumerate() {
            let accepted = match frame {
                HomeEvent::All(all) => {
                    screen = *all;
                    true
                }
                HomeEvent::Change(change) => screen.apply(*change).is_ok(),
            };
            assert_eq!(accepted, i != 3);
            assert_eq!(screen.needs.len(), [2, 2, 0, 0, 2][i]);
            assert_eq!(screen.work.len(), [1, 1, 0, 0, 1][i]);
        }
        assert_eq!(screen, latest);
    }

    #[test]
    fn withdrawn_text_leaves_the_screen() {
        let chapter = |session: &str, number| Chapter {
            session: session.into(),
            number,
            title: "Private".into(),
            summary: String::new(),
            at: 1,
        };
        let mut last = Home::empty();
        last.version = 7;
        last.sessions = vec![shown("a"), shown("b")];
        last.chapters = vec![chapter("a", 1), chapter("a", 2), chapter("b", 1)];
        assert_eq!(event(Some(&last), &mut last.clone()), None);

        let mut next = last.clone();
        next.chapters.remove(1);
        let Some(HomeEvent::All(home)) = event(Some(&last), &mut next) else {
            panic!("the screen would keep a chapter that was withdrawn");
        };
        assert_eq!((home.version, home.chapters.len()), (8, 2));

        // A session that closes takes its chapters along, so a small change is enough.
        let mut next = last.clone();
        next.sessions.remove(0);
        next.chapters.retain(|chapter| chapter.session == "b");
        let Some(HomeEvent::Change(change)) = event(Some(&last), &mut next) else {
            panic!("closing a session needs no whole state");
        };
        assert_eq!(change.gone, ["a"]);
        last.apply(*change).unwrap();
        assert_eq!(last, next);
    }
}
