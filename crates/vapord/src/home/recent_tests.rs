// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Every conversation here is made up.

use super::*;
use crate::home::sessions::{self, tests::task};
use crate::home::{feed::Feed, touch};
use crate::state::{TitleFrom, rex_panes::NAMED};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use tower::ServiceExt;
use vapor_core::RoutingPolicy;
use vapor_proto::home::{ACT, FEED, FORMAT, Home, HomeEvent, HomeRequest};
use vapor_proto::home::{Changing, Live, PullState, SessionState};
use vapor_proto::{
    AcquireLeaseRequest, LANDING_FACET, ModelTier, PoolEvent, SessionId, TaskOrigin, TaskRecord,
    TaskState,
};
use vapor_store::landings::NewLanding;

pub(in crate::home) const TALK: &str = "01a29d31-8d00-7000-8000-000000000001";
pub(in crate::home) const OTHER: &str = "01a29d31-8d00-7000-8000-000000000002";

/// A daemon with files of its own, and a login for each of two clients.
pub(crate) struct Bed {
    home: tempfile::TempDir,
    pub(crate) state: DaemonState,
}

impl Bed {
    /// The session "a" has a conversation in Claude Code, and "One" was asked there.
    pub(crate) async fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let pool = Some(home.path().join("pool.json"));
        let state = DaemonState::load_or_new(RoutingPolicy::default(), pool, None).unwrap();
        let state = state.with_home_dir(home.path().to_owned());
        for client in ["claude", "codex", "antigravity"] {
            let login = json!({
                "id": format!("{client}:1"), "label": "sam@example.com", "provider": client,
                "pinned_host": null, "config_dir": null, "readiness": "ready", "usage": null,
                "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true
            });
            let login = serde_json::from_value(login).unwrap();
            state.upsert_account(login).await.unwrap();
        }
        let bed = Self { home, state };
        bed.put(talks("a", "claude", TALK));
        bed.asks(TALK, "One");
        bed
    }

    pub(in crate::home) fn put(&self, task: TaskRecord) {
        self.state.hold_tasks().upsert(task);
    }

    pub(in crate::home) fn append(&self, path: &str, row: &Value) {
        let path = self.home.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(path);
        writeln!(file.unwrap(), "{row}").unwrap();
    }

    pub(in crate::home) fn asks(&self, talk: &str, text: &str) {
        let row = json!({"type": "user", "message": {"role": "user", "content": text}});
        self.append(&format!(".claude/projects/-work-api/{talk}.jsonl"), &row);
    }

    /// The agent called a tool a few seconds ago, and nothing came back yet.
    fn calls(&self, talk: &str, tool: &str, input: Value) {
        let row = json!({
            "type": "assistant",
            "timestamp": vapor_update::rfc3339(clock() - 5),
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "1", "name": tool, "input": input}
            ]}
        });
        self.append(&format!(".claude/projects/-work-api/{talk}.jsonl"), &row);
    }

    fn asks_codex(&self, talk: &str, text: &str) {
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": text}]});
        let row = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}});
        let name = format!("rollout-2026-12-22T10-00-00-{talk}.jsonl");
        self.append(&format!(".codex/sessions/2026/12/22/{name}"), &row);
    }

    /// A wrapper says what its client's terminal shows.
    async fn sees(&self, wrapper: &str, sight: Value) {
        let request = Request::put(format!("/v1/sessions/{wrapper}/sight"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(sight.to_string()))
            .unwrap();
        let router = crate::http::router(self.state.clone());
        let answer = router.oneshot(request).await.unwrap();
        assert_eq!(answer.status(), StatusCode::NO_CONTENT);
    }

    /// These sessions have a tile.
    pub(crate) fn look(&self, screen: Option<Peer>, tiles: &[&str]) {
        self.shows(screen, tiles, &[]);
    }

    fn shows(&self, screen: Option<Peer>, tiles: &[&str], rows: &[&str]) {
        let looks = &self.state.home_signal().looks;
        looks.update(screen, view(tiles, rows), None);
    }

    /// Every file under the home folder.
    pub(in crate::home) fn files(&self) -> Vec<PathBuf> {
        let (mut folders, mut files) = (vec![self.home.path().to_owned()], Vec::new());
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files
    }
}

pub(in crate::home) fn view(tiles: &[&str], rows: &[&str]) -> View {
    let own = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    View {
        drafts: Vec::new(),
        detail: false,
        tiles: own(tiles),
        rows: own(rows),
        count: 0,
    }
}

/// A session whose wrapper has named its conversation.
pub(in crate::home) fn talks(session: &str, client: &str, talk: &str) -> TaskRecord {
    let mut task = task(session);
    task.provider = serde_json::from_value(json!(client)).unwrap();
    let native = json!({"provider": client, "id": talk, "account_id": format!("{client}:1")});
    task.facets.insert(NATIVE_SESSION_FACET.into(), native);
    task
}

impl Eyes {
    /// Hold the answer from a real file without blocking a thread or the test clock.
    pub(crate) async fn hold_read(&mut self) -> tokio::sync::oneshot::Sender<()> {
        self.due().await;
        let answer = self.start().await;
        let (release, wait) = tokio::sync::oneshot::channel();
        self.reading = Some(Box::pin(async move {
            wait.await.unwrap();
            answer
        }));
        release
    }
}

/// A screen and what it shows.
struct Screen {
    feed: Feed,
    home: Home,
}

impl Screen {
    async fn open(bed: &Bed, process: Option<Peer>) -> Self {
        let mut feed = Feed::new(bed.state.clone(), process);
        match feed.next().await {
            Some(HomeEvent::All(home)) => Self { feed, home: *home },
            other => panic!("expected the whole state, got {other:?}"),
        }
    }

    /// Takes the next change. Says no when none comes for a while.
    async fn next(&mut self) -> bool {
        // It ends between two turns, so it never cuts one off.
        let quiet = Duration::from_millis(9_750);
        match tokio::time::timeout(quiet, self.feed.next()).await {
            Ok(Some(HomeEvent::Change(change))) => {
                self.home.apply(*change).unwrap();
                true
            }
            Ok(other) => panic!("expected a change, got {other:?}"),
            Err(_) => false,
        }
    }

    fn words(&self, session: &str) -> Vec<&str> {
        let recent = self.home.recent.iter().filter(|it| it.session == session);
        let moments = recent.flat_map(|it| &it.moments);
        moments.map(|moment| moment.text.as_str()).collect()
    }
}

#[tokio::test(start_paused = true)]
async fn the_feed_closes_a_command_even_when_it_prints_nothing() {
    let bed = Bed::new().await;
    let path = format!(".claude/projects/-work-api/{TALK}.jsonl");
    let call = json!({"type":"tool_use","id":"1","name":"Bash","input":{"command":"make test"}});
    let reply = json!({"type":"tool_result","tool_use_id":"1","content":"","is_error":false});
    bed.append(
        &path,
        &json!({"type":"assistant","message":{"role":"assistant","content":[call]}}),
    );

    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let mut step = screen
        .home
        .recent("a")
        .unwrap()
        .moments
        .last()
        .unwrap()
        .clone();
    assert_eq!(step.text, "make test");
    assert!(step.open);

    bed.append(
        &path,
        &json!({"type":"user","message":{"role":"user","content":[reply]},
        "toolUseResult":{"stdout":"","stderr":""}}),
    );
    assert!(screen.next().await);
    step.open = false;
    assert_eq!(screen.home.recent("a").unwrap().moments.last(), Some(&step));
}

// [sessions.live] Retire a summary even when the client hides the next prompt.
#[tokio::test(start_paused = true)]
async fn a_hidden_request_retires_only_the_tiles_summary() {
    let bed = Bed::new().await;
    let say = |text: &str| {
        bed.append(
            &format!(".claude/projects/-work-api/{TALK}.jsonl"),
            &json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
                "content":[{"type":"text","text":text}]}}),
        );
    };
    say("Tests passed.");
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One", "Tests passed."]);
    bed.asks(TALK, "Vapor: Session messages are waiting.");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One", "Tests passed."]);
    let preview = |s: &Screen| s.home.recent("a").unwrap().turn.unwrap();
    assert_eq!(preview(&screen).start, 2);
    assert!(!preview(&screen).answered);
    assert!(!screen.next().await);
    say("Build failed.");
    assert!(screen.next().await);
    assert_eq!(screen.words("a").last(), Some(&"Build failed."));
    assert_eq!(preview(&screen).start, 2);
    assert!(preview(&screen).answered);
}

// [sessions.live] A pane missing a generated summary can use its own
// saved answer. A new request, command, or login must hide that answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pane_uses_only_the_current_answer_for_its_summary() {
    let bed = Bed::new().await;
    let mut answer = PaneAnswer::default();
    let mut read =
        || tokio::task::block_in_place(|| answer.read(&bed.state, "a", false).map(|m| m.text));
    assert_eq!(read(), None);
    let say = || {
        bed.append(
            &format!(".claude/projects/-work-api/{TALK}.jsonl"),
            &json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[
                {"type":"text","text":"Checked the release."}
            ]}}),
        );
    };
    say();
    assert_eq!(read().as_deref(), Some("Checked the release."));
    let mut session = Screen::open(&bed, None)
        .await
        .home
        .session("a")
        .unwrap()
        .clone();
    session.summary = "The release still needs a check.".into();
    let saved = tokio::task::block_in_place(|| {
        PaneAnswer::default().summarize(&bed.state, &mut session, false)
    });
    assert!(saved);
    assert_eq!(session.summary, "Checked the release.");
    // The transcript hides machine prompts. Their replies still belong
    // to a new turn, even when it stops before saying anything.
    bed.asks(TALK, "Vapor: Session messages are waiting.");
    assert_eq!(read(), None);
    say();
    assert_eq!(read().as_deref(), Some("Checked the release."));
    bed.asks(TALK, "What about the next build?");
    assert_eq!(read(), None);
    say();
    bed.calls(TALK, "Bash", json!({"command":"echo x"}));
    assert_eq!(read(), None);
    bed.append(
        &format!(".claude/projects/-work-api/{TALK}.jsonl"),
        &json!({"type":"user","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"1","content":"x"}
        ]}}),
    );
    say();
    assert_eq!(read().as_deref(), Some("Checked the release."));
    bed.put(talks("a", "claude", "another"));
    assert_eq!(read(), None);
    bed.put(talks("a", "codex", OTHER));
    bed.asks_codex(OTHER, "What changed?");
    for (phase, expected) in [
        ("commentary", None),
        ("proposed_plan", None),
        ("final_answer", Some("The release passed.")),
    ] {
        let item = json!({"type":"AgentMessage","phase":phase,
            "content":[{"type":"text","text":"The release passed."}]});
        bed.append(
            &format!(".codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{OTHER}.jsonl"),
            &json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}),
        );
        assert_eq!(read().as_deref(), expected);
    }
    let path = format!(".codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{OTHER}.jsonl");
    let append = |item| {
        bed.append(
            &path,
            &json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}),
        )
    };
    append(json!({"type":"UserMessage","content":[{"type":"image"}]}));
    assert_eq!(read(), None);
    append(json!({"type":"Plan","text":"Proposed steps"}));
    assert_eq!(read(), None);
    append(
        json!({"type":"AgentMessage","phase":"final_answer","content":[{"type":"text","text":"Ready."}]}),
    );
    assert_eq!(read().as_deref(), Some("Ready."));
    append(
        json!({"type":"AgentMessage","phase":"final_answer","status":"failed",
        "content":[{"type":"text","text":"Incomplete answer."}]}),
    );
    assert_eq!(read(), None);
    bed.asks_codex(OTHER, "What happens next?");
    assert_eq!(read(), None);
}

