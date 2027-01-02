// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One made-up mission, in files of the shape that Claude Code 2.1.357, Codex 0.180.0, and
//! Antigravity 1.6.3 write.

use super::Meter::{CatchingUp, Current};
use super::*;
use crate::missions::bench::task;
use crate::tasks::note_conversation;
use serde_json::{Value, json};
use std::io::Write as _;
use vapor_proto::home::Role;
use vapor_proto::missions::{Author, FACET, MissionRecord, facet};
use vapor_store::missions::NewMission;

/// 2026-12-20 12:00 UTC.
const NOON: Secs = 1_797_768_000;
const HOUR: Secs = 3_600;

/// Each of these costs a whole number of fuel: 20 and 10 with Opus, and 16 with Astra.
const WORK: Tokens = [10_000, 100_000, 0, 10_000, 3_000];
const HELP: Tokens = [10_000, 0, 10_000, 0, 500];
const OTHER: Tokens = [10_000, 100_000, 0, 0, 1_000];

// [usage.line] Open Home in the middle of a background scan. Only
// unfinished work can advance early, and only while a screen is open.
#[tokio::test(start_paused = true)]
async fn a_visible_backlog_resumes_without_waiting_a_second_per_batch() {
    use crate::home::recent::Eyes;
    use tokio::time::{Instant, timeout};

    let daemon = DaemonState::new(Default::default(), None, None);
    let mut waiting = Box::pin(pause(&daemon, true));
    let tick = Duration::from_millis(50);
    assert!(timeout(tick, &mut waiting).await.is_err());
    let screen = Eyes::new(&daemon, None);
    timeout(tick, &mut waiting).await.expect("screen opened");
    let start = Instant::now();
    timeout(tick, pause(&daemon, true))
        .await
        .expect("next batch");
    assert!(start.elapsed() > Duration::ZERO);
    let start = Instant::now();
    pause(&daemon, false).await;
    assert!(start.elapsed() >= LOOK);
    drop(screen);
    let start = Instant::now();
    pause(&daemon, true).await;
    assert!(start.elapsed() >= SOON);
}

fn time(at: Secs) -> String {
    const FIRST: Secs = NOON - 12 * HOUR - 19 * DAY;
    let (day, rest) = ((at - FIRST) / DAY, (at - FIRST) % DAY);
    let (hour, minute) = (rest / HOUR, rest % HOUR / 60);
    format!(
        "2026-12-{:02}T{hour:02}:{minute:02}:{:02}.250Z",
        day + 1,
        rest % 60
    )
}

/// An ID as Codex makes them, which begins with the time.
fn id(n: u64) -> String {
    let ms = NOON * 1_000;
    format!("{:08x}-{:04x}-7000-8000-{n:012}", ms >> 16, ms & 0xffff)
}

fn claude(request: &str, at: Secs, [input, read, write, hour, output]: Tokens) -> Value {
    json!({
        "type": "assistant", "uuid": format!("{request}-{at}"), "timestamp": time(at),
        "requestId": request, "message": {
            "id": format!("msg-{request}"), "role": "assistant", "model": "claude-opus-5-6",
            "content": [{"type": "text", "text": "made up"}],
            "usage": {
                "input_tokens": input, "cache_read_input_tokens": read,
                "cache_creation_input_tokens": write + hour, "output_tokens": output,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": write, "ephemeral_1h_input_tokens": hour
                }
            }
        }
    })
}

fn codex(own: &str, response: &str, at: Secs, model: &str, tokens: Tokens) -> Value {
    let [input, read, write, _, output] = tokens;
    json!({"timestamp": time(at), "type": "token_usage_record", "payload": {
        "thread_id": own, "response_id": response, "model": model, "usage": {
            "input_tokens": input + read + write, "cached_input_tokens": read,
            "cache_write_input_tokens": write, "output_tokens": output
        }
    }})
}

fn codex_head(own: &str, root: Option<&str>) -> Value {
    json!({"timestamp": time(NOON), "type": "session_meta", "payload": {
        "id": own, "session_id": root.unwrap_or(own), "parent_thread_id": root,
        "forked_from_id": root, "thread_source": root.map_or("user", |_| "subagent"),
        "base_instructions": "made up"
    }})
}

fn antigravity(step: u64, at: Secs, [input, read, _, _, output]: Tokens) -> Value {
    json!({
        "step_index": step, "type": "PLANNER_RESPONSE", "status": "DONE",
        "created_at": time(at), "model": "gemini-4-neon-xhigh", "content": "made up",
        "input_tokens": input, "cache_read_tokens": read, "output_tokens": output
    })
}

/// What a million tokens cost, in tenths of a US dollar, and the longest context with that
/// price. Zero stands for no price.
fn prices(provider: &str, model: &str) -> Option<(Tokens, u64)> {
    match (provider, model) {
        ("anthropic", "claude-opus-5-6") => Some(([40, 2, 50, 80, 200], u64::MAX)),
        ("openai", "gpt-6.3-astra") => Some(([80, 4, 100, 0, 400], 272_000)),
        ("google", "gemini-4-neon-xhigh") => Some(([30, 0, 0, 0, 150], u64::MAX)),
        _ => None,
    }
}

fn quote(provider: &str, model: &str, tokens: Tokens) -> Option<u64> {
    let (prices, most) = prices(provider, model)?;
    let read: u64 = tokens[..4].iter().sum();
    let priced = (0..5).all(|kind| tokens[kind] == 0 || prices[kind] > 0);
    let cost: u64 = tokens.iter().zip(prices).map(|(n, p)| n * p * 10).sum();
    (read <= most && priced).then_some(cost)
}

fn quotes(probes: &[Probe<'_>]) -> Result<Vec<Option<u64>>, ()> {
    Ok(probes
        .iter()
        .map(|p| quote(p.provider, p.model, p.tokens))
        .collect())
}

struct Bed {
    dir: tempfile::TempDir,
    books: Books,
    now: Secs,
    mission: MissionRecord,
    /// Trail doesn't answer.
    silent: bool,
    asked: usize,
}

impl Bed {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = VaporStore::open(&dir.path().join("vapor.db"), "host").unwrap();
        // The counting began before the mission.
        db.counted_missions(NOON - 60).unwrap();
        let new = NewMission {
            key: "docs".into(),
            title: "Docs".into(),
            brief: "Check the examples.".into(),
            folder: "/work/app".into(),
            by: Author::Person,
            auto_stop: None,
        };
        let (mission, _) = db.create_mission(&new, NOON).unwrap();
        Self {
            dir,
            books: Books::default(),
            now: NOON + 2 * HOUR,
            mission,
            silent: false,
            asked: 0,
        }
    }

    fn db(&self) -> VaporStore {
        VaporStore::open(&self.dir.path().join("vapor.db"), "host").unwrap()
    }

    /// Reuse the worker's files for a session outside the mission.
    fn personal_codex(&self, db: &VaporStore) -> TaskRecord {
        let mut task = db
            .mission_sessions(&self.mission.id)
            .unwrap()
            .into_iter()
            .find(|t| t.id == "w1")
            .unwrap();
        task.facets.remove(FACET);
        task
    }

    fn session(&self, name: &str, provider: ProviderKind, login: &str, conversation: &str) {
        let mut session = task(name);
        session.provider = provider;
        session.account_id = Some(AccountId(login.into()));
        (session.created_at_secs, session.updated_at_secs) = (NOON, NOON + HOUR);
        let mission = facet(&self.mission.id, Role::Worker);
        session.facets.insert(FACET.into(), mission);
        let native = json!({"provider": provider, "id": conversation, "account_id": login});
        session.facets.insert(NATIVE_SESSION_FACET.into(), native);
        self.db().upsert_task(&session).unwrap();
    }

    /// Changes the database behind the store's back.
    fn sql(&self, statement: &str) {
        let db = vapor_store::sqlite_ffi::open_raw_for_tests(self.path("vapor.db"));
        db.unwrap().execute_batch(statement).unwrap();
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn write(&self, file: &str, rows: &[Value]) {
        let path = self.path(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::File::options();
        let mut file = file.create(true).append(true).open(path).unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    }

    /// A sparse, malformed record that spans a whole meter batch.
    fn large_record(&self, path: &str) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.path(path))
            .unwrap();
        file.set_len(file.metadata().unwrap().len() + MOST).unwrap();
        writeln!(file).unwrap();
    }

    fn look(&mut self) -> bool {
        self.tries().unwrap()
    }

    fn logins(&self) -> [AccountRecord; 4] {
        let login = |id: &str, provider| AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: Some(self.path(id).to_string_lossy().into()),
            readiness: vapor_proto::AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        [
            login("one", ProviderKind::Claude),
            login("two", ProviderKind::Claude),
            login("codex", ProviderKind::Codex),
            login("agy", ProviderKind::Antigravity),
        ]
    }

    fn tries(&mut self) -> Result<bool, String> {
        let logins = self.logins();
        let (silent, asked) = (self.silent, &mut self.asked);
        let mut ask = |probes: &[Probe<'_>]| {
            *asked += 1;
            if silent {
                return Err(());
            }
            quotes(probes)
        };
        let db = VaporStore::open(&self.dir.path().join("vapor.db"), "host").unwrap();
        let home = self.dir.path().to_owned();
        let at = At {
            home: &home,
            logins: &logins,
            now: self.now,
            read_at: &|| self.now,
            offset: &|_| 0,
        };
        self.books.look(&db, &at, &mut ask)
    }

    fn fuel(&mut self) -> MissionFuel {
        while self.look() {}
        self.books.shown[&self.mission.id].fuel.unwrap_or_default()
    }

    /// A chat in Claude Code with a helper, a Codex worker with one, and an Antigravity
    /// worker.
    fn whole() -> Self {
        let bed = Self::new();
        bed.session("chat", ProviderKind::Claude, "one", &id(1));
        bed.session("w1", ProviderKind::Codex, "codex", &id(2));
        bed.session("w2", ProviderKind::Antigravity, "agy", &id(3));
        // Each block of an answer is a line, and each repeats the numbers. The first can come
        // before the model has finished.
        let early = claude("a", NOON + 60, [10_000, 100_000, 0, 10_000, 8]);
        let first = claude("a", NOON + 60, WORK);
        let second = claude("b", NOON + 120, WORK);
        bed.write(&chat("one"), &[early, first, second.clone(), second]);
        bed.write(&helper("one", "x"), &[claude("c", NOON + 90, HELP)]);
        let astra = "gpt-6.3-astra";
        let answer = codex(&id(2), "d", NOON + 60, astra, OTHER);
        bed.write(&rollout(2), &[codex_head(&id(2), None), answer.clone()]);
        // The helper starts with a copy of its parent.
        let own = codex(&id(4), "e", NOON + 90, astra, OTHER);
        let rows = [
            codex_head(&id(4), Some(&id(2))),
            codex_head(&id(2), None),
            answer,
            own,
        ];
        bed.write(&rollout(4), &rows);
        bed.write(
            &steps(),
            &[antigravity(2, NOON + 60, [10_000, 0, 0, 0, 2_000])],
        );
        bed
    }
}