#[tokio::test(start_paused = true)]
async fn a_look_brings_the_words_at_once_and_then_what_is_new() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    // Nothing is read for a screen that has nothing in view.
    assert!(!screen.next().await);

    let start = Instant::now();
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert!(start.elapsed() < PACE);
    assert_eq!(screen.words("a"), ["One"]);

    let before = screen.home.recent[0].seq;
    bed.asks(TALK, "Two");
    assert!(screen.next().await);
    assert!(start.elapsed() <= PACE * 2);
    assert_eq!(screen.words("a"), ["One", "Two"]);
    assert!(screen.home.recent[0].seq > before);
    assert!(!screen.next().await);

    bed.look(None, &[]);
    bed.asks(TALK, "Three");
    assert!(!screen.next().await);
    bed.look(None, &["a", "unknown"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One", "Two", "Three"]);
}

#[tokio::test(start_paused = true)]
async fn a_session_is_read_at_most_twice_a_second() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    let writes = async {
        for n in 1..=50 {
            // The person scrolls meanwhile, so another session comes and goes.
            bed.look(None, &["a", "b"][..1 + n % 2]);
            bed.asks(TALK, &n.to_string());
            tokio::time::sleep(PACE / 5).await;
        }
    };
    let reads = async {
        let mut last = None;
        while screen.words("a").last() != Some(&"50") {
            let before = screen.words("a").len();
            assert!(screen.next().await);
            // Each look brings the live lines, too, whatever was read.
            if screen.words("a").len() == before {
                continue;
            }
            let now = Instant::now();
            assert!(last.replace(now).is_none_or(|last| now - last >= PACE));
        }
    };
    tokio::join!(writes, reads);
}

#[tokio::test(start_paused = true)]
async fn older_words_follow_with_the_next_turn() {
    let bed = Bed::new().await;
    bed.asks(TALK, &"x".repeat(200 << 10));
    bed.asks(TALK, "Two");
    let mut screen = Screen::open(&bed, None).await;
    let start = Instant::now();
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["Two"]);
    assert!(screen.home.recent[0].more);
    assert!(screen.next().await);
    assert!(start.elapsed() < PACE * 2);
    assert_eq!(screen.words("a").len(), 3);
    assert!(!screen.home.recent[0].more);
}

#[tokio::test(start_paused = true)]
async fn a_pause_follows_a_turn_that_took_long() {
    let bed = Bed::new().await;
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a"]);
    eyes.due().await;
    tokio::time::advance(PACE * 3).await;
    assert_eq!(eyes.news().await.recent.len(), 1);
    let read = Instant::now();
    eyes.due().await;
    assert!(read.elapsed() >= PACE);
}

#[tokio::test(start_paused = true)]
async fn a_session_that_comes_into_view_goes_first() {
    let bed = Bed::new().await;
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a", "c"]);
    eyes.due().await;
    eyes.news().await;
    tokio::time::advance(PACE).await;
    bed.look(None, &["a", "b", "c"]);
    eyes.due().await;
    assert_eq!(eyes.turn.len(), 3);
    assert_eq!(eyes.turn.last().unwrap(), "b");
}

#[tokio::test(start_paused = true)]
async fn a_new_request_cannot_use_the_previous_conversations_reason() {
    let bed = Bed::new().await;
    let reason = json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "text", "text": "I need to install the compiler."}]}});
    bed.append(&format!(".claude/projects/-work-api/{TALK}.jsonl"), &reason);
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let before = screen.home.recent("a").unwrap();
    assert_eq!(
        before.moments.last().unwrap().kind,
        vapor_proto::home::MomentKind::Said
    );
    let seq = before.seq;

    // The client changed before the new transcript appeared. The old one still grows.
    let mut next = talks("a", "codex", OTHER);
    next.attention = Some(vapor_proto::TaskAttention {
        kind: vapor_proto::AttentionKind::Permission,
        message: "Run tests?".into(),
        since_secs: 1,
    });
    // Let the feed start waiting, then wake it before the next transcript poll.
    let start = Instant::now();
    let request = async {
        bed.put(next.clone());
        bed.asks(TALK, "Late");
        crate::notifications_v2::session_changed(&bed.state, &next);
    };
    let (delivered, ()) = tokio::join!(biased; screen.next(), request);
    assert!(delivered && start.elapsed() < PACE);
    assert_eq!(screen.home.needs[0].session.as_deref(), Some("a"));
    assert!(screen.home.needs[0].detail.is_none());
    let empty = screen.home.recent("a").unwrap();
    assert!(empty.moments.is_empty() && !empty.more && empty.seq > seq);
    let seq = empty.seq;
    assert!(!screen.next().await);

    bed.asks_codex(OTHER, "Two");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["Two"]);
    assert!(screen.home.recent("a").unwrap().seq > seq);
    bed.asks_codex(OTHER, "Three");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["Two", "Three"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_conversation_with_an_empty_file_clears_even_a_hidden_tile() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    bed.look(None, &[]);
    assert!(!screen.next().await);
    std::fs::write(
        bed.home
            .path()
            .join(format!(".claude/projects/-work-api/{OTHER}.jsonl")),
        "",
    )
    .unwrap();
    bed.put(talks("a", "claude", OTHER));
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert!(screen.home.recent("a").unwrap().moments.is_empty());
    // Then comes the answer for the live line.
    assert!(screen.next().await && screen.words("a").is_empty());
    assert!(!screen.next().await);
    bed.asks(OTHER, "New");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["New"]);
}

#[tokio::test(start_paused = true)]
async fn a_login_change_keeps_only_a_shared_transcript() {
    let bed = Bed::new().await;
    let mut login = bed
        .state
        .ledger()
        .read()
        .await
        .get_account(&AccountId("claude:1".into()))
        .unwrap()
        .clone();
    login.id = AccountId("claude:2".into());
    bed.state.upsert_account(login.clone()).await.unwrap();
    login.id = AccountId("claude:3".into());
    login.config_dir = Some(bed.home.path().join("other").to_str().unwrap().into());
    bed.state.upsert_account(login).await.unwrap();
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let mut next = talks("a", "claude", TALK);
    next.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["account_id"] = json!("claude:2");
    bed.put(next.clone());
    assert!(!screen.next().await);
    bed.asks(TALK, "Two");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One", "Two"]);

    next.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["account_id"] = json!("claude:3");
    bed.put(next);
    bed.asks(TALK, "Late");
    assert!(screen.next().await);
    assert!(screen.words("a").is_empty());
    bed.append(
        &format!("other/projects/-work-api/{TALK}.jsonl"),
        &json!({
            "type": "user", "message": {"role": "user", "content": "Three"}
        }),
    );
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["Three"]);
}

#[tokio::test(start_paused = true)]
async fn a_replacement_file_can_have_no_words_yet() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let path = bed
        .home
        .path()
        .join(format!(".claude/projects/-work-api/{TALK}.jsonl"));
    std::fs::write(&path, "").unwrap();
    assert!(screen.next().await);
    assert!(screen.words("a").is_empty());
    bed.asks(TALK, "New");
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["New"]);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_new_rollout_for_the_same_id_replaces_the_previous_file() {
    let bed = Bed::new().await;
    bed.put(talks("a", "codex", TALK));
    bed.asks_codex(TALK, "Old");
    let day = bed.home.path().join(".codex/sessions/2026/12/22");
    let old = day.join(format!("rollout-2026-12-22T10-00-00-{TALK}.jsonl"));
    // Make the two file times distinct even on a coarse filesystem.
    for path in [&old, &day] {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
    }
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["Old"]);
    let new = day.join(format!("rollout-2026-12-22T11-00-00-{TALK}.jsonl"));
    std::fs::write(&new, "").unwrap();
    assert!(screen.next().await);
    assert!(screen.words("a").is_empty());
    bed.asks_codex(TALK, "Late");
    assert!(!screen.next().await);
}

#[tokio::test(start_paused = true)]
async fn a_read_started_before_a_switch_cannot_restore_the_old_words() {
    let bed = Bed::new().await;
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a"]);
    assert_eq!(eyes.news().await.recent.len(), 1);
    bed.asks(TALK, "Late");
    let release = eyes.hold_read().await;
    // A handoff can change the client before registration replaces the native ID.
    let mut next = talks("a", "claude", TALK);
    next.provider = ProviderKind::Codex;
    bed.put(next);
    release.send(()).unwrap();
    assert!(eyes.news().await.recent[0].moments.is_empty());
    assert!(eyes.news().await.recent.is_empty());
    assert!(eyes.all().iter().all(|recent| recent.moments.is_empty()));
}

#[tokio::test(start_paused = true)]
async fn a_full_refresh_uses_the_latest_look_even_during_a_read() {
    let bed = Bed::new().await;
    bed.put(talks("b", "claude", OTHER));
    bed.asks(OTHER, "Still visible");
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a", "b"]);
    assert_eq!(eyes.news().await.recent.len(), 2);

    bed.asks(TALK, "Two");
    let release = eyes.hold_read().await;
    bed.look(None, &["b"]);
    let all = eyes.all();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].session, "b");

    // The tile returns before the old read ends. It needs a fresh copy.
    bed.look(None, &["a", "b"]);
    bed.asks(TALK, "Three");
    release.send(()).unwrap();
    assert!(eyes.news().await.recent.is_empty());
    let fresh = eyes.news().await.recent;
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].session, "a");
    assert_eq!(fresh[0].moments.last().unwrap().text, "Three");

    // Between reads the file hasn't changed, but the snapshot dropped its words.
    bed.look(None, &[]);
    assert!(eyes.all().is_empty());
    bed.look(None, &["a"]);
    assert_eq!(eyes.news().await.recent[0].moments, fresh[0].moments);
}

#[tokio::test(start_paused = true)]
async fn a_late_read_cannot_restore_a_session_the_screen_forgot() {
    let bed = Bed::new().await;
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a"]);
    let first = eyes.news().await.recent;
    assert_eq!(first.len(), 1);

    bed.asks(TALK, "Two");
    let release = eyes.hold_read().await;
    assert_eq!(eyes.all(), first);
    eyes.forget(&["a".into()]);
    release.send(()).unwrap();
    assert!(eyes.news().await.recent.is_empty());
    assert!(eyes.all().is_empty());
    // A closed session still in view gets a fresh look.
    assert_eq!(eyes.news().await.recent[0].moments.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn closing_a_session_without_a_conversation_leaves_no_recent_entry() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One"]);

    let close = async {
        let mut closed = task("a");
        closed.state = TaskState::Exited;
        bed.put(closed);
        touch(&bed.state);
    };
    let (delivered, ()) = tokio::join!(biased; screen.next(), close);
    assert!(delivered);
    assert!(screen.home.session("a").is_none());
    assert!(screen.home.recent("a").is_none());
}

#[tokio::test(start_paused = true)]
async fn a_session_that_closes_keeps_its_words_while_it_is_in_view() {
    let bed = Bed::new().await;
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let mut closed = talks("a", "claude", TALK);
    closed.state = TaskState::Exited;
    bed.put(closed);
    touch(&bed.state);
    // It leaves the list with everything that the screen has of it.
    assert!(screen.next().await);
    assert!(screen.home.sessions.is_empty() && screen.words("a").is_empty());
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), ["One"]);
}

#[tokio::test(start_paused = true)]
async fn only_the_newest_look_for_this_feed_counts() {
    let bed = Bed::new().await;
    let looks = &bed.state.home_signal().looks;
    let screen = Some(Peer::Process(1));
    let mut first = Eyes::new(&bed.state, screen);
    let other = Eyes::new(&bed.state, Some(Peer::Process(2)));
    let send = |feed: &str, number: u64, ids: &[&str]| {
        let header = format!("{feed}.{number}").parse().unwrap();
        looks.update(screen, view(ids, &[]), Some(&header));
    };
    send(&first.feed, 1, &["a"]);
    assert_eq!(first.news().await.recent.len(), 1);
    send(&first.feed, 3, &[]);
    send(&first.feed, 2, &["a"]);
    send(&first.feed, 3, &["a"]);
    send(&other.feed, 4, &["a"]);
    bed.look(screen, &["a"]);
    assert!(first.look.borrow().tiles.is_empty());
    assert!(other.look.borrow().tiles.is_empty());

    let again = Eyes::new(&bed.state, screen);
    send(&first.feed, 5, &["a"]);
    assert!(again.look.borrow().tiles.is_empty());
    drop(first);
    send(&again.feed, 1, &["a"]);
    assert_eq!(again.look.borrow().tiles, ["a"]);
    drop(again);
    assert_eq!(looks.0.lock().unwrap().len(), 1);
    drop(other);
    assert!(looks.0.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn replacing_a_feed_discards_its_outstanding_read() {
    let bed = Bed::new().await;
    let mut first = Eyes::new(&bed.state, None);
    bed.look(None, &["a"]);
    let release = first.hold_read().await;
    let _next = Eyes::new(&bed.state, None);
    release.send(()).unwrap();
    assert!(first.news().await.recent.is_empty());
    assert!(first.all().is_empty());
}

#[tokio::test(start_paused = true)]
async fn each_screen_gets_what_it_looks_at() {
    let bed = Bed::new().await;
    let screen = |id| Some(Peer::Process(id));
    let mut one = Screen::open(&bed, screen(1)).await;
    let mut two = Screen::open(&bed, screen(2)).await;
    bed.look(screen(1), &["a"]);
    bed.look(screen(3), &["a"]);
    assert!(one.next().await);
    assert_eq!(one.words("a"), ["One"]);
    assert!(!two.next().await);
    // After another connection, a screen says again what it has in view.
    let mut again = Screen::open(&bed, screen(1)).await;
    bed.asks(TALK, "Two");
    assert!(!one.next().await && !again.next().await);
    // A closed screen leaves nothing behind.
    drop((one, two));
    assert_eq!(bed.state.home_signal().looks.0.lock().unwrap().len(), 1);
}

// [screen.restart] Rex needs the processes with a live feed to recognize a
// screen whose pane ID was lost. A second open uses the recovered ID.
#[tokio::test]
async fn rex_can_recover_only_a_connected_screen() {
    use crate::rex_link::{
        show,
        tests::{FakeRex, groups, list, runs, tab, until, willing},
    };
    use vapor_proto::home::Rex;

    let fake = FakeRex::new();
    let state = fake.daemon();
    let _unknown = Eyes::new(&state, Some(Peer::Unknown));
    let _other = Eyes::new(&state, Some(Peer::Process(3)));
    drop(Eyes::new(&state, Some(Peer::Process(6))));
    let (reconnect, when) = tokio::sync::oneshot::channel();
    let mut reconnect = Some(reconnect);
    let rex = fake.serve(groups(), move |ask| {
        let mut reply = willing(ask)?;
        if ask["run"] == "open" {
            if let Some(reconnect) = reconnect.take() {
                reconnect.send(()).unwrap();
                return Some(json!({"done": {"waiting": [5]}}));
            }
            reply["done"]["block"] = "old".into();
            reply["layout"] = json!({"groups": [
                {"id": "made-Vapor", "name": "Vapor", "tabs": [tab("tab", "old")]}
            ]});
        }
        Some(reply)
    });
    until(&state, Rex::Connected).await;
    let (shown, _screen) = tokio::join!(show(&state, None, false), async {
        when.await.unwrap();
        Eyes::new(&state, Some(Peer::Process(5)))
    });
    shown.unwrap();
    show(&state, None, false).await.unwrap();
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["group", "open", "open", "focus", "focus"]);
    assert_eq!(asked[1]["screens"], json!([3]));
    assert_eq!(asked[2]["screens"], json!([3, 5]));
    assert_eq!(asked[2]["recheck"], true);
    assert_eq!(asked[1]["key"], asked[2]["key"]);
    assert_eq!(asked[4]["block"], "old");
}

#[tokio::test(start_paused = true)]
async fn a_screen_can_reconnect_while_rex_waits_but_another_command_cannot_block_open() {
    let state = DaemonState::new(Default::default(), None, None);
    let grace = Duration::from_secs(3);
    let start = Instant::now();
    let (pids, _open) = tokio::join!(screen_pids(&state, &[5], grace), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Eyes::new(&state, Some(Peer::Process(5)))
    });
    assert_eq!(pids, [5]);
    assert!(start.elapsed() < grace);
    assert_eq!(screen_pids(&state, &[9], grace).await, [5]);
    assert!(start.elapsed() >= grace);
}

// ---- Live lines ----