fn chat(login: &str) -> String {
    format!("{login}/projects/-work-app/{}.jsonl", id(1))
}

fn helper(login: &str, name: &str) -> String {
    format!(
        "{login}/projects/-work-app/{}/subagents/agent-{name}.jsonl",
        id(1)
    )
}

fn rollout(n: u64) -> String {
    format!(
        "codex/sessions/2026/12/20/rollout-2026-12-20T12-00-00-{}.jsonl",
        id(n)
    )
}

fn steps() -> String {
    format!(
        "agy/brain/{}/.system_generated/logs/transcript.jsonl",
        id(3)
    )
}

/// Two answers of 20 in the chat and 10 for its helper, 16 for the Codex worker and as much
/// for its helper, and 6 for Antigravity.
const ALL: u32 = 88;

// [sessions.live] A helper has its own file but belongs to its lead's session,
// even when we rediscover the files after restoring a mission's cursors.
#[test]
fn helpers_keep_their_session_across_restarts() {
    let mut bed = Bed::whole();
    for _ in 0..2 {
        assert_eq!(bed.fuel(), exactly(ALL));
        let files = &bed.books.files[&bed.mission.id];
        let owner = |name: &str| {
            let file = files.iter().find(|f| f.path == bed.path(name)).unwrap();
            file.owner.as_ref().unwrap()
        };
        assert_eq!(owner(&rollout(4)).root, id(2));
        assert_eq!(owner(&rollout(4)).login.0, "codex");
        assert_eq!(owner(&chat("one")).root, id(1));
        bed.books = Books::default();
    }
}

// [usage.line] [missions.fuel] A path discovered twice keeps its cursor,
// first owner, and original slot even across a new discovery pass.
#[test]
fn discovery_updates_one_cursor_per_path_in_reading_order() {
    let owner = |root: &str| Owner {
        login: AccountId("account".into()),
        root: root.into(),
    };
    let mut rows = Vec::new();
    for _ in 0..2 {
        let mut files = Listing::new(&mut rows);
        assert!(files.positions.is_none());
        let reader = || Reader::new(Writer::Codex, "file");
        files.follow("z".into(), reader(), 10, None);
        files.follow("a".into(), reader(), 7, None);
        files.follow("z".into(), reader(), 5, Some(owner("first")));
        files.follow(
            "z".into(),
            Reader::new(Writer::Claude, "other"),
            6,
            Some(owner("later")),
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, Path::new("z"));
        assert_eq!(rows[0].owner.as_ref().unwrap().root, "first");
        assert_eq!(rows[0].reader, reader());
        assert_eq!(rows[0].since, 5);
        assert_eq!(rows[1].path, Path::new("a"));
    }
}

// [sessions.live] The chart and token meters have independent cursors. Reading
// the chart, replaying a file, and interrupting a read cannot change a limit.
#[test]
fn session_charts_include_helpers_but_only_once() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let chat = bed
        .db()
        .mission_sessions(&bed.mission.id)
        .unwrap()
        .into_iter()
        .find(|t| t.id == "chat")
        .unwrap();
    let files = &bed.books.files[&bed.mission.id];
    let mut reader = history::Session::default();
    let mut budget = 1;
    assert_eq!(
        reader.read(files, &chat, NOON..=bed.now, &mut budget, || false),
        history::Progress::Rebuilding
    );
    for _ in 0..2 {
        budget = MOST;
        assert_eq!(
            reader.read(files, &chat, NOON..=bed.now, &mut budget, || false),
            history::Progress::Finished
        );
        let chart = reader.totals(NOON, bed.now).unwrap().chart("chat", |row| {
            let key = listed(&row.client, &row.model).unwrap();
            bed.books.prices[&(key.0, key.1.to_owned())].clone()
        });
        assert!(!chart.partial);
        assert_eq!(chart.microfuel.iter().sum::<u64>(), 50_000_000);
        assert_eq!(chart.start, NOON);
        assert_eq!(chart.microfuel.last(), Some(&0));
    }
    assert_eq!(bed.fuel(), exactly(ALL));
}

// [sessions.live] [missions.fuel] A chart can span more than a meter scan.
// Open it during the first count and again with only a saved meter cursor.
#[tokio::test(start_paused = true)]
async fn the_first_chart_includes_both_sides_of_a_large_transcript() {
    use crate::home::recent::View;
    use crate::home::sessions::tests::shown;

    let mut bed = Bed::new();
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    let path = chat("one");
    bed.write(&path, &[claude("first", NOON, WORK)]);
    bed.large_record(&path);
    bed.write(&path, &[claude("last", bed.now, HELP)]);
    bed.write(&helper("one", "x"), &[claude("helper", NOON + HOUR, HELP)]);

    let db = bed.db();
    let state = DaemonState::new(Default::default(), None, None);
    state
        .hold_tasks()
        .upsert(db.mission_sessions(&bed.mission.id).unwrap().remove(0));
    let looks = &state.home_signal().looks;
    let _feed = looks.open(None, "test".into());
    let open = || {
        looks.update(
            None,
            View {
                detail: true,
                tiles: vec!["chat".into()],
                ..View::default()
            },
            None,
        )
    };
    assert!(open());
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    let check = || {
        let charts = state.used().charts(&[], &[shown("chat")]);
        assert_eq!(charts.len(), 1);
        let chart = &charts[0];
        assert_eq!(chart.microfuel.first(), Some(&20_000_000));
        assert_eq!(chart.microfuel.last(), Some(&10_000_000));
        assert_eq!(chart.microfuel.iter().sum::<u64>(), 40_000_000);
        assert!(!chart.partial);
    };
    let mut price = quotes;
    // At the end of a time slice, save the position without pricing a prefix.
    let mut interrupted = Books::default();
    let mut no_quote = |_: &[Probe<'_>]| panic!("unfinished chart");
    assert!(interrupted.charts(&state, &db, &at, CatchingUp, || false, &mut no_quote));
    assert!(state.used().charts(&[], &[shown("chat")]).is_empty());
    assert_eq!(interrupted.readers.len(), 1);
    assert!(!interrupted.charts(&state, &db, &at, CatchingUp, || false, &mut price));
    check();
    // A new scan keeps the last finished chart until it can replace it.
    interrupted.readers.clear();
    assert!(interrupted.charts(&state, &db, &at, CatchingUp, || false, &mut no_quote));
    check();
    // Stop at the next batch if the reader closed during a scan.
    let close = || {
        looks.update(None, View::default(), None);
        true
    };
    let mut cancelled = Books::default();
    assert!(!cancelled.charts(&state, &db, &at, CatchingUp, close, &mut no_quote));
    assert!(cancelled.readers.is_empty());
    assert!(state.used().charts(&[], &[shown("chat")]).is_empty());

    assert!(open());
    assert!(bed.books.refresh(&state, &db, &at, &mut price).unwrap());
    // Seeing the full chart cannot authorize a mission on a partial count.
    assert!(state.used().of(&bed.mission.id).week.is_none());
    check();
    assert!(!bed.books.refresh(&state, &db, &at, &mut price).unwrap());
    check();
    assert_eq!(state.used().of(&bed.mission.id).fuel, Some(exactly(40)));
    let missions = || state.used().charts.lock().unwrap().missions.clone();
    let complete = missions();
    assert!(complete.contains_key(&bed.mission.id));
    assert!(
        !bed.books
            .charts(&state, &db, &at, CatchingUp, || true, &mut no_quote)
    );
    assert_eq!(missions(), complete);

    let mut restarted = Books::default();
    let fresh = DaemonState::new(Default::default(), None, None);
    fresh.hold_tasks().upsert(state.get_task("chat").unwrap());
    let _pane = fresh.used().pane_reader("chat");
    assert!(!restarted.refresh(&fresh, &db, &at, &mut price).unwrap());
    assert_eq!(
        fresh.used().charts(&[], &[shown("chat")]),
        state.used().charts(&[], &[shown("chat")])
    );
    assert_eq!(bed.fuel(), exactly(40));
}

// [sessions.live] One native conversation can resume in a second session.
// Its old messages remain in the file, but only the new work belongs here.
#[test]
fn a_reopened_conversation_counts_only_the_new_answers_in_the_new_session() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let began = NOON + 100;
    let mut reopened = bed
        .db()
        .mission_sessions(&bed.mission.id)
        .unwrap()
        .into_iter()
        .find(|t| t.id == "chat")
        .unwrap();
    reopened.id = "reopened".into();
    reopened.created_at_secs = began;
    let mut reader = history::Session::default();
    let mut budget = MOST;
    let files = &bed.books.files[&bed.mission.id];
    assert_eq!(
        reader.read(files, &reopened, NOON..=bed.now, &mut budget, || false),
        history::Progress::Finished
    );
    let chart = reader
        .totals(began, bed.now)
        .unwrap()
        .chart("reopened", |row| {
            let key = listed(&row.client, &row.model).unwrap();
            bed.books.prices[&(key.0, key.1.to_owned())].clone()
        });
    assert!(!chart.partial);
    assert_eq!(chart.microfuel.iter().sum::<u64>(), 20_000_000);
}

// [sessions.live] A tile never initiates a transcript replay. Opening its
// details prices just this session. Leaving the reader frees the cursors.
#[test]
fn the_session_chart_follows_the_selected_reader_only() {
    use crate::home::recent::View;
    use crate::home::sessions::tests::shown;
    use vapor_proto::work::Subject;
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let db = bed.db();
    let state = DaemonState::new(Default::default(), None, None);
    for mut task in db.mission_sessions(&bed.mission.id).unwrap() {
        if task.id == "chat" {
            task.state = vapor_proto::TaskState::Idle;
        }
        state.hold_tasks().upsert(task);
    }
    let logins = bed.logins();
    let now = bed.now;
    let at = At {
        home: bed.dir.path(),
        logins: &logins,
        now,
        read_at: &|| now,
        offset: &|_| 0,
    };
    let looks = &state.home_signal().looks;
    let _feed = looks.open(None, "test".into());
    let select = |books: &mut Books, id: &str, detail| {
        let view = View {
            detail,
            tiles: vec![id.into()],
            ..View::default()
        };
        looks.update(None, view, None);
        assert!(
            !books.charts(&state, &db, &at, Current, || true, &mut |_| panic!(
                "price already known"
            ))
        );
        assert_eq!(books.readers.len(), usize::from(detail));
        state.used().charts(&[], &[shown("chat"), shown("w1")])
    };
    assert!(select(&mut bed.books, "chat", false).is_empty());
    // The helper answers more than a minute after the lead went idle.
    // Keep the cursor live and include this answer again when it resumes.
    let first = select(&mut bed.books, "chat", true);
    assert_eq!(first[0].microfuel.iter().sum::<u64>(), 50_000_000);
    bed.write(
        &helper("one", "x"),
        &[claude("late", NOON + HOUR + 600, HELP)],
    );
    let idle = select(&mut bed.books, "chat", true);
    assert_eq!(idle[0].microfuel.iter().sum::<u64>(), 60_000_000);
    assert_eq!(idle[0].microfuel.last(), Some(&10_000_000));
    state.used().fail();
    assert!(state.used().charts(&[], &[shown("chat")]).is_empty());
    assert!(state.used().ended(true));
    let mut resumed = state.get_task("chat").unwrap();
    resumed.state = vapor_proto::TaskState::Working;
    state.hold_tasks().upsert(resumed);
    for (id, amount) in [("chat", 60), ("w1", 32)] {
        let charts = select(&mut bed.books, id, true);
        assert_eq!(charts.len(), 1);
        assert_eq!(charts[0].subject, Subject::Session(id.into()));
        assert_eq!(charts[0].microfuel.iter().sum::<u64>(), amount * 1_000_000);
        assert!(!charts[0].partial);
    }
    assert!(select(&mut bed.books, "w1", false).is_empty());
    // Revisiting the idle prompt nine days later still shows the work
    // leading up to that prompt and the helper's last reply.
    let mut idle = state.get_task("chat").unwrap();
    idle.state = vapor_proto::TaskState::Idle;
    state.hold_tasks().upsert(idle);
    looks.update(
        None,
        View {
            detail: true,
            tiles: vec!["chat".into()],
            ..View::default()
        },
        None,
    );
    let later = At {
        now: now + 9 * DAY,
        ..at
    };
    assert!(
        !bed.books
            .charts(&state, &db, &later, Current, || true, &mut |_| Err(()))
    );
    let older = state.used().charts(&[], &[shown("chat")]);
    assert_eq!(older[0].start, NOON);
    assert_eq!(older[0].microfuel.iter().sum::<u64>(), 60_000_000);
    assert_eq!(bed.fuel(), exactly(ALL + 10));
}

// [sessions.live] Looking back at the last week of an older session must
// neither advance the token cursors nor drop a helper after a restart.
#[test]
fn an_old_idle_session_finds_its_helpers_outside_the_token_window() {
    use crate::home::recent::View;
    use crate::home::sessions::tests::shown;
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let db = bed.db();
    let mut task = bed.personal_codex(&db);
    task.state = vapor_proto::TaskState::Idle;
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let looks = &state.home_signal().looks;
    let _feed = looks.open(None, "test".into());
    let detail = View {
        detail: true,
        tiles: vec![task.id.clone()],
        ..View::default()
    };
    let logins = bed.logins();
    let now = bed.now + 17 * DAY;
    let at = At {
        home: bed.dir.path(),
        logins: &logins,
        now,
        read_at: &|| now,
        offset: &|_| 0,
    };
    let mut books = Books::default();
    assert!(!books.count_sessions(&db, &at, &[task]).unwrap());
    assert_eq!(books.sessions.len(), 1);
    let file = bed.path(&rollout(4));
    let helper = || db.token_reader(&file.to_string_lossy()).unwrap();
    assert!(helper().is_none());
    // A helper outside the meter needs fresh discovery on every visit.
    // It need not be reread if all the same files are found.
    bed.large_record(&rollout(4));
    for (elapsed, reprice) in [(0, true), (1, false), (DAY + 1, true)] {
        let at = At {
            now: now + elapsed,
            ..at
        };
        looks.update(None, detail.clone(), None);
        let mut asked = false;
        let mut price = |probes: &[Probe<'_>]| {
            asked = true;
            quotes(probes)
        };
        assert!(!books.charts(&state, &db, &at, Current, || elapsed != 1, &mut price));
        let charts = state.used().charts(&[], &[shown("w1")]);
        assert_eq!(charts.len(), 1);
        assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 32_000_000);
        assert!(!charts[0].partial);
        assert!(books.prices.is_empty());
        assert_eq!(books.sessions.len(), 1);
        assert!(helper().is_none());
        looks.update(None, View::default(), None);
        assert!(!books.charts(&state, &db, &at, Current, || true, &mut price));
        assert_eq!(asked, reprice);
        assert!(books.readers.is_empty());
    }
}

// [sessions.live] The meter may be busy with another session when a helper
// starts days after its parent's last prompt.
#[test]
fn an_idle_reader_finds_later_helpers_during_catch_up() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let mut task = bed.personal_codex(&db);
    task.state = vapor_proto::TaskState::Idle;
    db.upsert_task(&task).unwrap();
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task);
    let _pane = state.used().pane_reader("w1");
    let now = NOON + 3 * DAY;
    bed.write(
        &rollout(5).replace("/12/20/", "/12/23/"),
        &[
            codex_head(&id(5), Some(&id(2))),
            codex(&id(5), "late", now, "gpt-6.3-astra", OTHER),
        ],
    );
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now,
        read_at: &|| now,
        offset: &|_| 0,
    };
    let mut books = Books::default();
    let mut price = quotes;
    assert!(!books.charts(&state, &db, &at, CatchingUp, || true, &mut price));
    let charts = state.used().charts(&[], &[shown("w1")]);
    assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 48_000_000);
    assert!(books.sessions.is_empty());

    // A first open on the last catch-up pass needs discovery too.
    // The meter doesn't list new sessions until the following pass.
    let mut finishing = Books {
        catching_up: true,
        ..Books::default()
    };
    assert!(!finishing.refresh(&state, &db, &at, &mut price).unwrap());
    assert_eq!(state.used().charts(&[], &[shown("w1")]), charts);
}