#[tokio::test(start_paused = true)]
async fn a_row_has_a_live_line_and_its_words_come_with_a_tile() {
    let bed = Bed::new().await;
    bed.calls(TALK, "Bash", json!({"command": "cargo test -p acme"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let runs = [Live::Doing("cargo test".into())];
    assert_eq!(screen.home.live("a"), runs);
    assert!(screen.home.recent.is_empty());
    assert!(!screen.next().await);

    let start = Instant::now();
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert!(start.elapsed() < PACE);
    assert_eq!(screen.words("a"), ["One", "cargo test -p acme"]);
    assert_eq!(screen.home.live("a"), runs);
}

#[tokio::test(start_paused = true)]
async fn a_live_line_ends_in_the_same_event_as_the_turn() {
    let bed = Bed::new().await;
    bed.calls(TALK, "WebSearch", json!({"query": "zebra"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let searches = [Live::Doing("Searching the web".into())];
    assert_eq!(screen.home.live("a"), searches);

    let mut rests = talks("a", "claude", TALK);
    rests.state = TaskState::Idle;
    bed.put(rests);
    touch(&bed.state);
    assert!(screen.next().await);
    let session = screen.home.session("a").unwrap();
    assert_eq!(session.state, SessionState::Done);
    assert!(screen.home.live.is_empty());
    assert!(!screen.next().await);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_died_during_a_command_never_runs_it_again() {
    let bed = Bed::new().await;
    bed.calls(TALK, "Bash", json!({"command": "cargo test"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("a"), [Live::Doing("cargo test".into())]);

    let mut died = talks("a", "claude", TALK);
    died.state = TaskState::Exited;
    bed.put(died);
    touch(&bed.state);
    assert!(screen.next().await);
    assert!(screen.home.live.is_empty());
    assert!(!screen.next().await);

    // It comes back for something else. Its record never says how the command ended.
    bed.asks(TALK, "Two");
    bed.put(talks("a", "claude", TALK));
    touch(&bed.state);
    assert!(screen.next().await);
    let state = screen.home.session("a").unwrap().state;
    assert_eq!(state, SessionState::Working);
    assert!(screen.home.live.is_empty());
    assert!(!screen.next().await);
}

#[tokio::test(start_paused = true)]
async fn a_worker_of_a_mission_has_a_line_too() {
    use vapor_proto::{home::Role, missions};
    let bed = Bed::new().await;
    let mut worker = talks("one-w1", "claude", OTHER);
    worker.origin = TaskOrigin::Dispatch;
    let facet = missions::facet("one", Role::Worker);
    worker.facets.insert(missions::FACET.into(), facet);
    bed.put(worker);
    bed.calls(OTHER, "Edit", json!({"file_path": "/work/api/src/menu.rs"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["one-w1"]);
    assert!(screen.next().await);
    let edits = [Live::Doing("Editing menu.rs".into())];
    assert_eq!(screen.home.live("one-w1"), edits);
}

#[tokio::test(start_paused = true)]
async fn each_screen_gets_the_live_lines_of_its_own_rows() {
    let bed = Bed::new().await;
    bed.put(talks("b", "claude", OTHER));
    bed.calls(TALK, "Bash", json!({"command": "cargo test"}));
    bed.calls(OTHER, "Bash", json!({"command": "git push"}));
    let screen = |id| Some(Peer::Process(id));
    let mut one = Screen::open(&bed, screen(1)).await;
    let mut two = Screen::open(&bed, screen(2)).await;
    bed.shows(screen(1), &[], &["a"]);
    bed.shows(screen(2), &[], &["b"]);
    assert!(one.next().await && two.next().await);
    let line = |id: &str, does: &str| Now {
        id: id.into(),
        live: vec![Live::Doing(does.into())],
    };
    assert_eq!(one.home.live, [line("a", "cargo test")]);
    assert_eq!(two.home.live, [line("b", "git push")]);
}

#[tokio::test(start_paused = true)]
async fn a_new_conversation_ends_the_live_line_of_the_old_one() {
    let bed = Bed::new().await;
    bed.calls(TALK, "Bash", json!({"command": "cargo test"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await && !screen.home.live.is_empty());
    bed.put(talks("a", "claude", OTHER));
    assert!(screen.next().await && screen.home.live.is_empty());
    // The old client writes on for a moment.
    bed.calls(TALK, "Bash", json!({"command": "git push"}));
    assert!(!screen.next().await);
}

#[tokio::test(start_paused = true)]
async fn a_pull_request_goes_on_after_the_turn() {
    let bed = Bed::new().await;
    bed.calls(TALK, "Bash", json!({"command": "vapor land"}));
    let mut lands = talks("a", "claude", TALK);
    lands.facets.insert(LANDING_FACET.into(), json!({}));
    bed.put(lands.clone());
    let landing = NewLanding {
        id: "l1",
        host: &bed.state.host_id().0,
        repo: "o/r",
        pr: 7,
        url: "https://github.com/o/r/pull/7",
        merge: false,
        merge_method: "squash",
        upgrade_merge: false,
        preserve_merge: false,
        phase: "checking",
        state_json: r#"{"checks_passed":2,"checks_total":7}"#,
        session: Some(("a", None)),
    };
    let store = bed.state.vapor_store().unwrap();
    store.landing_register(&landing, clock()).unwrap();

    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let pull = Live::Pull {
        repo: None,
        number: 7,
        state: PullState::Checking,
        passed: 2,
        checks: 7,
    };
    let doing = Live::Doing("vapor land".into());
    assert_eq!(screen.home.live("a"), [pull.clone(), doing]);
    lands.state = TaskState::Idle;
    bed.put(lands);
    touch(&bed.state);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("a"), [pull]);
}

#[tokio::test(start_paused = true)]
async fn a_workflow_is_counted_until_it_ends() {
    let bed = Bed::new().await;
    let talk = format!(".claude/projects/-work-api/{TALK}");
    let launch = json!({"type": "user", "toolUseResult": {
        "status": "async_launched", "runId": "wf_1", "workflowName": "sort-menu", "taskId": "w1"
    }});
    bed.append(&format!("{talk}.jsonl"), &launch);
    let talk = bed.home.path().join(talk);
    let run = talk.join("subagents/workflows/wf_1");
    std::fs::create_dir_all(&run).unwrap();
    let journal = |rows: &[(&str, &str)]| {
        let row = |(says, id): &(&str, &str)| {
            format!("{{\"type\":\"{says}\",\"key\":\"0a\",\"agentId\":\"{id}\"}}\n")
        };
        let rows: String = rows.iter().map(row).collect();
        std::fs::write(run.join("journal.jsonl"), rows).unwrap();
    };
    journal(&[("started", "a1"), ("started", "a2")]);
    // It didn't begin just now.
    let begin = std::time::SystemTime::now() - Duration::from_secs(5);
    let folder = std::fs::File::open(&run).unwrap();
    folder.set_modified(begin).unwrap();

    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let steps = |done| Live::Steps {
        name: "sort-menu".into(),
        done,
        of: 2,
    };
    assert_eq!(screen.home.live("a"), [steps(0)]);
    journal(&[("started", "a1"), ("started", "a2"), ("result", "a2")]);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("a"), [steps(1)]);
    std::fs::create_dir_all(talk.join("workflows")).unwrap();
    std::fs::write(talk.join("workflows/wf_1.json"), "{}").unwrap();
    assert!(screen.next().await);
    assert!(screen.home.live.is_empty());
}

#[tokio::test(start_paused = true)]
async fn what_only_the_terminal_shows_comes_from_its_wrapper() {
    let bed = Bed::new().await;
    let mut a = talks("a", "claude", TALK);
    a.session_id = Some(SessionId("wrapper".into()));
    bed.put(a);
    bed.calls(TALK, "Bash", json!({"command": "cargo test"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.sees("wrapper", json!({"beside": 3})).await;
    bed.sees("another", json!({"beside": 7, "runs": "make"}))
        .await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let does = |what: &str| Live::Doing(what.into());
    let tests = does("cargo test");
    assert_eq!(screen.home.live("a"), [tests.clone(), Live::Beside(3)]);

    // What runs right now says more than the record. A later wrapper can know more than this
    // daemon, and no wrapper decides which words are safe to show.
    let key = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    let runs = format!("git push {key}\u{1b}[2J");
    bed.sees("wrapper", json!({"beside": 1, "runs": runs, "more": 1}))
        .await;
    while screen.home.live("a").first() == Some(&tests) {
        assert!(screen.next().await);
    }
    let [Live::Doing(shown), Live::Beside(1)] = screen.home.live("a") else {
        panic!("{:?}", screen.home.live("a"));
    };
    assert!(shown.starts_with("git push"), "{shown}");
    assert!(
        !shown.contains("0123") && !shown.contains('\u{1b}'),
        "{shown}"
    );

    bed.sees("wrapper", json!({})).await;
    while screen.home.live("a") != [tests.clone()] {
        assert!(screen.next().await);
    }
    assert!(!screen.next().await);
}

/// It takes a while until a wrapper has found the record of a new conversation.
#[tokio::test(start_paused = true)]
async fn a_terminal_shows_a_command_before_anybody_knows_the_conversation() {
    let bed = Bed::new().await;
    let mut b = task("b");
    b.session_id = Some(SessionId("wrapper".into()));
    bed.put(b);
    bed.sees("wrapper", json!({"runs": "cargo test"})).await;
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["b"]);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("b"), [Live::Doing("cargo test".into())]);
}

/// Antigravity says all of it in its record.
#[tokio::test(start_paused = true)]
async fn an_agents_steps_its_command_and_what_it_left_running_share_a_line() {
    let bed = Bed::new().await;
    bed.put(talks("a", "antigravity", TALK));
    let logs = format!(".gemini/antigravity-cli/brain/{TALK}/.system_generated/logs");
    let write = |row: Value| {
        for name in ["transcript.jsonl", "transcript_full.jsonl"] {
            bed.append(&format!("{logs}/{name}"), &row);
        }
    };
    let plans = |step: u64, calls: Value| {
        json!({"type": "PLANNER_RESPONSE", "step_index": step, "status": "DONE", "content": "",
               "created_at": vapor_update::rfc3339(clock() - 5), "tool_calls": calls})
    };
    let run = |script: &str| json!({"name": "run_command", "args": {"CommandLine": script}});
    let steps = json!([{"title": "One", "status": "done"}, {"title": "Two", "status": "pending"}]);
    write(plans(1, json!([run("make serve")])));
    let task = "Tool is running as a background task with task id: t/task-2";
    write(json!({"type": "GENERIC", "step_index": 2, "status": "RUNNING", "content": task}));
    let list = json!({"name": "update_steps", "args": {"steps": steps}});
    write(plans(3, json!([list, run("cargo test")])));

    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let steps = Live::Steps {
        name: "Steps".into(),
        done: 1,
        of: 2,
    };
    let doing = Live::Doing("cargo test".into());
    assert_eq!(screen.home.live("a"), [steps, doing, Live::Beside(1)]);
}

#[tokio::test(start_paused = true)]
async fn a_move_to_another_login_stands_alone_until_it_is_through() {
    let bed = Bed::new().await;
    let mut a = talks("a", "claude", TALK);
    a.session_id = Some(SessionId("wrapper".into()));
    a.account_id = Some(AccountId("claude:1".into()));
    bed.put(a);
    bed.calls(TALK, "Bash", json!({"command": "cargo test"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    let works = [Live::Doing("cargo test".into())];
    assert_eq!(screen.home.live("a"), works);

    let next = {
        let mut ledger = bed.state.ledger().write().await;
        let first = AccountId("claude:1".into());
        let mut second = ledger.get_account(&first).unwrap().clone();
        second.id = AccountId("claude:2".into());
        ledger.upsert_account(second);
        let request = AcquireLeaseRequest {
            session_id: SessionId("wrapper".into()),
            host_id: bed.state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: vec![first],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 300,
        };
        ledger.acquire(&request, clock() - 3, &RoutingPolicy::default())
    };
    assert!(screen.next().await);
    let moves = [Live::Changing(Changing::Login("claude:2".into()))];
    assert_eq!(screen.home.live("a"), moves);
    // The next client didn't start, and the first one goes on.
    let mut ledger = bed.state.ledger().write().await;
    ledger.release(next.unwrap().token).unwrap();
    drop(ledger);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("a"), works);
}

#[tokio::test(start_paused = true)]
async fn a_row_without_a_record_gets_one_answer() {
    let bed = Bed::new().await;
    bed.put(task("b"));
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["b", "unknown"]);
    assert!(screen.next().await && screen.home.live.is_empty());
    assert!(!screen.next().await);
}

#[tokio::test(start_paused = true)]
async fn words_leave_the_memory_with_the_tile() {
    let bed = Bed::new().await;
    bed.put(talks("b", "claude", TALK));
    let mut eyes = Eyes::new(&bed.state, None);
    bed.look(None, &["a", "b"]);
    eyes.due().await;
    assert_eq!(eyes.news().await.recent.len(), 2);
    assert_eq!(eyes.all().len(), 2);
    bed.look(None, &["b"]);
    eyes.due().await;
    assert_eq!(eyes.all().len(), 1);
}

#[tokio::test]
async fn words_are_in_no_file_but_the_clients_own() {
    let bed = Bed::new().await;
    bed.asks(TALK, "xylophone");
    bed.calls(TALK, "Read", json!({"file_path": "/work/xylophone.rs"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let words = ["One", "xylophone", "/work/xylophone.rs"];
    assert_eq!(screen.words("a"), words);
    let reads = [Live::Doing("Reading xylophone.rs".into())];
    assert_eq!(screen.home.live("a"), reads);
    bed.state.persist_tasks().await.unwrap();
    let has = |path: &PathBuf| {
        let bytes = std::fs::read(path).unwrap();
        bytes.windows(9).any(|part| part == b"xylophone")
    };
    let files = bed.files();
    assert!(
        files.len() > 2,
        "the daemon has files of its own: {files:?}"
    );
    let found: Vec<_> = files.iter().filter(|path| has(path)).collect();
    assert_eq!(found.len(), 1, "{found:?}");
}

/// A session that a person starts in `/work/api`.
fn started(session: &str, client: &str, talk: &str) -> TaskRecord {
    let mut task = talks(session, client, talk);
    task.origin = TaskOrigin::Terminal;
    task.prompt.clear();
    task.title = "api".into();
    task.session_id = Some(SessionId(session.into()));
    task.state = TaskState::Idle;
    task
}

async fn starts(bed: &Bed, session: &str, client: &str, talk: &str) {
    bed.put(started(session, client, talk));
    turns(bed, session, TaskState::Working).await;
}

async fn turns(bed: &Bed, session: &str, to: TaskState) {
    let change = |task: &mut TaskRecord| {
        task.state = to;
        task.updated_at_secs += 1;
    };
    bed.state.change_session(session, change).await;
}

/// The session's title after the daemon has looked for a request as often as it does.
async fn title(bed: &Bed, session: &str) -> String {
    tokio::time::sleep(Duration::from_secs(9)).await;
    bed.state.get_task(session).unwrap().title
}

const THIRD: &str = "01a29d31-8d00-7000-8000-000000000003";

// [sessions.chapters]
#[tokio::test(start_paused = true)]
async fn opencode_can_send_a_shortened_request_as_its_only_draft() {
    let bed = Bed::new().await;
    let mut row = started("hand", "claude", OTHER);
    row.account_id = Some(AccountId(crate::home::models::OPENCODE.into()));
    bed.put(row);
    let request = "Please compare retry policies across mobile uploads and desktop uploads";
    let draft = vapor_core::naming::title_from_intent(request).unwrap();
    assert!(draft.ends_with('…'));
    bed.state.emit_event(PoolEvent::SessionTitle {
        session_id: SessionId("hand".into()),
        title: draft.clone(),
    });
    assert_eq!(title(&bed, "hand").await, draft);
}

// [sessions.chapters]
#[tokio::test]
async fn a_late_first_request_cannot_name_the_next_conversation() {
    let bed = Bed::new().await;
    let source = crate::trail::trail_session_id("claude", OTHER).unwrap();
    bed.put(started("hand", "claude", OTHER));
    bed.asks_codex(TALK, "A different conversation");
    bed.put(started("hand", "codex", TALK));
    let reader = bed.state.clone();
    let prior = source.clone();
    let read = crate::blocking::run(move || first_request(&reader, "hand", &prior));
    assert_eq!(read.await.unwrap(), None);
    let old = TitleFrom::Request(&source);
    assert!(
        !bed.state
            .retitle_from("hand", "api", "Old request".into(), Some(old))
            .await
    );
    assert_eq!(bed.state.get_task("hand").unwrap().title, "api");
}

#[tokio::test(start_paused = true)]
async fn the_first_request_names_a_session_that_a_person_started() {
    let bed = Bed::new().await;
    let asked = "@src/up.rs fails with sk-ant-api03-abcdefgh why\nAnd write a test";
    bed.asks(OTHER, asked);
    bed.asks(OTHER, "Now something else");
    starts(&bed, "b", "claude", OTHER).await;
    starts(&bed, "c", "codex", TALK).await;
    // A record written just after the activity report gets a title within a second.
    tokio::time::sleep(Duration::from_millis(100)).await;
    bed.asks_codex(TALK, "Could you please explain the upload test?");
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(
        bed.state.get_task("c").unwrap().title,
        "Explain the upload test"
    );
    let named = title(&bed, "b").await;
    assert_eq!(named, "up.rs fails with [REDACTED] why");
    assert_eq!(title(&bed, "c").await, "Explain the upload test");

    // A slow client may take longer than the first retries, with no new activity.
    starts(&bed, "late", "claude", THIRD).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    bed.asks(THIRD, "I want to rename the column");
    assert_eq!(title(&bed, "late").await, "Rename the column");
}

#[tokio::test(start_paused = true)]
async fn a_mission_opening_stays_out_of_search_titles_and_the_closed_chat_preview() {
    use vapor_proto::{home::Role, missions};

    let bed = Bed::new().await;
    let prompt = "You are the chat of a Vapor mission. The person talks to you here. \
                  Vapor starts workers, reads their results, and checks on the mission.\n\n\
                  The newest entries of the log:\n\n- w1: Inspect the fixtures.\n\n\
                  The brief:\n\nFix the parser";
    bed.asks(OTHER, prompt);
    let mut chat = talks("one-chat", "claude", OTHER);
    chat.state = TaskState::Exited;
    chat.origin = TaskOrigin::Dispatch;
    chat.title = "Parser cleanup".into();
    chat.prompt = prompt.into();
    chat.facets
        .insert(missions::FACET.into(), missions::facet("one", Role::Chat));
    bed.put(chat);

    let found = |words: &str| sessions::search(&bed.state, words).0;
    let hits = found("cleanup");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "one-chat");
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &[&hits[0].id]);
    assert!(screen.next().await);
    assert_eq!(screen.words("one-chat"), ["Fix the parser"]);

    // A terminal without a mission title takes its name from the first request.
    bed.asks_codex(THIRD, prompt);
    starts(&bed, "terminal", "codex", THIRD).await;
    assert_eq!(title(&bed, "terminal").await, "Fix the parser");
    assert_eq!(found("parser").len(), 2);
    assert!(found("workers").is_empty());
    assert!(found("fixtures").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_better_name_replaces_the_first_request_and_a_persons_name_stays() {
    let bed = Bed::new().await;
    bed.asks(OTHER, "Look at this");
    let mut mine = started("mine", "claude", OTHER);
    mine.facets.insert(NAMED.into(), true.into());
    bed.put(mine);
    turns(&bed, "mine", TaskState::Working).await;
    bed.state.emit_event(PoolEvent::SessionTitle {
        session_id: SessionId("mine".into()),
        title: "A late window title".into(),
    });
    for session in ["b", "c"] {
        starts(&bed, session, "claude", OTHER).await;
    }
    assert_eq!(title(&bed, "mine").await, "api");
    assert_eq!(title(&bed, "b").await, "Look at this");

    for window in ["Fix the upload", "Another topic"] {
        bed.state.emit_event(PoolEvent::SessionTitle {
            session_id: SessionId("b".into()),
            title: window.into(),
        });
        assert_eq!(title(&bed, "b").await, "Fix the upload");
    }
    let source = crate::trail::trail_session_id("claude", OTHER).unwrap();
    for (session, old) in [("b", "Fix the upload"), ("c", "Look at this")] {
        let from = Some(TitleFrom::Chapter {
            source: &source,
            first: 1,
        });
        let chapter = "The upload race".to_owned();
        assert!(bed.state.retitle_from(session, old, chapter, from).await);
    }

    // Vapor forgets the words, and the daemon does not read them again.
    sessions::withdraw(&bed.state, source, None).await.unwrap();
    for session in ["b", "c"] {
        turns(&bed, session, TaskState::Idle).await;
        assert_eq!(title(&bed, session).await, "api");
    }
}

#[tokio::test(start_paused = true)]
async fn words_from_elsewhere_name_no_session() {
    let bed = Bed::new().await;
    // A copy begins with the words of another conversation.
    let row = json!({"type": "user", "forkedFrom": {"sessionId": TALK},
                     "message": {"role": "user", "content": "One"}});
    bed.append(&format!(".claude/projects/-work-api/{OTHER}.jsonl"), &row);
    bed.asks(OTHER, "Two");
    bed.asks(THIRD, "Vapor: The checks passed.");
    starts(&bed, "copy", "claude", OTHER).await;
    starts(&bed, "told", "claude", THIRD).await;
    assert_eq!(title(&bed, "copy").await, "api");
    assert_eq!(title(&bed, "told").await, "api");
}

#[tokio::test(start_paused = true)]
async fn a_session_that_a_person_started_can_be_reopened_once_they_asked_for_something() {
    let bed = Bed::new().await;
    bed.asks(OTHER, "Explain the upload test");
    let copied = "01a29d31-8d00-7000-8000-000000000004";
    let row = json!({"type": "user", "forkedFrom": {"sessionId": TALK},
                     "message": {"role": "user", "content": "One"}});
    let file = format!(".claude/projects/-work-api/{copied}.jsonl");
    bed.append(&file, &row);
    // Nobody can look into the folder of a login that is gone.
    let mut gone = started("gone", "claude", THIRD);
    gone.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["account_id"] = json!("claude:9");
    for task in [
        started("used", "claude", OTHER),
        started("copy", "claude", copied),
        started("unused", "claude", THIRD),
        gone,
    ] {
        let session_id = task.session_id.clone().unwrap();
        bed.put(task);
        bed.state.emit_event(PoolEvent::SessionEnded {
            session_id,
            account_id: AccountId("claude:1".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/api".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 9,
        });
    }
    assert_eq!(title(&bed, "used").await, "Explain the upload test");
    let found = sessions::search(&bed.state, "").0;
    let closed = |session: &&vapor_proto::home::Session| session.state == SessionState::Closed;
    let closed = found.iter().filter(closed);
    let mut closed: Vec<_> = closed.map(|session| session.id.as_str()).collect();
    closed.sort_unstable();
    assert_eq!(closed, ["copy", "gone", "used"]);
    assert!(bed.state.get_task("unused").is_none());
}

#[tokio::test]
async fn only_the_person_can_look() {
    let bed = Bed::new().await;
    let app = crate::http::router_with_auth(bed.state.clone(), Some("fixture".into()));
    let ask = |request: axum::http::request::Builder, token: &str, body: Body| {
        let request = request
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        app.clone().oneshot(request.body(body).unwrap())
    };
    let look = |token| {
        let (sessions, rows) = (vec!["a".to_owned()], vec!["b".to_owned()]);
        let look = serde_json::to_vec(&HomeRequest::Look {
            drafts: Vec::new(),
            sessions,
            rows,
            detail: false,
        })
        .unwrap();
        ask(Request::post(ACT), token, Body::from(look))
    };
    let feed = Request::get(format!("{FEED}?format={FORMAT}"));
    let feed = ask(feed, "fixture", Body::empty()).await.unwrap();
    let id = feed.headers()["x-vapor-feed"].to_str().unwrap().to_owned();
    let numbered = async |number: u64, sessions| {
        let rows = Vec::new();
        let body = serde_json::to_vec(&HomeRequest::Look {
            drafts: Vec::new(),
            sessions,
            rows,
            detail: false,
        })
        .unwrap();
        let request = Request::post(ACT).header("x-vapor-look", format!("{id}.{number}"));
        let response = ask(request, "fixture", Body::from(body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    };
    let mut lines = feed.into_body().into_data_stream();
    lines.next().await.unwrap().unwrap();

    let stranger = look("wrong").await.unwrap();
    assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);
    let looks = || {
        let looks = bed.state.home_signal().looks.0.lock().unwrap();
        looks[0].view.borrow().tiles.len()
    };
    assert_eq!(looks(), 0);
    // Earlier screens send no header.
    assert_eq!(look("fixture").await.unwrap().status(), StatusCode::OK);
    let line = lines.next().await.unwrap().unwrap();
    let Ok(HomeEvent::Change(change)) = serde_json::from_slice(&line) else {
        panic!("expected a change");
    };
    assert_eq!(change.recent[0].moments[0].text, "One");
    {
        let looks = bed.state.home_signal().looks.0.lock().unwrap();
        assert_eq!(looks[0].view.borrow().rows, ["b"]);
    }

    // A resize hid the tile before the earlier request arrived.
    numbered(2, Vec::new()).await;
    assert_eq!(looks(), 0);
    numbered(1, vec!["a".into()]).await;
    assert_eq!(looks(), 0);

    // A late request on its own connection cannot bring a closed feed back.
    drop(lines);
    let closed = || bed.state.home_signal().looks.0.lock().unwrap().is_empty();
    assert!(closed());
    assert_eq!(look("fixture").await.unwrap().status(), StatusCode::OK);
    assert!(closed());
    let again = Request::get(format!("{FEED}?format={FORMAT}"));
    let again = ask(again, "fixture", Body::empty()).await.unwrap();
    assert_eq!(again.status(), StatusCode::OK);
    assert_ne!(again.headers()["x-vapor-feed"].to_str().unwrap(), id);
    numbered(3, vec!["a".into()]).await;
    assert_eq!(looks(), 0);
    drop(again);
    assert!(closed());
}

// [sessions.live] [screen.fast]
#[tokio::test(start_paused = true)]
async fn visible_work_shows_recent_output_once_and_stops_at_turn_end() {
    let bed = Bed::new().await;
    let at = clock();
    let row = json!({
        "type": "assistant", "timestamp": vapor_update::rfc3339(at),
        "message": {"role": "assistant", "id": "response", "content": [],
                    "usage": {"input_tokens": 2900, "output_tokens": 127}}
    });
    for _ in 0..2 {
        bed.append(&format!(".claude/projects/-work-api/{TALK}.jsonl"), &row);
    }
    let mut screen = Screen::open(&bed, None).await;
    bed.shows(None, &[], &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.home.live("a"), [Live::Output { at, count: 127 }]);
    let mut rests = talks("a", "claude", TALK);
    rests.state = TaskState::Idle;
    bed.put(rests);
    touch(&bed.state);
    assert!(screen.next().await);
    assert!(screen.home.live.is_empty());
}

// [sessions.open] Pinning and leaving change the amount read even when
// the file and selected session haven't changed.
#[tokio::test(start_paused = true)]
async fn session_detail_reads_the_whole_answer_and_update_only_while_pinned() {
    let bed = Bed::new().await;
    let message = format!("{}End of the answer", "line of text\n".repeat(640));
    bed.append(&format!(".claude/projects/-work-api/{TALK}.jsonl"),
        &json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":message}]}}));
    let update = format!("{}End of the update", "a completed step\n".repeat(640));
    bed.append(&format!(".claude/projects/-work-api/{TALK}.jsonl"),
        &json!({"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":update}]}}));
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let preview: Vec<_> = screen.words("a").into_iter().map(str::to_owned).collect();
    assert_eq!(preview.len(), 3);
    assert!(preview[1..].iter().all(|s| s.ends_with('…')));
    let mut detail = view(&["a"], &[]);
    detail.detail = true;
    bed.state.home_signal().looks.update(None, detail, None);
    assert!(screen.next().await);
    assert_eq!(
        screen.words("a"),
        ["One", message.as_str(), update.as_str()]
    );
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), preview);
}

// [sessions.open]
#[tokio::test]
async fn phone_snapshot_needs_a_local_person_and_only_reads_the_chosen_session() {
    let bed = Bed::new().await;
    bed.put(talks("b", "claude", OTHER));
    bed.asks(OTHER, "Private second task");
    bed.asks(TALK, &"large answer ".repeat(1500));
    let app = crate::http::router_with_auth(bed.state.clone(), Some("fixture".into()));
    let ask = |body: Value, local: bool, token: &str| {
        let mut request = Request::post("/v1/home/sessions")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        if local {
            request = request.extension(axum::extract::ConnectInfo(Peer::Process(
                std::process::id(),
            )));
        }
        app.clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
    };
    assert_eq!(
        ask(json!({}), false, "fixture").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask(json!({}), true, "other").await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    for query in [
        json!({"session":"missing"}),
        json!({"session":""}),
        json!({"command":"send"}),
    ] {
        assert!(
            ask(query, true, "fixture")
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
    }
    for (query, count) in [(json!({}), 2), (json!({"session":"a"}), 1)] {
        let reply = ask(query, true, "fixture").await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
        let body = axum::body::to_bytes(reply.into_body(), 100_000)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["sessions"].as_array().unwrap().len(), count);
        assert!(value["sessions"][0].get("login").is_none());
        assert!(!value.to_string().contains("Private second task"));
        if count == 1 {
            assert_eq!(value["sessions"][0]["id"], "a");
            assert!(
                value["moments"].as_array().unwrap().last().unwrap()["text"]
                    .as_str()
                    .unwrap()
                    .len()
                    > 16000
            );
        } else {
            assert_eq!(value["moments"], json!([]));
        }
    }
}

// [sessions.open] [screen.fast]
#[tokio::test(start_paused = true)]
async fn session_column_reads_past_a_large_tool_result_without_a_poll_interval() {
    let bed = Bed::new().await;
    bed.asks(TALK, &"x".repeat(200 << 10));
    bed.asks(TALK, "Two");
    let mut screen = Screen::open(&bed, None).await;
    let mut detail = view(&["a"], &[]);
    detail.detail = true;
    let start = Instant::now();
    bed.state.home_signal().looks.update(None, detail, None);
    while !screen.words("a").contains(&"One") {
        assert!(screen.next().await);
    }
    assert!(start.elapsed() < PACE, "{:?}", start.elapsed());
}

// [sessions.open] [sessions.live]
#[tokio::test(start_paused = true)]
async fn session_column_reads_the_selection_first_and_keeps_neighbours_small() {
    let bed = Bed::new().await;
    bed.put(talks("b", "claude", OTHER));
    let text = "long message ".repeat(800) + "end";
    bed.asks(TALK, &text);
    bed.asks(OTHER, &text);
    let mut eyes = Eyes::new(&bed.state, None);
    let select = |ids: &[&str]| {
        let mut detail = view(ids, &[]);
        detail.detail = true;
        bed.state.home_signal().looks.update(None, detail, None);
    };
    select(&["a", "b"]);
    let first = eyes.news().await.recent;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].session, "a");
    assert_eq!(first[0].moments.last().unwrap().text, text);
    let other = eyes.news().await.recent;
    assert_eq!(other[0].session, "b");
    assert!(other[0].moments.last().unwrap().text.ends_with('…'));
    bed.asks(TALK, "Late");
    let release = eyes.hold_read().await;
    select(&["b", "a"]);
    assert!(
        eyes.all()
            .iter()
            .all(|r| r.moments.last().unwrap().text.ends_with('…'))
    );
    release.send(()).unwrap();
    assert!(eyes.news().await.recent.is_empty());
    let next = eyes.news().await.recent;
    assert_eq!(next[0].session, "b");
    assert_eq!(next[0].moments.last().unwrap().text, text);
}

// [sessions.open] [screen.fast] The screen keeps only a preview once B is requested.
// The daemon can see just the last of two quick selections, even with a read underway.
#[tokio::test(start_paused = true)]
async fn session_column_returns_the_whole_unchanged_answer_after_a_quick_switch_back() {
    let bed = Bed::new().await;
    let text = "long message ".repeat(800) + "end";
    bed.asks(TALK, &text);
    let mut eyes = Eyes::new(&bed.state, None);
    let select = |id: &str| {
        let mut detail = view(&[id], &[]);
        detail.detail = true;
        bed.state.home_signal().looks.update(None, detail, None);
    };
    select("a");
    let first = eyes.news().await.recent;
    assert_eq!(first[0].moments.last().unwrap().text, text);
    let mut seq = first[0].seq;
    for reading in [false, true] {
        let release = if reading {
            Some(eyes.hold_read().await)
        } else {
            None
        };
        let start = Instant::now();
        select("b");
        select("a");
        if let Some(release) = release {
            release.send(()).unwrap();
            assert!(eyes.news().await.recent.is_empty());
        }
        let next = eyes.news().await.recent;
        assert!(start.elapsed() < PACE, "{:?}", start.elapsed());
        assert_eq!(next.len(), 1);
        assert!(next[0].seq > seq);
        seq = next[0].seq;
        assert_eq!(next[0].moments.last().unwrap().text, text);
        assert!(eyes.news().await.recent.is_empty());
    }
}

// [sessions.open] OpenCode 2.6.4 keeps user text inline and assistant text
// in separate parts, including partial output from an interrupted turn.
const OPEN: &str = "ses_12345678901234567890123456";

pub(in crate::home) fn opencode_task() -> TaskRecord {
    let mut row = talks("open", "claude", OPEN);
    row.account_id = Some(AccountId("opencode".into()));
    row.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["account_id"] = json!("opencode");
    row.facets.insert(
        vapor_proto::dispatch::Started::FACET.into(),
        json!({"family":"local"}),
    );
    row.state = TaskState::Idle;
    row
}

pub(in crate::home) fn open_history(bed: &Bed, profile: &str) -> rusqlite::Connection {
    let root = bed.home.path().join(".local/share/vapor-opencode");
    vapor_os::private_file::create_dir(&root, true).unwrap();
    let dir = root.join("managed").join(profile).join("data/opencode");
    std::fs::create_dir_all(&dir).unwrap();
    let db = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("opencode.db")).unwrap();
    db.execute_batch(
        "
        PRAGMA journal_mode=WAL;
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, revert TEXT);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT, UNIQUE(session_id,seq));
        CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
            data TEXT, PRIMARY KEY(message_id,ordinal));
    ",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_v2 VALUES (?1,'/work/api',NULL,NULL)",
        [OPEN],
    )
    .unwrap();
    db
}

pub(in crate::home) fn open_line(db: &rusqlite::Connection, seq: i64, kind: &str, data: Value) {
    db.execute(
        "INSERT INTO session_message VALUES (?1,?2,?3,?4,?5,?5,?6)",
        rusqlite::params![
            format!("m{seq}"),
            OPEN,
            kind,
            seq,
            seq * 1000,
            data.to_string()
        ],
    )
    .unwrap();
}

pub(in crate::home) fn open_part(
    db: &rusqlite::Connection,
    seq: i64,
    ordinal: i64,
    kind: &str,
    words: &str,
) {
    db.execute(
        "INSERT INTO session_part VALUES (?1,?2,?3,?4,?5)",
        rusqlite::params![
            format!("m{seq}"),
            OPEN,
            ordinal,
            kind,
            json!({"type":kind,"text":words}).to_string()
        ],
    )
    .unwrap();
}

// [sessions.open] A bad older record must not hide a completed reply.
#[tokio::test(start_paused = true)]
async fn opencode_keeps_the_last_answer_after_a_failure_and_a_second_idle_event() {
    use vapor_proto::home::MomentKind::{Asked, Said, Update};
    let bed = Bed::new().await;
    let mut task = opencode_task();
    task.facets.remove(vapor_proto::dispatch::Started::FACET);
    bed.put(task);
    let db = open_history(&bed, "ollama");
    open_line(&db, 1, "user", json!({"text":"Earlier question"}));
    open_line(&db, 2, "assistant", json!({"finish":"stop"}));
    open_part(&db, 2, 0, "text", "Partial");
    open_part(&db, 2, 1, "text", "Broken");
    open_line(&db, 3, "idle", json!({"outcome":"succeeded"}));
    db.execute_batch(
        "UPDATE session_message SET time_created=-1 WHERE seq=1;
        UPDATE session_part SET data=x'ff' WHERE ordinal=1;",
    )
    .unwrap();
    open_line(&db, 4, "user", json!({"text":"Run the tests"}));
    open_line(&db, 5, "assistant", json!({"finish":"stop"}));
    open_part(&db, 5, 0, "text", "First result");
    open_line(&db, 6, "idle", json!({"outcome":"succeeded"}));
    open_line(&db, 7, "user", json!({"text":"Try again"}));
    open_line(&db, 8, "assistant", json!({"finish":"stop"}));
    open_part(&db, 8, 0, "text", "Unfinished");
    open_line(&db, 9, "idle", json!({"outcome":"failed"}));
    open_line(&db, 10, "idle", json!({"outcome":"succeeded"}));
    open_line(&db, 11, "user", json!({"text":"Check the build"}));
    open_line(&db, 12, "assistant", json!({"finish":"stop"}));
    open_part(&db, 12, 0, "text", "Build passed");
    open_line(&db, 13, "idle", json!({"outcome":"succeeded"}));
    let read = || conversation(&bed.state, "open").unwrap_or_default();
    let words = read();
    assert_eq!(
        words.iter().map(|m| m.kind).collect::<Vec<_>>(),
        [Asked, Said, Asked, Update, Asked, Said]
    );
    assert_eq!(words.last().unwrap().text, "Build passed");
    db.execute("UPDATE session_v2 SET parent_id='parent'", [])
        .unwrap();
    assert!(read().is_empty());
    db.execute("UPDATE session_v2 SET parent_id=NULL,revert='{}'", [])
        .unwrap();
    assert!(read().is_empty());
}

// [sessions.open] A damaged request still starts a new turn.
#[tokio::test(start_paused = true)]
async fn opencode_never_attaches_an_old_answer_to_an_unreadable_request() {
    use vapor_proto::home::MomentKind::{Said, Update};
    let bed = Bed::new().await;
    bed.put(opencode_task());
    let db = open_history(&bed, "ollama");
    open_line(&db, 1, "user", json!({"text":"First request"}));
    open_line(&db, 2, "assistant", json!({"finish":"stop"}));
    open_part(&db, 2, 0, "text", "Old answer");
    open_line(&db, 3, "idle", json!({"outcome":"succeeded"}));
    open_line(&db, 4, "user", json!({"text":"Next request"}));
    let place = Place::at(&bed.state, "open").unwrap();
    let read = |detail| opencode::read(&bed.state.effective_home_dir(), &place, detail).unwrap();
    for damage in [
        "data=x'ff'",
        "data='{'",
        "data='{}'",
        r#"data='{"text":" "}'"#,
        r#"data='{"text":"Next request"}',time_created=-1"#,
    ] {
        db.execute(
            &format!("UPDATE session_message SET {damage} WHERE seq=4"),
            [],
        )
        .unwrap();
        for detail in [false, true] {
            assert!(read(detail).is_empty(), "{damage}, detail={detail}");
        }
    }
    open_line(&db, 5, "idle", json!({"outcome":"failed"}));
    for detail in [false, true] {
        let failed = read(detail);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].kind, Update);
    }
    open_line(&db, 6, "user", json!({"text":"Retry"}));
    open_line(&db, 7, "assistant", json!({"finish":"stop"}));
    open_part(&db, 7, 0, "text", "New answer");
    open_line(&db, 8, "idle", json!({"outcome":"succeeded"}));
    for detail in [false, true] {
        let words = read(detail);
        assert_eq!(words.iter().filter(|m| m.kind == Said).count(), 1);
        assert_eq!(words.last().unwrap().text, "New answer");
    }
}

#[tokio::test(start_paused = true)]
async fn opencode_reads_the_selected_exchange_and_never_finishes_an_interrupted_answer() {
    use vapor_proto::home::MomentKind::{Asked, Said};
    let bed = Bed::new().await;
    bed.put(opencode_task());
    let db = open_history(&bed, "ollama");
    open_line(&db, 1, "user", json!({"text":"Run the test"}));
    open_line(
        &db,
        2,
        "assistant",
        json!({"content":[],"finish":"tool-calls"}),
    );
    open_part(&db, 2, 0, "tool", "tool output");
    open_line(&db, 3, "assistant", json!({"content":[],"finish":"stop"}));
    open_part(&db, 3, 2, "text", "tests passed.");
    open_part(&db, 3, 1, "text", "Two ");
    open_part(&db, 3, 0, "reasoning", "private reasoning");
    open_line(&db, 4, "idle", json!({"outcome":"succeeded"}));
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["open"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("open"), ["Run the test", "Two tests passed."]);
    // [sessions.live] Neither the request, tool output nor hidden parts
    // of the assistant's message appear in the pane summary.
    for expanded in [false, true] {
        assert_eq!(
            PaneAnswer::default()
                .read(&bed.state, "open", expanded)
                .map(|m| m.text)
                .as_deref(),
            Some("Two tests passed.")
        );
    }
    let words = &screen.home.recent("open").unwrap().moments;
    assert_eq!(
        (words[0].kind, words[1].kind, words[1].at),
        (Asked, Said, 3)
    );
    assert!(!screen.next().await);
    open_line(&db, 5, "user", json!({"text":"Run again"}));
    for expanded in [false, true] {
        assert_eq!(
            PaneAnswer::default().read(&bed.state, "open", expanded),
            None
        );
    }
    open_line(&db, 6, "assistant", json!({"finish":"error"}));
    open_part(&db, 6, 0, "text", "partial");
    open_line(&db, 7, "idle", json!({"outcome":"interrupted"}));
    let last = PaneAnswer::default()
        .read(&bed.state, "open", false)
        .unwrap();
    assert_eq!(last.kind, vapor_proto::home::MomentKind::Update);
    assert!(screen.next().await);
    assert_eq!(
        screen.words("open"),
        ["Run again", "OpenCode was interrupted before it finished."]
    );
    assert_eq!(
        screen
            .home
            .recent("open")
            .unwrap()
            .moments
            .last()
            .unwrap()
            .kind,
        vapor_proto::home::MomentKind::Update
    );
    assert!(!screen.next().await);
    let answer = "line of text\n".repeat(660);
    open_line(&db, 8, "assistant", json!({"finish":"stop"}));
    open_part(&db, 8, 0, "text", answer.trim_end());
    open_line(&db, 9, "idle", json!({"outcome":"succeeded"}));
    assert!(screen.next().await);
    assert!(screen.words("open").last().unwrap().ends_with('…'));
    let mut detail = view(&["open"], &[]);
    detail.detail = true;
    bed.state.home_signal().looks.update(None, detail, None);
    assert!(screen.next().await);
    assert_eq!(screen.words("open").last().unwrap(), &answer.trim_end());
    assert_eq!(
        conversation(&bed.state, "open")
            .unwrap()
            .last()
            .unwrap()
            .text,
        answer.trim_end()
    );
    open_line(&db, 10, "user", json!({"text":"What happened?"}));
    open_line(&db, 11, "idle", json!({"outcome":"failed"}));
    open_line(&db, 12, "idle", json!({"outcome":"succeeded"}));
    assert!(screen.next().await);
    let words = conversation(&bed.state, "open").unwrap();
    assert_eq!(words.iter().filter(|m| m.kind == Said).count(), 2);
    assert_eq!(
        words.last().unwrap().kind,
        vapor_proto::home::MomentKind::Update
    );
    assert!(words.last().unwrap().text.contains("failed"));
}

// [sessions.open] A different connection gets its own OpenCode profile.
// A matching conversation in another profile or folder is never a fallback.
#[tokio::test(start_paused = true)]
async fn opencode_uses_only_the_active_profile_and_exact_conversation() {
    use vapor_providers::opencode::allowance::Ledger;
    let bed = Bed::new().await;
    let mut row = opencode_task();
    row.facets.insert(
        vapor_proto::dispatch::Started::FACET.into(),
        json!({"family":"deepseek"}),
    );
    bed.put(row.clone());
    let id = "0123456789abcdef0123456789abcdef";
    let db = open_history(&bed, &format!("openrouter/{id}"));
    let other = open_history(&bed, "ollama");
    open_line(&other, 1, "user", json!({"text":"A local conversation"}));
    open_line(
        &db,
        1,
        "user",
        json!({"text":"Check sk-ant-api03-abcdefgh"}),
    );
    open_line(&db, 2, "assistant", json!({"finish":"stop"}));
    open_part(&db, 2, 0, "text", "Answer sk-ant-api03-");
    open_part(&db, 2, 1, "text", "abcdefgh");
    open_line(&db, 3, "idle", json!({"outcome":"succeeded"}));
    db.execute_batch(r#"
        INSERT INTO session_part VALUES ('m2','different',2,'text','{"type":"text","text":"wrong chat"}');
        INSERT INTO session_message VALUES ('bad','ses_12345678901234567890123456','user',0,0,0,'{');
    "#).unwrap();
    let path = bed
        .home
        .path()
        .join(".local/share/vapor-opencode/allowance.json");
    let grant = |id: &str| {
        let mut ledger = Ledger::default();
        ledger.connection = Some(id.to_owned());
        let mut file =
            vapor_os::private_file::open(&path, vapor_os::private_file::Create::OpenOrCreate)
                .unwrap();
        file.set_len(0).unwrap();
        serde_json::to_writer(&mut file, &ledger).unwrap();
    };
    let read = || conversation(&bed.state, "open").unwrap_or_default();
    assert!(read().is_empty());
    grant(id);
    let words = read();
    assert_eq!(words.len(), 2);
    assert_eq!(words[0].text, "Check [redacted]");
    assert_eq!(words[1].text, "Answer [redacted]");
    // A shell start has no board choice. Two matches must stay private.
    let mut shell = row.clone();
    shell.facets.remove(vapor_proto::dispatch::Started::FACET);
    bed.put(shell);
    assert!(read().is_empty());
    bed.put(row.clone());
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["open"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("open").len(), 2);
    grant("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(screen.next().await);
    assert!(screen.words("open").is_empty());
    assert!(read().is_empty());
    grant(id);
    row.cwd = "/unrelated".into();
    bed.put(row.clone());
    assert!(read().is_empty());
    row.cwd = "/work/api".into();
    row.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["id"] = json!("ses_bad");
    db.execute("UPDATE session_v2 SET id='ses_bad'", [])
        .unwrap();
    db.execute("UPDATE session_message SET session_id='ses_bad'", [])
        .unwrap();
    bed.put(row);
    assert!(read().is_empty());
}

// [sessions.open] The client normalizes each block before reporting a
// completion. The live transcript can show its indentation independently.
#[tokio::test]
async fn notification_context_preserves_the_clients_completion_receipt() {
    use sha2::{Digest, Sha256};
    let bed = Bed::new().await;
    let blocks = json!([
        {"type":"text","text":"All requested work is complete."},
        {"type":"text","text":"    Tests passed."}
    ]);
    bed.append(
        &format!(".claude/projects/-work-api/{TALK}.jsonl"),
        &json!({"type":"assistant","message":{"role":"assistant","content":blocks,"stop_reason":"end_turn"}}),
    );
    bed.put(talks("b", "codex", OTHER));
    let path = format!(".codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{OTHER}.jsonl");
    for item in [
        json!({"type":"UserMessage","content":[{"type":"text","text":"One"}]}),
        json!({"type":"AgentMessage","phase":"final_answer","content":blocks}),
    ] {
        bed.append(
            &path,
            &json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}),
        );
    }
    let digest = |words: &str| <[u8; 32]>::from(Sha256::digest(words.as_bytes()));
    for id in ["a", "b"] {
        let state = bed.state.clone();
        crate::blocking::run(move || {
            let words = conversation(&state, id).unwrap();
            let displayed = &words.last().unwrap().text;
            assert_eq!(
                displayed,
                "All requested work is complete.\n    Tests passed."
            );
            let proof = digest("All requested work is complete.\nTests passed.");
            assert!(matches_finish(&state, id, digest("One"), proof), "{id}");
            assert!(!matches_finish(
                &state,
                id,
                digest("One"),
                digest(displayed)
            ));
        })
        .await
        .unwrap();
    }
}

// [sessions.open]
#[tokio::test(start_paused = true)]
async fn done_keeps_only_a_receipt_and_shows_the_full_verified_reply_on_return() {
    use crate::home::{actions, finish};
    use sha2::{Digest, Sha256};
    use vapor_proto::home::HomeReply;
    let bed = Bed::new().await;
    let reply = format!(
        "All requested work is complete.\n{}End of answer",
        "Fixture text.\n".repeat(560)
    );
    let digest: [u8; 32] = Sha256::digest(reply.as_bytes()).into();
    let (first, rest) = reply.split_once('\n').unwrap();
    bed.append(
        &format!(".claude/projects/-work-api/{TALK}.jsonl"),
        &json!({"type":"assistant","message":{"role":"assistant","content":[
            {"type":"text","text":first},{"type":"text","text":format!("    {rest}")}
        ]}}),
    );
    let mut done = bed.state.get_task("a").unwrap();
    done.state = vapor_proto::TaskState::Idle;
    finish::mark(&mut done, 23, digest);
    assert!(
        !serde_json::to_string(&done)
            .unwrap()
            .contains("Fixture text")
    );
    bed.put(done);
    let row = || sessions::read(&bed.state, &[]).1.remove(0);
    assert!(row().finished());
    assert_eq!(row().updated, 23);
    let mut screen = Screen::open(&bed, None).await;
    // A visible card can show only the opening of the verified answer.
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    let short = format!("{}…", &reply[..Recent::PREVIEW]);
    assert_eq!(screen.words("a"), [short.as_str()]);
    let mut detail = view(&["a"], &[]);
    detail.detail = true;
    bed.state
        .home_signal()
        .looks
        .update(None, detail.clone(), None);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), [reply.as_str()]);
    bed.state.home_signal().looks.update(None, detail, None);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), [reply.as_str()]);
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), [short.as_str()]);
    assert!(finish::archive(&bed.state, "a", 22).await.is_err());
    assert!(row().finished());
    assert!(matches!(
        finish::archive(&bed.state, "a", 23).await,
        Ok(HomeReply::Done)
    ));
    let archived = bed.state.get_task("a").unwrap();
    assert_eq!(actions::ended(&archived), Some(actions::Ended::Closed));
    assert_eq!(sessions::state_of(&archived), SessionState::Closed);
    assert!(sessions::read(&bed.state, &[]).1.is_empty());
}

// [sessions.open] Words can race the session refresh in either direction.
// The card must receive the saved answer after its old preview is retired,
// even when the screen keeps the same tiles in view.
#[tokio::test(start_paused = true)]
async fn a_saved_answer_follows_its_finished_session_in_both_orders() {
    use crate::home::finish;
    use sha2::{Digest, Sha256};
    for early in [true, false] {
        let bed = Bed::new().await;
        let mut eyes = Eyes::new(&bed.state, None);
        eyes.sessions(&sessions::read(&bed.state, &[]).1);
        bed.look(None, &["a"]);
        assert_eq!(eyes.news().await.recent[0].moments[0].text, "One");
        let answer = "The build failed.";
        bed.append(
            &format!(".claude/projects/-work-api/{TALK}.jsonl"),
            &json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"text","text":answer}
            ]}}),
        );
        let mut done = bed.state.get_task("a").unwrap();
        done.state = TaskState::Idle;
        finish::mark(&mut done, 150, Sha256::digest(answer.as_bytes()).into());
        if early {
            // The receipt is in the store while the feed waits to send Done.
            bed.put(done);
            assert!(eyes.news().await.recent.is_empty());
            eyes.sessions(&sessions::read(&bed.state, &[]).1);
        } else {
            // The old live read completes after the screen switched to Done.
            let release = eyes.hold_read().await;
            bed.put(done);
            eyes.sessions(&sessions::read(&bed.state, &[]).1);
            release.send(()).unwrap();
            assert!(eyes.news().await.recent.is_empty());
        }
        assert!(eyes.all().is_empty());
        let saved = eyes.news().await.recent;
        assert_eq!(saved[0].moments.len(), 1);
        assert_eq!(saved[0].moments[0].text, answer);
        assert!(eyes.news().await.recent.is_empty());
    }
}