// [sessions.live] A helper can write today's answer to a rollout it
// opened before the chart's week began.
#[test]
fn the_first_chart_finds_an_older_helpers_new_answer() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let mut task = bed.personal_codex(&db);
    task.state = vapor_proto::TaskState::Working;
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let pane = state.used().pane_reader("w1");
    let now = NOON + 9 * DAY - 2;
    bed.large_record(&rollout(2));
    for n in [2, 4] {
        bed.write(
            &rollout(n),
            &[codex(
                &id(n),
                &format!("new-{n}"),
                now,
                "gpt-6.3-astra",
                OTHER,
            )],
        );
    }
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now,
        read_at: &|| now,
        offset: &|_| 0,
    };
    let mut books = Books::default();
    let mut price = quotes;
    assert!(!books.charts(&state, &db, &at, CatchingUp, || true, &mut price));
    let first = state.used().charts(&[], &[shown("w1")]);
    while books
        .count_sessions(&db, &at, std::slice::from_ref(&task))
        .unwrap()
    {}
    assert!(!books.charts(&state, &db, &at, Current, || true, &mut price));
    assert_eq!(first[0].microfuel.iter().sum::<u64>(), 32_000_000);
    assert_eq!(first, state.used().charts(&[], &[shown("w1")]));
    drop(pane);
    assert!(!books.charts(&state, &db, &at, Current, || false, &mut price));
    // The rolling week moves every second. Its bars move only at
    // the next interval. Reuse the counts up to that boundary.
    let _pane = state.used().pane_reader("w1");
    let same = At { now: now + 1, ..at };
    assert!(!books.charts(&state, &db, &same, Current, || false, &mut price));
    assert_eq!(first, state.used().charts(&[], &[shown("w1")]));
    let moved = At { now: now + 3, ..at };
    assert!(books.charts(&state, &db, &moved, Current, || false, &mut price));
    assert!(!books.charts(&state, &db, &moved, Current, || true, &mut price));
    assert_ne!(
        first[0].start,
        state.used().charts(&[], &[shown("w1")])[0].start
    );
}

// [sessions.live] The meter can finish its backlog before it looks for
// new helpers again. The chart must finish the helper it already found.
#[test]
fn a_chart_keeps_its_helper_across_the_last_meter_batch() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let task = bed.personal_codex(&db);
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let _pane = state.used().pane_reader("w1");
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    let mut books = Books::default();
    assert!(!books.count_sessions(&db, &at, &[task]).unwrap());
    let file = rollout(5);
    let answer = |name| codex(&id(5), name, bed.now, "gpt-6.3-astra", OTHER);
    bed.write(&file, &[codex_head(&id(5), Some(&id(2))), answer("first")]);
    bed.large_record(&file);
    bed.write(&file, &[answer("last")]);
    let mut price = quotes;
    assert!(books.charts(&state, &db, &at, CatchingUp, || false, &mut price));
    assert!(state.used().charts(&[], &[shown("w1")]).is_empty());
    assert!(!books.charts(&state, &db, &at, Current, || true, &mut price));
    let charts = state.used().charts(&[], &[shown("w1")]);
    assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 64_000_000);
    assert!(!charts[0].partial);
}

// [sessions.live] Only the aggregate for an unchanged chart can survive
// closing the pane. Fresh marks and prices belong to the new visit.
#[test]
fn reopening_a_large_chart_reuses_only_unchanged_counts() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let task = bed.personal_codex(&db);
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    let mut books = Books::default();
    let root = rollout(2);
    bed.large_record(&root);
    while books
        .count_sessions(&db, &at, std::slice::from_ref(&task))
        .unwrap()
    {}
    let open = || state.used().pane_reader("w1");
    let chart = || state.used().charts(&[], &[shown("w1")]);
    let read = |books: &mut Books, more: bool| {
        books.charts(&state, &db, &at, Current, || more, &mut quotes)
    };
    let pane = open();
    // The first open can race the meter. Trust its sums on a return
    // only after rediscovering the complete list of inputs.
    assert!(!books.charts(&state, &db, &at, CatchingUp, || true, &mut quotes));
    let first = chart();
    assert_eq!(first[0].microfuel.iter().sum::<u64>(), 32_000_000);
    assert!(!first[0].partial);
    drop(pane);
    assert!(!read(&mut books, false));
    assert!(books.readers.is_empty() && chart().is_empty());
    let pane = open();
    assert!(!read(&mut books, false), "reopening must fit in one batch");
    assert_eq!(chart(), first);
    // The saved bars carry counts. A fresher mission price applies even
    // when the reader can skip all transcript bytes.
    let key = ("openai", "gpt-6.3-astra".to_owned());
    let mut newer = books.chart_prices[&key].clone();
    newer.asked = Some(bed.now + 1);
    newer.rates = newer.rates.map(|rate| rate.map(|n| n * 2));
    books.prices.insert(key.clone(), newer);
    assert!(!read(&mut books, false));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 64_000_000);
    books.prices.remove(&key);
    books.chart_prices.clear();
    // A helper can disappear while a reopened chart is visible. Withdraw
    // the old total immediately, even if its replacement needs two reads.
    let helper = bed.path(&rollout(4));
    let aside = bed.path("aside");
    std::fs::rename(&helper, &aside).unwrap();
    assert!(read(&mut books, false));
    assert!(chart().is_empty());
    assert!(!read(&mut books, true));
    assert!(chart()[0].partial);
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 16_000_000);
    std::fs::rename(aside, helper).unwrap();
    assert!(!read(&mut books, true));
    assert_eq!(chart(), first);
    drop(pane);
    assert!(!read(&mut books, false));

    // A file that joins the session changes the chart even with an
    // unchanged parent. The partial reread must not publish old bars.
    bed.write(
        &rollout(5),
        &[
            codex_head(&id(5), Some(&id(2))),
            codex(&id(5), "joined", NOON + 120, "gpt-6.3-astra", OTHER),
        ],
    );
    while books
        .count_sessions(&db, &at, std::slice::from_ref(&task))
        .unwrap()
    {}
    let pane = open();
    assert!(read(&mut books, false));
    assert!(chart().is_empty());
    assert!(!read(&mut books, true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 48_000_000);
    // Replace the helper with an equally long file, preserving its
    // modification time. Its new answer supersedes the previous one.
    let path = bed.path(&rollout(5));
    let before = path.metadata().unwrap();
    let replacement = bed.path("replacement");
    bed.write(
        "replacement",
        &[
            codex_head(&id(5), Some(&id(2))),
            codex(&id(5), "second", NOON + 120, "gpt-6.3-astra", OTHER),
        ],
    );
    assert_eq!(replacement.metadata().unwrap().len(), before.len());
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    std::fs::rename(replacement, path).unwrap();
    assert!(read(&mut books, false));
    assert!(chart().is_empty(), "the live reader also lost an input");
    assert!(!read(&mut books, true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 48_000_000);
    // A rewrite can keep the inode and grow. Do not carry the previous
    // answer into the next aggregate when the client replaces its bytes.
    std::fs::write(bed.path(&rollout(5)), b"").unwrap();
    bed.write(
        &rollout(5),
        &[
            codex_head(&id(5), Some(&id(2))),
            codex(&id(5), "replacement", NOON + 120, "gpt-6.3-astra", OTHER),
        ],
    );
    assert!(!read(&mut books, true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 48_000_000);
    drop(pane);
    assert!(!read(&mut books, false));

    // A changed helper must also invalidate the aggregate.
    bed.write(
        &rollout(4),
        &[codex(&id(4), "later", NOON + 180, "gpt-6.3-astra", OTHER)],
    );
    let pane = open();
    assert!(read(&mut books, false));
    assert!(chart().is_empty());
    assert!(!read(&mut books, true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 64_000_000);
    drop(pane);
    assert!(!read(&mut books, false));

    let mut switched = task;
    switched.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["account_id"] = json!("other");
    state.hold_tasks().upsert(switched);
    let _pane = open();
    assert!(!read(&mut books, false));
    assert!(chart().is_empty());
    let expired = At {
        now: bed.now + 60,
        ..at
    };
    assert!(!books.charts(&state, &db, &expired, Current, || false, &mut quotes));
    assert!(books.recent.is_none());
}

// [sessions.live] Matching the end of the old bytes lets a live reader
// follow an append. It cannot prove that the entire prefix is unchanged.
#[test]
fn a_chart_built_by_following_growth_needs_a_full_read_on_return() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let task = bed.personal_codex(&db);
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    let root = rollout(2);
    bed.large_record(&root);
    let mut books = Books::default();
    while books
        .count_sessions(&db, &at, std::slice::from_ref(&task))
        .unwrap()
    {}
    let mut read = |more: bool| books.charts(&state, &db, &at, Current, || more, &mut quotes);
    let chart = || state.used().charts(&[], &[shown("w1")]);
    let pane = state.used().pane_reader("w1");
    assert!(!read(true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 32_000_000);

    // Overwrite a count in the first record without moving the tail.
    let mut changed = OTHER;
    changed[4] = 2_000;
    let answer = codex(&id(2), "d", NOON + 60, "gpt-6.3-astra", changed);
    let mut file = std::fs::File::options()
        .write(true)
        .open(bed.path(&root))
        .unwrap();
    writeln!(file, "{}\n{answer}", codex_head(&id(2), None)).unwrap();
    bed.write(
        &root,
        &[codex(&id(2), "next", NOON + 120, "gpt-6.3-astra", OTHER)],
    );
    assert!(!read(false), "the open reader can follow the append");
    drop(pane);
    assert!(!read(false));
    let _pane = state.used().pane_reader("w1");
    assert!(read(false), "the old prefix needs verification");
    assert!(chart().is_empty());
    assert!(!read(true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 52_000_000);
    // Once the full chart is visible, a long ordinary append leaves
    // it in place until the reader finishes the new answer.
    let previous = chart();
    bed.large_record(&root);
    bed.write(
        &root,
        &[codex(&id(2), "later", NOON + 180, "gpt-6.3-astra", OTHER)],
    );
    assert!(read(false));
    assert_eq!(chart(), previous);
    assert!(!read(true));
    assert_eq!(chart()[0].microfuel.iter().sum::<u64>(), 68_000_000);
}

// [missions.fuel] A chart can encounter a new model before its price is
// known. A mission using it immediately afterwards gets a fresh quote.
#[test]
fn a_missing_chart_price_never_delays_a_mission_price() {
    use crate::home::recent::View;
    let mut bed = Bed::whole();
    let db = bed.db();
    let task = bed.personal_codex(&db);
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task.clone());
    let looks = &state.home_signal().looks;
    let _feed = looks.open(None, "test".into());
    looks.update(
        None,
        View {
            detail: true,
            tiles: vec![task.id.clone()],
            ..View::default()
        },
        None,
    );
    let logins = bed.logins();
    let now = bed.now;
    let at = At {
        home: bed.dir.path(),
        logins: &logins,
        now,
        read_at: &|| now,
        offset: &|_| 0,
    };
    assert!(!bed.books.count_sessions(&db, &at, &[task]).unwrap());
    let mut asked = 0;
    for _ in 0..2 {
        assert!(
            !bed.books
                .charts(&state, &db, &at, Current, || true, &mut |probes| {
                    asked += 1;
                    assert_eq!(probes.len(), 6);
                    Ok(vec![None; probes.len()])
                })
        );
    }
    assert_eq!(asked, 1);
    looks.update(None, View::default(), None);
    let mut no_quote = |_: &[Probe<'_>]| unreachable!();
    assert!(
        !bed.books
            .charts(&state, &db, &at, Current, || true, &mut no_quote)
    );
    assert!(bed.books.chart_prices.is_empty());
    assert_eq!(bed.fuel(), exactly(ALL));
}

// [missions.fuel] Display the same seven local days and fractional amounts
// that govern the mission, without rounding each day up to a whole fuel.
#[test]
fn fuel_chart_shares_the_mission_window() {
    let mut bed = Bed::whole();
    bed.now += 2 * DAY;
    bed.write(&chat("one"), &[claude("another", bed.now, HELP)]);
    assert_eq!(bed.fuel(), exactly(ALL + 10));
    let week = &bed.books.shown[&bed.mission.id].week.unwrap();
    let chart = history::mission(&bed.mission.id, week, bed.now);
    assert_eq!(chart.start, NOON - 12 * HOUR - 4 * DAY);
    assert_eq!(chart.microfuel, [0, 0, 0, 0, 88_000_000, 0, 10_000_000]);
}

fn exactly(fuel: u32) -> MissionFuel {
    MissionFuel {
        week: fuel,
        all: fuel,
        ..MissionFuel::default()
    }
}

fn at_least(fuel: u32) -> MissionFuel {
    MissionFuel {
        gap: Some(Gap::Week),
        ..exactly(fuel)
    }
}

// [usage.login] An unreadable transcript is not new evidence that a helper
// is still running. Restoring it should pick up the same cursor.
#[test]
fn a_failed_scan_does_not_renew_a_helpers_last_sighting() {
    use crate::home::sessions::tests::shown;
    let mut bed = Bed::new();
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    let db = bed.db();
    let mut task = db.mission_sessions(&bed.mission.id).unwrap().remove(0);
    task.state = vapor_proto::TaskState::Working;
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(task);
    let mut session = shown("chat");
    session.login = Some("one".into());
    session.state = vapor_proto::home::SessionState::Working;
    let logins = bed.logins();
    let scan = |books: &mut Books, now| {
        let at = At {
            home: bed.dir.path(),
            logins: &logins,
            now,
            read_at: &|| now,
            offset: &|_| 0,
        };
        books
            .refresh(&state, &db, &at, &mut |probes| Ok(vec![None; probes.len()]))
            .unwrap();
        let usage = crate::home::usage::screen(
            &state,
            now,
            Some(logins.to_vec()),
            std::slice::from_ref(&session),
        )
        .0;
        usage.logins.iter().find(|l| l.id == "one").unwrap().agents
    };
    let start = json!({"timestamp":time(bed.now),"type":"user","toolUseResult":{"status":"async_launched","agentId":"helper"}});
    bed.write(&chat("one"), &[start]);
    assert_eq!(scan(&mut bed.books, bed.now), Some(2));
    let path = bed.path(&chat("one"));
    let away = bed.path("away");
    std::fs::rename(&path, &away).unwrap();
    for wait in [30, 60, 90] {
        scan(&mut bed.books, bed.now + wait);
    }
    assert_eq!(scan(&mut bed.books, bed.now + 120), Some(1));
    std::fs::rename(&away, &path).unwrap();
    assert_eq!(scan(&mut bed.books, bed.now + 150), Some(2));
}

// [usage.line] A failed cursor write rolls back its counts. Retrying after a
// daemon restart includes the new line once, without charging a mission.
#[test]
fn a_session_outside_a_mission_contributes_to_rates_after_a_restart() {
    let mut bed = Bed::new();
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    let db = bed.db();
    let mut tasks = db.mission_sessions(&bed.mission.id).unwrap();
    tasks[0].facets.remove(FACET);
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    bed.write(&chat("one"), &[claude("a", NOON + HOUR, WORK)]);
    assert!(!bed.books.count_sessions(&db, &at, &tasks).unwrap());
    let rates = || db.token_rates(at.now).unwrap().unwrap().map(|r| r.tokens);
    assert_eq!(rates(), [123_000; 3]);
    bed.write(
        &chat("one"),
        &[
            claude("a", NOON + HOUR, WORK),
            claude("b", NOON + HOUR + 60, HELP),
        ],
    );
    bed.sql("CREATE TRIGGER stop BEFORE INSERT ON token_files BEGIN SELECT RAISE(ABORT, 'stopped'); END");
    assert!(bed.books.count_sessions(&db, &at, &tasks).is_err());
    assert_eq!(rates(), [123_000; 3]);
    bed.sql("DROP TRIGGER stop");
    let mut restarted = Books::default();
    assert!(!restarted.count_sessions(&db, &at, &tasks).unwrap());
    assert_eq!(rates(), [143_500; 3]);
    assert!(db.used_days(&bed.mission.id).unwrap().is_empty());
}

// [usage.line] Neither the start of a slow scan nor a quick change of login
// should lose an answer before the next complete five-minute interval.
#[test]
fn rates_follow_a_switch_before_discovery_and_an_answer_during_the_scan() {
    let mut bed = Bed::new();
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    let db = bed.db();
    let mut tasks = db.mission_sessions(&bed.mission.id).unwrap();
    let task = &mut tasks[0];
    task.facets.remove(FACET);
    note_conversation(
        task,
        ProviderKind::Codex,
        &AccountId("codex".into()),
        Some(&id(2)),
    );
    bed.write(&chat("one"), &[claude("a", bed.now - 60, WORK)]);
    bed.write(
        &rollout(2),
        &[
            codex_head(&id(2), None),
            codex(&id(2), "b", bed.now + 1, "gpt-6.3-astra", OTHER),
            codex(&id(2), "future", bed.now + DAY, "gpt-6.3-astra", OTHER),
        ],
    );
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now + 2,
        offset: &|_| 0,
    };
    assert!(!bed.books.count_sessions(&db, &at, &tasks).unwrap());
    assert_eq!(db.token_rates(bed.now).unwrap().unwrap()[0].tokens, 123_000);
    let next = At {
        now: bed.now + 300,
        read_at: &|| bed.now + 300,
        ..at
    };
    assert!(
        !Books::default()
            .count_sessions(&bed.db(), &next, &tasks)
            .unwrap()
    );
    assert_eq!(
        db.token_rates(next.now).unwrap().unwrap()[0].tokens,
        234_000
    );
    assert_eq!(
        db.token_rates(bed.now + DAY + 300).unwrap().unwrap()[0].tokens,
        0
    );
}

// [missions.fuel]
#[test]
fn a_mission_used_what_its_sessions_and_their_helpers_did_on_every_client() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    assert_eq!(bed.fuel(), exactly(ALL), "nothing counts again");
    // [usage.line] Two Claude answers, a helper, two Codex answers and Antigravity.
    let rates = bed.db().token_rates(bed.now).unwrap().unwrap();
    assert_eq!(rates.map(|r| r.tokens), [0, 500_500, 500_500]);
}

// [missions.fuel]
#[test]
fn a_conversation_on_another_login_adds_only_what_is_new() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let old = std::fs::read(bed.path(&chat("one"))).unwrap();
    bed.write(&chat("two"), &[]);
    std::fs::write(bed.path(&chat("two")), old).unwrap();
    bed.write(&chat("two"), &[claude("f", NOON + HOUR, WORK)]);
    // In a fork every old line stands again. Vapor never saw the conversation with `g`.
    let mut fork = [claude("a", NOON + 60, WORK), claude("g", NOON + 300, HELP)];
    for row in &mut fork {
        row["forkedFrom"] = json!({"sessionId": id(1), "messageUuid": "a"});
    }
    bed.write(&chat("two"), &fork);
    // Claude Code copies the files of helpers without a mark, with their old times.
    let copied = [
        claude("old", NOON - DAY, WORK),
        claude("c", NOON + 90, HELP),
    ];
    bed.write(&helper("two", "y"), &copied);
    bed.session("chat", ProviderKind::Claude, "two", &id(1));
    assert_eq!(bed.fuel(), exactly(ALL + 30));
}

// [missions.limit] Until everything is read, the mission may be at its limit.
#[test]
fn there_is_no_week_before_everything_was_read_once() {
    let mut bed = Bed::new();
    bed.session("w1", ProviderKind::Claude, "one", &id(1));
    let long = json!({"type": "user", "content": "x".repeat(1 << 20)});
    let mut rows = vec![long; 17];
    rows.push(claude("a", NOON + 60, WORK));
    bed.write(&chat("one"), &rows);
    let week = |bed: &Bed| bed.books.shown[&bed.mission.id].week;
    assert!(bed.look(), "one look doesn't read all of it");
    assert_eq!(week(&bed), None);
    assert_eq!(bed.fuel(), exactly(20));
    assert_eq!(week(&bed).map(|week| week.fuel()), Some(20));
}

// [missions.limit] The numbers of before say nothing about now.
#[test]
fn a_count_that_fails_again_and_again_is_no_count() {
    let mut bed = Bed::whole();
    let board = Board::default();
    let id = bed.mission.id.clone();
    let look = |bed: &mut Bed| {
        let looked = bed.tries();
        board.put(&bed.books.shown);
        board.ended(bed.books.whole);
        looked.is_ok()
    };
    assert!(look(&mut bed));
    let counted = |board: &Board| board.of(&id).week.map(|week| week.fuel());
    assert_eq!((counted(&board), board.fails()), (Some(ALL), false));
    bed.sql("ALTER TABLE used_days RENAME COLUMN output TO elsewhere");
    for _ in 1..TRIES {
        assert!(!look(&mut bed));
        assert_eq!((counted(&board), board.fails()), (Some(ALL), false));
    }
    assert!(!look(&mut bed));
    assert_eq!((counted(&board), board.fails()), (None, true));
    // The screen keeps the last number, and says that it may be too low by now.
    assert_eq!(board.of(&id).fuel, Some(at_least(ALL)));
    bed.sql("ALTER TABLE used_days RENAME COLUMN elsewhere TO output");
    assert!(look(&mut bed));
    assert_eq!((counted(&board), board.fails()), (Some(ALL), false));
    assert_eq!(board.of(&id).fuel, Some(exactly(ALL)));
}

// [missions.limit] Each turn of a manager asks for a look. That makes no broken count out of a
// moment's trouble.
#[tokio::test(start_paused = true)]
async fn a_moments_trouble_is_no_broken_count() {
    let home = tempfile::tempdir().unwrap();
    let pool = Some(home.path().join("pool.json"));
    let state = DaemonState::load_or_new(Default::default(), pool, None).unwrap();
    let state = state.with_home_dir(home.path().into());
    state.vapor_store().unwrap();
    let db = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    db.execute_batch("ALTER TABLE missions RENAME TO elsewhere")
        .unwrap();
    let mut screen = state.home_signal().subscribe();
    let looks = tokio::spawn(keep(state.clone()));
    for _ in 0..3 * TRIES {
        state.used().wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(!state.used().fails() && !screen.has_changed().unwrap());
    tokio::time::sleep(TRIES * LOOK).await;
    assert!(state.used().fails() && screen.has_changed().unwrap());
    screen.mark_unchanged();
    db.execute_batch("ALTER TABLE elsewhere RENAME TO missions")
        .unwrap();
    tokio::time::sleep(LOOK).await;
    assert!(!state.used().fails() && screen.has_changed().unwrap());
    looks.abort();
}

// [missions.fuel] A session can go on with another client before anybody looks.
#[test]
fn a_session_counts_with_every_conversation_it_had() {
    let mut bed = Bed::new();
    bed.session("w1", ProviderKind::Claude, "one", &id(1));
    bed.write(&chat("one"), &[claude("a", NOON + 60, WORK)]);
    let mut session = bed
        .db()
        .mission_sessions(&bed.mission.id)
        .unwrap()
        .remove(0);
    let next = AccountId("codex".into());
    session.provider = ProviderKind::Codex;
    session.account_id = Some(next.clone());
    note_conversation(&mut session, ProviderKind::Codex, &next, Some(&id(2)));
    bed.db().upsert_task(&session).unwrap();
    let answer = codex(&id(2), "d", NOON + 120, "gpt-6.3-astra", OTHER);
    bed.write(&rollout(2), &[codex_head(&id(2), None), answer]);
    assert_eq!(bed.fuel(), exactly(36));
    // It goes back to the first one, and nothing counts twice.
    let before = AccountId("one".into());
    session.provider = ProviderKind::Claude;
    session.account_id = Some(before.clone());
    note_conversation(&mut session, ProviderKind::Claude, &before, Some(&id(1)));
    bed.db().upsert_task(&session).unwrap();
    bed.write(&chat("one"), &[claude("b", NOON + 180, WORK)]);
    assert_eq!(bed.fuel(), exactly(56));
}

// [missions.fuel]
#[test]
fn what_has_no_price_or_no_numbers_makes_the_sum_at_least() {
    // Codex reviews with a model that has no price.
    let mut bed = Bed::whole();
    let review = codex(&id(2), "g", NOON + HOUR, "codex-auto-review", OTHER);
    bed.write(&rollout(2), &[review]);
    assert_eq!(bed.fuel(), at_least(ALL));

    // An answer that read more than the usual price covers.
    let mut bed = Bed::whole();
    let long = codex(
        &id(2),
        "g",
        NOON + HOUR,
        "gpt-6.3-astra",
        [300_000, 0, 0, 0, 0],
    );
    bed.write(&rollout(2), &[long]);
    assert_eq!(bed.fuel(), at_least(ALL + 240));

    // OpenCode writes no numbers that Vapor reads.
    let mut bed = Bed::whole();
    let mut session = bed.db().get_task("w2").unwrap().unwrap();
    session.id = "w3".into();
    session.facets.remove(NATIVE_SESSION_FACET);
    let local = json!({"family": "local"});
    session
        .facets
        .insert(vapor_proto::dispatch::Started::FACET.into(), local);
    bed.db().upsert_task(&session).unwrap();
    assert_eq!(bed.fuel(), at_least(ALL));
}

#[test]
fn calls_that_shorten_a_conversation_count_from_their_own_file() {
    let boundary = json!({
        "type": "system", "subtype": "compact_boundary", "uuid": "g", "timestamp": time(NOON + 200)
    });
    // An older Claude Code doesn't write them down.
    let mut bed = Bed::whole();
    bed.write(&chat("one"), std::slice::from_ref(&boundary));
    assert_eq!(bed.fuel(), at_least(ALL));

    let mut bed = Bed::whole();
    let row = |uuid: &str, parent: &str, attachment: Value| {
        json!({"uuid": uuid, "parentUuid": parent, "timestamp": time(NOON + 199),
            "attachment": attachment})
    };
    let usage = claude("h", NOON, WORK)["message"]["usage"].clone();
    let calls = [
        row("1", "0", json!({"sent": {"model": "claude-opus-5-6"}})),
        row(
            "2",
            "1",
            json!({"came": {"requestId": "h", "usage": usage}}),
        ),
    ];
    let record = format!(
        "one/projects/-work-app/{}/subagents/model-calls/calls.jsonl.record",
        id(1)
    );
    bed.write(&record, &calls);
    bed.write(&chat("one"), &[boundary]);
    assert_eq!(bed.fuel(), exactly(ALL + 20));
}

#[test]
fn a_file_that_was_written_anew_counts_nothing_twice() {
    let mut bed = Bed::whole();
    let path = bed.path(&chat("one"));
    // The client is still at its last line.
    let mut half = claude("f", NOON + HOUR, WORK).to_string();
    let rest = half.split_off(60);
    let mut file = std::fs::File::options().append(true).open(&path).unwrap();
    file.write_all(half.as_bytes()).unwrap();
    assert_eq!(bed.fuel(), exactly(ALL));
    writeln!(file, "{rest}").unwrap();
    assert_eq!(bed.fuel(), exactly(ALL + 20));

    // Shorter, and then with other lines before the ones that it had.
    std::fs::write(&path, "").unwrap();
    bed.write(&chat("one"), &[claude("b", NOON + 120, WORK)]);
    assert_eq!(bed.fuel(), exactly(ALL + 20));
    let rows = [
        claude("i", NOON + HOUR, HELP),
        claude("a", NOON + 60, WORK),
        claude("b", NOON + 120, WORK),
    ];
    std::fs::write(&path, "").unwrap();
    bed.write(&chat("one"), &rows);
    assert_eq!(bed.fuel(), exactly(ALL + 30));
}

#[test]
fn a_daemon_that_starts_again_goes_on_where_it_was() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    bed.books = Books::default();
    // Whoever begins at the first line again finds an answer there that wasn't in it before.
    let old = std::fs::read_to_string(bed.path(&chat("one"))).unwrap();
    let other = old.replacen("\"requestId\":\"a\"", "\"requestId\":\"z\"", 2);
    assert_ne!(old, other);
    std::fs::write(bed.path(&chat("one")), other).unwrap();
    bed.write(&chat("one"), &[claude("f", NOON + HOUR, WORK)]);
    assert_eq!(bed.fuel(), exactly(ALL + 20));

    // The daemon stops while it saves a part: at the sums, or at how far it was.
    let mut all = ALL + 20;
    for (table, request) in [("used_days", "g"), ("used_files", "h")] {
        bed.write(&chat("one"), &[claude(request, NOON + HOUR, WORK)]);
        let before = bed.db().used_files(&bed.mission.id).unwrap();
        bed.sql(&format!(
            "CREATE TRIGGER stop BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT, 'stopped'); END"
        ));
        let home = bed.dir.path().to_owned();
        let at = At {
            home: &home,
            logins: &[],
            now: bed.now,
            read_at: &|| bed.now,
            offset: &|_| 0,
        };
        let stopped =
            Books::default().look(&bed.db(), &at, &mut |probes| Ok(vec![None; probes.len()]));
        assert!(stopped.is_err());
        bed.sql("DROP TRIGGER stop");
        assert_eq!(bed.db().used_files(&bed.mission.id).unwrap(), before);
        bed.books = Books::default();
        all += 20;
        assert_eq!(bed.fuel(), exactly(all), "{table}");
    }
}

#[test]
fn a_copy_of_answers_that_nobody_remembers_counts_nothing() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    bed.now = NOON + 70 * DAY;
    let of_all = |bed: &mut Bed| (bed.fuel().week, bed.fuel().all);
    assert_eq!(of_all(&mut bed), (0, ALL));
    let old = std::fs::read(bed.path(&chat("one"))).unwrap();
    bed.write(&chat("two"), &[]);
    std::fs::write(bed.path(&chat("two")), old).unwrap();
    bed.session("chat", ProviderKind::Claude, "two", &id(1));
    assert_eq!(of_all(&mut bed), (0, ALL));
}