// [sessions.open] A finished card never borrows another answer from the same file.
#[tokio::test(start_paused = true)]
async fn a_finished_card_refuses_an_unrelated_answer_and_rechecks_a_new_receipt() {
    use crate::home::finish;
    use sha2::{Digest, Sha256};
    let bed = Bed::new().await;
    let path = format!(".claude/projects/-work-api/{TALK}.jsonl");
    bed.append(
        &path,
        &json!({"type":"user","timestamp":vapor_update::rfc3339(120),
        "message":{"role":"user","content":"Test in CI."}}),
    );
    let answer = "Tests failed.";
    bed.append(
        &path,
        &json!({"type":"assistant","timestamp":vapor_update::rfc3339(130),
        "message":{"role":"assistant","content":[{"type":"text","text":answer}]}}),
    );
    let mut done = bed.state.get_task("a").unwrap();
    done.state = vapor_proto::TaskState::Idle;
    finish::mark(&mut done, 150, [0; 32]);
    bed.put(done.clone());
    let mut screen = Screen::open(&bed, None).await;
    bed.look(None, &["a"]);
    assert!(screen.next().await);
    assert!(screen.words("a").is_empty());
    finish::mark(&mut done, 151, Sha256::digest(answer.as_bytes()).into());
    bed.put(done);
    touch(&bed.state);
    assert!(screen.next().await);
    assert_eq!(screen.home.session("a").unwrap().updated, 151);
    assert!(screen.next().await);
    assert_eq!(screen.words("a"), [answer]);
    assert_eq!(
        screen.home.recent("a").unwrap().turn.unwrap().asked_at,
        Some(120)
    );
    assert!(!screen.next().await);
}