// [missions.fuel]
#[test]
fn a_week_is_today_and_the_six_days_before_it() {
    let mut bed = Bed::whole();
    bed.write(&chat("one"), &[claude("f", NOON + DAY, WORK)]);
    let week = |bed: &mut Bed, days: Secs| {
        bed.now = NOON + days * DAY;
        let fuel = bed.fuel();
        (fuel.week, fuel.all)
    };
    assert_eq!(week(&mut bed, 6), (ALL + 20, ALL + 20));
    assert_eq!(week(&mut bed, 7), (20, ALL + 20));
    assert_eq!(week(&mut bed, 8), (0, ALL + 20));
}

// [missions.limit]
#[test]
fn a_limit_knows_when_each_of_the_seven_days_stops_counting() {
    // It is noon on 30 October, and the clocks go back at two on 1 November.
    let hours = |at: Secs| if at < 1_793_512_800 { -4 } else { -5 };
    let offset = |at: Secs| hours(at) * 3_600;
    let at = At {
        home: Path::new("/"),
        logins: &[],
        now: 1_793_376_000,
        read_at: &|| 1_793_376_000,
        offset: &offset,
    };
    let used = |ago: i64, fuel: u64| UsedDay {
        day: day(at.now, offset(at.now)) - ago,
        client: "claude".into(),
        model: "claude-opus-5-6".into(),
        tokens: [fuel * PROBE, 0, 0, 0, 0],
        largest: 0,
        unknown: 0,
    };
    let mut price = |_: &UsedDay| Price {
        rates: [Some(1_000_000); 5],
        ..Price::default()
    };
    // The first is over. The last is tomorrow, since somebody set the clock back.
    let days = [(7, 90), (6, 4), (5, 3), (0, 2), (-1, 1)].map(|(ago, fuel)| used(ago, fuel));
    let (sum, week) = fuel(&days, &at, &mut price);
    assert_eq!(
        sum,
        Some(MissionFuel {
            all: 100,
            ..exactly(10)
        })
    );
    assert_eq!((week.fuel(), week.at_least), (10, false));
    // Their midnights are at 4:00 UTC on 31 October and 1 November, and at 5:00 on 6 November.
    assert_eq!(week.days[6], (4 * FUEL, 1_793_419_200));
    assert_eq!(week.days[5], (3 * FUEL, 1_793_505_600));
    assert_eq!(week.days[0], (3 * FUEL, 1_793_941_200));
}

#[test]
fn a_mission_from_before_the_counting_says_at_least() {
    let mut bed = Bed::whole();
    let began = NOON + HOUR;
    bed.sql(&format!(
        "UPDATE _vapor_meta SET value='{began}' WHERE key='used_since'"
    ));
    assert_eq!(bed.fuel(), at_least(ALL));
    bed.now = NOON + 7 * DAY;
    let later = MissionFuel {
        week: 0,
        all: ALL,
        gap: Some(Gap::All),
    };
    assert_eq!(bed.fuel(), later);
}

// [missions.fuel] What fails for one mission doesn't stop the others, and its number says so.
#[test]
fn a_session_that_cant_be_read_makes_the_sum_at_least() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    bed.sql("UPDATE core_tasks SET record_json='{}' WHERE id='w1'");
    assert!(bed.tries().is_err());
    assert!(bed.books.whole);
    let shown = &bed.books.shown[&bed.mission.id];
    assert_eq!(shown.fuel, Some(at_least(ALL)));
    assert!(shown.week.is_some_and(|week| week.at_least));
}

// [missions.fuel] [sessions.live] Report a bad task while continuing to
// refresh the chart for another readable session.
#[test]
fn a_broken_task_does_not_freeze_other_readers() {
    use crate::home::recent::View;
    use crate::home::sessions::tests::shown;
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let state = DaemonState::new(Default::default(), None, None);
    let db = bed.db();
    for task in db.mission_sessions(&bed.mission.id).unwrap() {
        state.hold_tasks().upsert(task);
    }
    let looks = &state.home_signal().looks;
    let _feed = looks.open(None, "test".into());
    looks.update(
        None,
        View {
            detail: true,
            tiles: vec!["chat".into()],
            ..View::default()
        },
        None,
    );
    bed.sql("UPDATE core_tasks SET record_json='{}' WHERE id='w1'");
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    assert!(
        bed.books
            .refresh(&state, &db, &at, &mut |probes| Ok(vec![None; probes.len()]))
            .is_err()
    );
    assert!(bed.books.whole);
    assert_eq!(state.used().of(&bed.mission.id).fuel, Some(at_least(ALL)));
    let charts = state.used().charts(&[], &[shown("chat")]);
    assert_eq!(charts.len(), 1);
    assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 50_000_000);
}

// [sessions.live] [missions.fuel] A warning from one mission can arrive
// on the same pass that runs out of room before another session's helper.
#[test]
fn a_mission_warning_cannot_hide_a_session_backlog() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let state = DaemonState::new(Default::default(), None, None);
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    let mut first = db
        .mission_sessions(&bed.mission.id)
        .unwrap()
        .into_iter()
        .find(|t| t.id == "chat")
        .unwrap();
    first.facets.remove(FACET);
    let mut books = Books::default();
    assert!(
        !books
            .count_sessions(&db, &at, std::slice::from_ref(&first))
            .unwrap()
    );
    state.hold_tasks().upsert(first);
    state.hold_tasks().upsert(bed.personal_codex(&db));
    let _pane = state.used().pane_reader("w1");
    bed.large_record(&chat("one"));
    bed.sql("UPDATE core_tasks SET record_json='{}' WHERE id='w2'");
    let mut price = quotes;
    assert!(books.refresh(&state, &db, &at, &mut price).is_err());
    assert!(books.whole && books.catching_up);
    let charts = state.used().charts(&[], &[shown("w1")]);
    assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 32_000_000);
    assert!(!charts[0].partial);
}