// [sessions.open] A busy client or a newer request cannot be closed on an older reply.
#[tokio::test]
async fn each_native_reader_can_verify_a_proposal_and_reject_a_late_one() {
    use sha2::{Digest, Sha256};
    let bed = Bed::new().await;
    let answer = "Yes, it is safe to close this session.\n\nThe changes merged.";
    let request = "Can I close this?";
    let digest: [u8; 32] = Sha256::digest(answer.as_bytes()).into();
    for provider in ["codex", "antigravity", "claude"] {
        let append = |asked: bool, text: &str| {
            match provider {
            "codex" => {
                let kind=if asked {"UserMessage"}else{"AgentMessage"};
                let item=json!({"type":kind,"content":[{"type":"text","text":text}]});
                let name=format!("rollout-2026-12-22T10-00-00-{OTHER}.jsonl");
                bed.append(&format!(".codex/sessions/2026/12/22/{name}"),
                    &json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}));
            }
            "antigravity" => {
                let kind=if asked {"USER_INPUT"}else{"PLANNER_RESPONSE"};
                let step=if text==request {1}else if asked {3}else{2};
                for name in ["transcript.jsonl","transcript_full.jsonl"] {
                    bed.append(&format!(".gemini/antigravity-cli/brain/{OTHER}/.system_generated/logs/{name}"),
                        &json!({"step_index":step,"type":kind,"status":"DONE","content":text}));
                }
            }
            _ if asked => bed.asks(OTHER,text),
            _ => bed.append(&format!(".claude/projects/-work-api/{OTHER}.jsonl"),
                 &json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":text}]}})),
        }
        };
        bed.put(talks("b", provider, OTHER));
        let matches = |asked, proof| {
            let state = bed.state.clone();
            crate::blocking::run(move || matches_finish(&state, "b", asked, proof))
        };
        let asked = Sha256::digest(request.as_bytes()).into();
        append(true, request);
        append(false, answer);
        assert!(matches(asked, digest).await.unwrap(), "{provider}");
        assert!(!matches(asked, [0; 32]).await.unwrap(), "{provider}");
        assert!(!matches([0; 32], digest).await.unwrap(), "{provider}");
        append(true, "Wait for the next build.");
        assert!(!matches(asked, digest).await.unwrap(), "{provider}");
    }
}