// [sessions.live] If the rate store is unavailable, the open reader
// can find the files without a persisted cursor.
#[test]
fn a_rate_store_error_cannot_hide_a_readable_session() {
    use crate::home::sessions::tests::shown;
    let bed = Bed::whole();
    let db = bed.db();
    let state = DaemonState::new(Default::default(), None, None);
    state.hold_tasks().upsert(bed.personal_codex(&db));
    let _pane = state.used().pane_reader("w1");
    let at = At {
        home: bed.dir.path(),
        logins: &bed.logins(),
        now: bed.now,
        read_at: &|| bed.now,
        offset: &|_| 0,
    };
    bed.sql("ALTER TABLE token_files RENAME TO unavailable");
    let mut books = Books::default();
    let mut price = quotes;
    assert!(!books.refresh(&state, &db, &at, &mut price).unwrap());
    assert!(state.used().rates().is_none());
    let charts = state.used().charts(&[], &[shown("w1")]);
    assert_eq!(charts.len(), 1);
    assert_eq!(charts[0].microfuel.iter().sum::<u64>(), 32_000_000);
    assert!(!charts[0].partial);
    assert_eq!(state.used().of(&bed.mission.id).fuel, Some(exactly(ALL)));
}

// [missions.fuel]
#[test]
fn a_mission_without_any_use_has_no_number() {
    let mut bed = Bed::new();
    assert!(!bed.look());
    assert_eq!(bed.books.shown[&bed.mission.id].fuel, None);
}

#[test]
fn one_price_batch_covers_shared_models_and_distinct_contexts() {
    let row = |client: &str, model: &str, largest| UsedDay {
        client: client.into(),
        model: model.into(),
        largest,
        ..UsedDay::default()
    };
    let astra = |n| row("codex", "gpt-6.3-astra", n);
    let days = [
        astra(272_001),
        astra(272_000),
        astra(272_000),
        astra(u64::MAX),
        row("antigravity", "claude-opus-5-6-medium", PROBE),
        row("claude", "claude-opus-5-6[1m]", PROBE),
        row("codex", &"x".repeat(129), PROBE),
    ];
    let mut prices = Prices::new();
    let mut available = true;
    let mut calls = 0;
    for _ in 0..2 {
        Price::load(
            &mut prices,
            None,
            days.iter(),
            NOON,
            &mut available,
            &mut |probes| {
                calls += 1;
                assert_eq!(probes.len(), 12);
                quotes(probes)
            },
        );
        let price = Price::lookup(&prices, &days[0]);
        assert_eq!(price.usual, 272_000);
        assert_eq!(price.dearer, 272_001);
        assert!(!amount(&days[1], &price).1);
        assert!(amount(&days[0], &price).1 && amount(&days[3], &price).1);
        assert!(available);
    }
    assert_eq!(calls, 1);
    assert_eq!(prices.len(), 2);
}

#[test]
fn prices_are_asked_once_a_day_and_an_answer_that_fails_is_asked_again() {
    let mut bed = Bed::whole();
    let week = |bed: &Bed| bed.books.shown[&bed.mission.id].week;
    bed.silent = true;
    assert_eq!(bed.fuel(), at_least(0));
    assert_eq!(bed.asked, 1, "Trail doesn't answer, so the rest waits");
    // Nobody knows yet whether the mission is at its limit, so what held it before still does.
    assert!(week(&bed).unwrap().unsure);
    bed.silent = false;
    assert_eq!(bed.fuel(), exactly(ALL));
    assert_eq!(bed.asked, 2, "one retry covers the mission's three models");
    assert_eq!(week(&bed).map(|week| week.fuel()), Some(ALL));
    let asked = bed.asked;
    assert_eq!(bed.fuel(), exactly(ALL));
    assert_eq!(bed.asked, asked);
    // Yesterday's prices are better than none.
    (bed.now, bed.silent) = (bed.now + DAY + 1, true);
    assert_eq!(bed.fuel(), exactly(ALL));
    assert_eq!(week(&bed).map(|week| week.fuel()), Some(ALL));
}

// [missions.fuel]
#[test]
fn a_transcript_missing_at_first_discovery_is_retried() {
    let mut bed = Bed::whole();
    let file = bed.path(&rollout(2));
    let away = bed.path("away");
    std::fs::rename(&file, &away).unwrap();
    assert_eq!(bed.fuel().gap, Some(Gap::Week));
    assert!(bed.books.shown[&bed.mission.id].week.unwrap().at_least);
    std::fs::rename(away, file).unwrap();
    bed.now += SEARCH + 1;
    assert_eq!(bed.fuel(), exactly(ALL));
}

// [missions.fuel]
#[test]
fn an_unreadable_transcript_keeps_the_count_partial_until_it_returns() {
    let mut bed = Bed::whole();
    assert_eq!(bed.fuel(), exactly(ALL));
    let file = bed.path(&chat("one"));
    let away = bed.path("away");
    std::fs::rename(&file, &away).unwrap();
    // Other files can contribute while this one is missing.
    bed.write(
        &steps(),
        &[antigravity(3, NOON + HOUR, [10_000, 0, 0, 0, 2_000])],
    );
    assert_eq!(bed.fuel(), at_least(ALL + 6));
    assert!(bed.books.shown[&bed.mission.id].week.unwrap().at_least);
    // Metadata alone cannot prove that a file is readable.
    std::fs::create_dir(&file).unwrap();
    assert_eq!(bed.fuel(), at_least(ALL + 6));
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&away, &file).unwrap();
    bed.write(&chat("one"), &[claude("f", NOON + HOUR, WORK)]);
    assert_eq!(bed.fuel(), exactly(ALL + 26));
}

// [missions.fuel]
#[test]
fn an_archived_mission_waits_for_its_last_file_and_its_sessions() {
    let mut bed = Bed::new();
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    let file = bed.path(&chat("one"));
    bed.write(&chat("one"), &[claude("a", NOON + 60, WORK)]);
    assert_eq!(bed.fuel(), exactly(20));
    bed.sql("UPDATE missions SET status='archived', busy=0, check_at=NULL, revision=revision+1");
    let settled = |bed: &Bed| bed.db().counted_missions(NOON).unwrap().0[0].settled;
    let away = bed.path("away");
    std::fs::rename(&file, &away).unwrap();
    assert_eq!(bed.fuel(), at_least(20));
    assert!(!settled(&bed));
    std::fs::rename(&away, &file).unwrap();
    bed.write(&chat("one"), &[claude("b", NOON + HOUR, WORK)]);
    let past = SystemTime::now() - Duration::from_secs(120);
    std::fs::File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .set_modified(past)
        .unwrap();
    bed.sql("UPDATE core_tasks SET record_json='{}' WHERE id='chat'");
    assert!(bed.tries().is_err());
    assert!(!settled(&bed));
    bed.session("chat", ProviderKind::Claude, "one", &id(1));
    assert_eq!(bed.fuel(), exactly(40));
    assert!(settled(&bed));
}

#[test]
fn an_archived_mission_rests_once_everything_is_read() {
    let mut bed = Bed::whole();
    bed.fuel();
    bed.sql("UPDATE missions SET status='archived', busy=0, check_at=NULL, revision=revision+1");
    let settled = |bed: &Bed| bed.db().counted_missions(NOON).unwrap().0[0].settled;
    bed.fuel();
    assert!(!settled(&bed), "a client may still write its last lines");
    let past = SystemTime::now() - Duration::from_secs(120);
    for file in [
        chat("one"),
        helper("one", "x"),
        rollout(2),
        rollout(4),
        steps(),
    ] {
        let file = std::fs::File::options()
            .append(true)
            .open(bed.path(&file))
            .unwrap();
        file.set_modified(past).unwrap();
    }
    assert_eq!(bed.fuel(), exactly(ALL));
    assert!(settled(&bed));
    // Nothing is read any more, until somebody opens it again.
    bed.write(&chat("one"), &[claude("f", NOON + HOUR, WORK)]);
    assert_eq!(bed.fuel(), exactly(ALL));
    bed.sql("UPDATE missions SET status='paused', revision=revision+1");
    assert_eq!(bed.fuel(), exactly(ALL + 20));
}

#[test]
fn a_day_begins_at_midnight_where_the_person_is() {
    // 2026-12-20 02:00 UTC is still the evening of the 19th in Halifax.
    let two = NOON - 10 * HOUR;
    assert_eq!(day(two, 0), 20_807);
    assert_eq!(day(two, -4 * 3_600), 20_806);
}

#[test]
fn a_model_goes_by_the_name_that_the_price_list_has() {
    let names = [
        (
            "claude",
            "claude-opus-5-6[1m]",
            Some(("anthropic", "claude-opus-5-6")),
        ),
        (
            "antigravity",
            "claude-opus-5-6-medium",
            Some(("anthropic", "claude-opus-5-6")),
        ),
        (
            "antigravity",
            "gemini-4-neon-xhigh",
            Some(("google", "gemini-4-neon-xhigh")),
        ),
        ("codex", "gpt-6.3-astra", Some(("openai", "gpt-6.3-astra"))),
        ("grok", "grok-5-beta", Some(("xai", "grok-5-beta"))),
        ("codex", "a model", None),
        ("vapor", "", None),
        ("xai", "grok-5-beta", None),
    ];
    for (client, model, name) in names {
        assert_eq!(listed(client, model), name, "{model}");
    }
}
