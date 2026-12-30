// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The test plays the Rex server. The `rex` program that the daemon starts prints what the test
//! writes, and the test reads the commands that the daemon sends.

use super::*;
use std::fs::OpenOptions;

/// When the Rex of the tests started, in seconds since 1970.
pub(crate) const STARTED: u64 = 1_000_000_000;

/// The commands that Rex got.
pub(crate) type Asked = Arc<Mutex<Vec<Value>>>;

/// Rex as a test plays it.
pub(crate) struct FakeRex {
    home: tempfile::TempDir,
    /// When it says that it started.
    pub(crate) started: &'static str,
}

impl Drop for FakeRex {
    fn drop(&mut self) {
        // The daemon may be waiting for Rex. Opening the pipe for a moment ends that program.
        let _ = fs::remove_file(self.home.path().join("rex"));
        let _ = OpenOptions::new().read(true).write(true).open(self.out());
    }
}

impl FakeRex {
    pub(crate) fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        // This is `STARTED`.
        let started = "2001-09-09T01:46:40Z";
        let rex = Self { home, started };
        let made = Command::new("mkfifo").arg(rex.out()).status().unwrap();
        assert!(made.success());
        // Prepare the connection and the timed wrapper check with one launch.
        // A test can replace either name without changing the other executable.
        let program = concat!(
            "#!/bin/sh\n",
            "case \"$0\" in */vapor) echo vapor ",
            env!("CARGO_PKG_VERSION"),
            "; exit 0 ;; esac\n",
            "cat > \"${0%/*}/script\"\nexec cat \"${0%/*}/out\"\n",
        );
        let path = rex.home.path().join("rex");
        vapor_test_support::write_ready_script(&path, program, 0o755);
        fs::hard_link(path, rex.home.path().join("vapor")).unwrap();
        rex
    }

    /// The Rex of the next daemon, which reads what the last one wrote down.
    pub(crate) fn after_restart(&self) -> Self {
        let later = Self::new();
        let marks = |fake: &Self| marks_file(fake.home.path());
        fs::create_dir_all(marks(&later).parent().unwrap()).unwrap();
        fs::write(marks(&later), fs::read(marks(self)).unwrap()).unwrap();
        later
    }

    fn out(&self) -> PathBuf {
        self.home.path().join("out")
    }

    /// A daemon that has this Rex.
    pub(crate) fn daemon(&self) -> DaemonState {
        self.give(DaemonState::new(Default::default(), None, None))
    }

    /// Gives this Rex to a daemon.
    pub(crate) fn give(&self, state: DaemonState) -> DaemonState {
        let program = self.home.path().join("rex");
        let client = crate::rex_client::CliRexClient::with_binary(program);
        let state = state
            .with_home_dir(self.home.path().to_owned())
            .with_rex_client(Arc::new(client));
        keep_open(&state);
        state
    }

    /// The program prints `words` and ends.
    pub(crate) fn say(&self, words: &str) {
        let mut out = OpenOptions::new().write(true).open(self.out()).unwrap();
        writeln!(out, "{words}").unwrap();
    }

    /// Plays one connection: reports `groups` and answers each command. No answer ends the
    /// connection.
    pub(crate) fn serve(
        &self,
        groups: Value,
        mut answer: impl FnMut(&Value) -> Option<Value> + Send + 'static,
    ) -> Asked {
        let (home, out) = (self.home.path().to_owned(), self.out());
        let up = json!({"up": {"started": self.started}});
        let asked = Asked::default();
        let log = Arc::clone(&asked);
        std::thread::spawn(move || {
            // This waits for the daemon to start the program.
            let mut out = OpenOptions::new().write(true).open(out).unwrap();
            let pipe = File::open(home.join(".local/state/vapor/rex.pipe")).unwrap();
            writeln!(out, "{up}").unwrap();
            writeln!(out, "{}", json!({"layout": {"groups": groups}})).unwrap();
            for line in BufReader::new(pipe).lines() {
                let ask: Value = serde_json::from_str(&line.unwrap()).unwrap();
                log.lock().unwrap().push(ask.clone());
                let Some(mut reply) = answer(&ask) else { break };
                reply["to"] = ask["id"].clone();
                writeln!(out, "{reply}").unwrap();
            }
        });
        asked
    }
}

/// Waits until the daemon sees Rex this way.
pub(crate) async fn until(state: &DaemonState, rex: Rex) {
    let mut now = state.rex_link().rex.subscribe();
    now.wait_for(|now| *now == rex).await.unwrap();
}

/// Waits for a report after which `there` is true.
pub(crate) async fn reported(state: &DaemonState, there: impl Fn() -> bool) {
    let mut now = state.rex_link().rex.subscribe();
    now.wait_for(|_| there()).await.unwrap();
}

/// A tab with one pane.
pub(crate) fn tab(id: &str, block: &str) -> Value {
    json!({"id": id, "name": "main", "panes": [
        {"block": block, "label": "shell", "layer": 1, "x": 0, "y": 0}
    ]})
}

/// Two groups that the person made.
pub(crate) fn groups() -> Value {
    json!([
        {"id": "s-1", "name": "Work", "tabs": [tab("w-1", "b-1"), tab("w-2", "b-2")]},
        {"id": "s-2", "name": "Home", "tabs": [tab("w-3", "b-3")]},
    ])
}

fn new_pane(key: &str) -> NewPane {
    NewPane {
        key: key.into(),
        group: OurGroup::Sessions,
        title: "Fix\n the \u{1b}build".into(),
        folder: "/".into(),
        command: vec!["vapor".into()],
        instead: None,
        closes: Closes::Never,
    }
}

/// A Rex that makes every group and every tab.
pub(crate) fn willing(ask: &Value) -> Option<Value> {
    Some(match ask["run"].as_str().unwrap() {
        "group" => json!({"done": {"group": format!("made-{}", ask["name"].as_str().unwrap())}}),
        "open" => json!({"done": {"group": ask["group"], "block": "b-new"}}),
        _ => json!({"done": {}}),
    })
}

pub(crate) fn notice_opening(state: &DaemonState, ask: &Value, block: &str) {
    let notice = json!({
        "session_pane": {"block": block, "group": ask["group"]},
        "opening_key": ask["key"],
    });
    heard(
        state,
        serde_json::from_value(notice).unwrap(),
        &mut Ended::default(),
    );
}

pub(crate) fn runs(asked: &[Value]) -> Vec<&str> {
    asked.iter().filter_map(|ask| ask["run"].as_str()).collect()
}

pub(crate) fn list(asked: &Asked) -> Vec<Value> {
    asked.lock().unwrap().clone()
}

#[tokio::test]
async fn a_request_says_in_words_why_rex_cant_take_it() {
    let missing = FakeRex::new();
    fs::remove_file(missing.home.path().join("rex")).unwrap();
    let state = missing.daemon();
    until(&state, Rex::NotInstalled).await;
    let no = focus(&state, "b-1", None).await.unwrap_err();
    assert!(no.1.starts_with("Rex isn't installed."), "{no:?}");

    let stopped = "Error: no Rex server is running at /fixture/s.sock, and autostart is disabled";
    for (said, rex, words) in [
        (stopped, Rex::NotRunning, "Rex isn't running."),
        ("{\"too_old\":true}", Rex::TooOld, "This Rex is too old"),
        (
            "error: unrecognized subcommand 'do'",
            Rex::TooOld,
            "This Rex is too old",
        ),
    ] {
        let fake = FakeRex::new();
        let state = fake.daemon();
        fake.say(said);
        until(&state, rex).await;
        for no in [
            focus(&state, "b-1", None).await.unwrap_err(),
            open(&state, new_pane("key")).await.unwrap_err(),
        ] {
            assert_eq!(no.0, Refusal::Rex);
            assert!(no.1.starts_with(words), "{no:?}");
        }
    }
}

#[test]
fn the_link_waits_longer_each_time_and_knows_where_rex_listens() {
    let mut pause = Pause::default();
    let stopped = || {
        Ok(Ended {
            socket: socket_in(
                "Error: no Rex server is running at /fixture/s.sock, and autostart is disabled",
            ),
            ..Ended::default()
        })
    };
    let waits: Vec<_> = (0..9)
        .map(|_| {
            assert_eq!(pause.after(stopped()), Rex::NotRunning);
            pause.next.as_millis()
        })
        .collect();
    let expected = [250, 500, 1000, 2000, 4000, 8000, 16000, 30000, 30000];
    assert_eq!(waits, expected);
    assert_eq!(pause.socket.as_deref(), Some(Path::new("/fixture/s.sock")));
    // It tries at once after a connection that worked.
    let was_up = Ended {
        was_up: true,
        ..Ended::default()
    };
    assert_eq!(pause.after(Ok(was_up)), Rex::Connecting);
    assert_eq!(pause.next, Duration::ZERO);
    assert_eq!(pause.socket.as_deref(), Some(Path::new("/fixture/s.sock")));
}

#[tokio::test]
async fn the_layout_is_in_memory_in_the_order_that_the_person_sees() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    assert_eq!(layout(&state), None);
    let pane = |block: &str, layer: u32, x: f64, y: f64| json!({"block": block, "label": "shell", "layer": layer, "x": x, "y": y});
    let _rex = fake.serve(
        json!([
            {"id": "s-1", "name": "Work", "tabs": [
                {"id": "w-1", "name": "main", "panes": [
                    pane("above", 2, 0.0, 0.0), pane("low", 1, 0.0, 0.5),
                    pane("right", 1, 0.5, 0.0), pane("left", 1, 0.0, 0.0),
                ]},
                {"id": "w-2", "name": "main"},
                tab("w-3", "last"),
            ]},
            {"id": "s-2", "name": "Empty"},
        ]),
        willing,
    );
    until(&state, Rex::Connected).await;
    let script = fs::read_to_string(fake.home.path().join("script"));
    assert_eq!(script.unwrap(), include_str!("rex_link.lua"));
    let layout = layout(&state).unwrap();
    let names: Vec<_> = layout.groups.iter().map(|g| (&*g.name, g.ours)).collect();
    assert_eq!(names, [("Work", false), ("Empty", false)]);
    let panes: Vec<_> = layout.panes.iter().map(|p| (&*p.block, p.order)).collect();
    let expected = [
        ("left", 0),
        ("right", 1),
        ("low", 2),
        ("above", 3),
        ("last", 4),
    ];
    assert_eq!(panes, expected);
    assert_eq!(layout.pane("last").unwrap().tab, "w-3");
}

#[tokio::test]
async fn a_jump_asks_the_app_only_when_the_group_changes() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), |ask| {
        let shown = if ask["show"] == true {
            json!({"shown": true})
        } else {
            json!({})
        };
        Some(json!({"done": shown}))
    });
    until(&state, Rex::Connected).await;
    focus(&state, "b-2", Some("b-1")).await.unwrap();
    focus(&state, "b-3", Some("b-1")).await.unwrap();
    focus(&state, "b-2", None).await.unwrap();
    let asked: Vec<_> = list(&rex)
        .iter()
        .map(|ask| ["group", "block", "show", "from"].map(|key| ask[key].clone()))
        .collect();
    let expected = json!([
        ["s-1", "b-2", false, "b-1"],
        ["s-2", "b-3", true, "b-1"],
        ["s-1", "b-2", true, null],
    ]);
    assert_eq!(json!(asked), expected);
}

#[tokio::test]
async fn a_jump_that_fails_says_what_to_do() {
    let refused =
        "client declined. (superlogical.rex) method=client.perform code=refused status=409";
    let gone =
        "no such block (superlogical.rex) method=session.focus_block code=not_found status=404";
    for (reply, why, words) in [
        (
            json!({"done": {"shown": false, "why": refused}}),
            Refusal::RemoteControl,
            "The session is in the group \"Home\". To let Vapor switch groups, turn on Remote \
             Control in Rex under Settings > General.",
        ),
        (
            json!({"done": {"shown": false}}),
            Refusal::Rex,
            "Rex didn't switch groups. The session is in the group \"Home\".",
        ),
        (
            json!({"no": gone}),
            Refusal::Gone,
            "The session's pane is closed.",
        ),
        (
            json!({"no": "code=timeout"}),
            Refusal::Rex,
            "Rex couldn't bring that pane forward.",
        ),
    ] {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let _rex = fake.serve(groups(), move |_| Some(reply.clone()));
        until(&state, Rex::Connected).await;
        let jump = async || focus(&state, "b-3", Some("b-1")).await.unwrap_err();
        assert_eq!(jump().await, No::new(why, words));
        if why == Refusal::RemoteControl {
            // Every refused open still explains how to turn on Remote Control.
            assert_eq!(jump().await, No::new(why, words));
        }
        // Rex needn't be asked about a pane that it no longer lists.
        let no = focus(&state, "b-9", Some("b-1")).await.unwrap_err();
        assert_eq!(no.0, Refusal::Gone);
    }
}

#[tokio::test]
async fn the_link_comes_back_after_rex_restarts_in_the_middle_of_a_jump() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let _first = fake.serve(groups(), |_| None);
    until(&state, Rex::Connected).await;
    let no = focus(&state, "b-2", Some("b-1")).await.unwrap_err();
    assert_eq!(no, silent());
    until(&state, Rex::Connecting).await;
    // The screen keeps its list meanwhile.
    assert_eq!(layout(&state).unwrap().panes.len(), 3);
    let _second = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    focus(&state, "b-2", Some("b-1")).await.unwrap();
}

#[tokio::test]
async fn a_rex_that_stops_answering_makes_way_for_a_new_connection() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let (hold, held) = std::sync::mpsc::channel::<()>();
    // It gets one command, and stays silent and alive.
    let _stuck = fake.serve(groups(), move |_| held.recv().ok().and(None));
    until(&state, Rex::Connected).await;
    // From here on, only the limits end the waiting.
    time::pause();
    // More than a pipe holds. Nobody may wait for room in it.
    let jumps = (0..2_000).map(|_| focus(&state, "b-2", Some("b-1")));
    for jump in futures_util::future::join_all(jumps).await {
        assert_eq!(jump, Err(silent()));
    }
    time::resume();
    until(&state, Rex::Connecting).await;
    let _next = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    focus(&state, "b-2", Some("b-1")).await.unwrap();
    drop(hold);
}

// The first report is due OPEN after spawn, before Rex opens the pipe.
// Start the clock paused so a slow pipe handshake spends none of that time.
#[tokio::test(start_paused = true)]
async fn a_rex_that_stays_silent_from_the_start_is_started_again() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let out = fake.out();
    let starts = move || OpenOptions::new().write(true).open(out).unwrap();
    let _silent = crate::blocking::run(starts).await.unwrap();
    for _ in 0..=OPEN.as_secs() / SOON.as_secs() {
        assert!(state.rex_link().now().commands.is_some());
        assert_eq!(ready(&state).await, Err(silent()));
    }
    until(&state, Rex::NotRunning).await;
}

#[tokio::test]
async fn an_opening_that_nobody_wants_any_more_is_never_sent() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let opened = open_if(&state, new_pane("one"), None, |_| {})
        .await
        .unwrap();
    assert_eq!(opened, Opened::Unsure);
    assert_eq!(runs(&list(&rex)), ["group"]);
    // Once it went out, its answer names the pane, whatever happens in the meantime.
    let opened = open_if(&state, new_pane("one"), None, |send| send()).await;
    let (group, block) = ("made-Sessions".into(), "b-new".into());
    assert_eq!(opened.unwrap(), Opened::Pane { group, block });
}

#[tokio::test]
async fn worker_timing_keeps_the_pane_notice_when_the_reply_is_lost() {
    vapor_providers::mission_receipts::timing::start();
    let fake = FakeRex::new();
    let state = fake.daemon();
    let home = state.effective_home_dir();
    let observer = state.clone();
    let _rex = fake.serve(groups(), move |ask| {
        if ask["run"] != "open" {
            return willing(ask);
        }
        notice_opening(&observer, ask, "late-pane");
        None
    });
    until(&state, Rex::Connected).await;
    let mut requested = new_pane("worker/first");
    requested.group = OurGroup::Missions;
    let opening = crate::home::actions::session_id(&requested.key);
    let trace = LaunchTrace::for_opening(&home, &opening);
    trace.prepare();
    let observed = open_if(&state, requested, Some(&trace), |send| send()).await;
    assert_eq!(observed.unwrap(), Opened::Unsure);
    vapor_providers::mission_receipts::timing::test_support::drain();

    let digest = format!("{:x}", Sha256::digest(opening));
    let timing_dir = home.join(".local/state/vapor/starts/.timing");
    let exists = |stage| timing_dir.join(format!("{digest}.{stage}")).is_file();
    assert!(exists("rex-dispatched"));
    assert!(exists("rex-pane"));
    assert!(exists("rex-no-reply"));
    assert!(!exists("rex-reply"));
    assert!(!exists("wrapper-entered"));
}

// [sessions.by-hand] [missions.start-once] A typed command may leave no
// task at all. A worker can get a new pane before the old one closes.
#[tokio::test]
async fn sweep_panes_remembers_an_unanswered_open_and_forgets_absent_blocks() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    // The script reports creation before the reply. Interrupt that sequence
    // and give a new daemon only what reached disk.
    for (block, group) in [("b-1", "s-1"), ("b-2", "s-2"), ("gone", "s-1")] {
        let msg = json!({"session_pane":{"block":block,"group":group}});
        heard(
            &state,
            serde_json::from_value(msg).unwrap(),
            &mut Ended::default(),
        );
    }
    let later = fake.after_restart();
    let state = later.daemon();
    let rex = later.serve(groups(), |ask| {
        let mut reply = willing(ask)?;
        // The next layout confirms closure.
        reply["layout"] = json!({"groups":[{"id":"s-1","tabs":[tab("w-2","b-2")]}]});
        Some(reply)
    });
    until(&state, Rex::Connected).await;
    state.sweep_panes(0).await;
    assert!(list(&rex).is_empty());
    let at = DaemonState::now_secs() + KEEP_ERROR_SECS;
    state.sweep_panes(at).await;
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["close"]);
    assert_eq!(
        asked[0]["block"], "b-1",
        "the moved and unrelated panes stay"
    );
    assert_eq!(asked[0]["ended_only"], true);
    reported(&state, || layout(&state).unwrap().pane("b-1").is_none()).await;
    state.sweep_panes(at).await;
    assert_eq!(list(&rex).len(), 1);
    let marks = Marks::read(&marks_file(&state.effective_home_dir()));
    assert_eq!(marks.session_panes.len(), 1);
    assert!(marks.session_panes.contains_key("b-2"));
}

// [sessions.rex-untouched]
#[tokio::test]
async fn vapor_makes_one_group_and_finds_it_again_by_its_id() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let opened = Opened::Pane {
        group: "made-Sessions".into(),
        block: "b-new".into(),
    };
    assert_eq!(open(&state, new_pane("one")).await.unwrap(), opened);
    assert_eq!(open(&state, new_pane("two")).await.unwrap(), opened);
    let mission = NewPane {
        group: OurGroup::Missions,
        ..new_pane("three")
    };
    open(&state, mission).await.unwrap();
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["group", "open", "open", "group", "open"]);
    assert_eq!(asked[0]["name"], "Sessions");
    assert_eq!(asked[0]["label"], "◎ Sessions");
    assert_eq!(asked[3]["name"], "Missions");
    assert_eq!(asked[3]["label"], "❖ Missions");
    assert_eq!(asked[1]["key"], "one");
    assert_eq!(asked[1]["title"], "Fix the build");

    // The person renamed it, and made a group of their own with the old name.
    let later = fake.after_restart();
    let state = later.daemon();
    let rex = later.serve(
        json!([{"id": "s-9", "name": "Sessions"}, {"id": "made-Sessions", "name": "Agents"}]),
        willing,
    );
    until(&state, Rex::Connected).await;
    let ours: Vec<_> = layout(&state)
        .unwrap()
        .groups
        .iter()
        .map(|g| g.ours)
        .collect();
    assert_eq!(ours, [false, true]);
    open(&state, new_pane("four")).await.unwrap();
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["open"]);
    assert_eq!(asked[0]["group"], "made-Sessions");
}

#[tokio::test]
async fn a_group_whose_answer_was_lost_is_found_and_not_made_again() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let mine = json!({"id": "s-9", "name": "◎ Sessions"});
    let first = fake.serve(json!([mine]), |_| None);
    until(&state, Rex::Connected).await;
    let no = open(&state, new_pane("one")).await.unwrap_err();
    assert_eq!(no, silent());
    assert_eq!(runs(&list(&first)), ["group"]);
    until(&state, Rex::Connecting).await;
    // Rex did make it. The person's own group of that name was there before.
    let rex = fake.serve(
        json!([
            mine, {"id": "s-11", "name": "Sessions"}, {"id": "s-10", "name": "◎ Sessions"}
        ]),
        willing,
    );
    until(&state, Rex::Connected).await;
    open(&state, new_pane("one")).await.unwrap();
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["open"]);
    assert_eq!(asked[0]["group"], "s-10");
}

// [sessions.rex-untouched]
#[tokio::test]
async fn an_unsent_request_cannot_claim_a_persons_group_on_retry() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("groups.json");
    let link = Link::default();
    let ask = || link.our_group(&file, OurGroup::Sessions);
    assert_eq!(ask().await, Err(Miss::Unsent));
    assert!(Marks::read(&file).sessions.asked.is_none());

    // Rex missed the retry of a request from before icons. The person made a
    // group with the new label in between. Neither attempt could have made it.
    let old = r#"{"sessions":{"asked":{"key":"old","before":[]}}}"#;
    link.now().marks = serde_json::from_str(old).unwrap();
    let seen =
        serde_json::from_value(json!({"groups":[{"id":"mine","name":"◎ Sessions"}]})).unwrap();
    link.now().layout = Some(Arc::new(arrange(&seen, |_| false, |_| None)));
    assert_eq!(ask().await, Err(Miss::Unsent));
    assert_eq!(ask().await, Err(Miss::Unsent));
    assert_eq!(link.now().marks.sessions.asked.as_ref().unwrap().key, "old");
}

// [sessions.rex-untouched]
#[tokio::test]
async fn a_restart_recovers_a_pending_group_from_before_icons_and_tidies_only_its_own() {
    let fake = FakeRex::new();
    let file = marks_file(fake.home.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        r#"{"sessions":{"asked":{"key":"old","before":["mine"]}}}"#,
    )
    .unwrap();
    let state = fake.daemon();
    let rex = fake.serve(
        json!([
            {"id": "mine", "name": "◎ Sessions", "tabs": [tab("w-1", "b-1")]},
            {"id": "ours", "name": "Sessions"}
        ]),
        |ask| {
            let mut reply = willing(ask)?;
            if ask["run"] == "open" {
                reply["labeled"] = json!("ours");
                reply["layout"] = json!({"groups": [
                    {"id":"ours", "name":"◎ Sessions", "tabs":[tab("w-2", "b-2")]},
                    {"id":"mine", "name":"◎ Sessions", "tabs":[tab("w-1", "b-1")]}
                ]});
            }
            Some(reply)
        },
    );
    until(&state, Rex::Connected).await;
    open(&state, new_pane("one")).await.unwrap();
    reported(&state, || layout(&state).unwrap().pane("b-2").is_some()).await;
    close(&state, "b-1").await.unwrap();
    close(&state, "b-2").await.unwrap();
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["open", "close", "close"]);
    assert_eq!(asked[0]["group"], "ours");
    assert_eq!(asked[1]["tidy"], false);
    assert_eq!(asked[2]["tidy"], true);

    // After the upgrade a person can remove the icon, even while Vapor is away.
    assert_eq!(
        Marks::read(&file).sessions.label.as_deref(),
        Some("◎ Sessions")
    );
    let later = fake.after_restart();
    let state = later.daemon();
    let rex = later.serve(
        json!([{"id":"ours", "name":"Sessions", "tabs":[tab("w-3", "b-3")]}]),
        willing,
    );
    until(&state, Rex::Connected).await;
    close(&state, "b-3").await.unwrap();
    assert_eq!(list(&rex)[0]["tidy"], false);
}

#[tokio::test]
async fn a_group_that_the_person_closed_is_made_again() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let mut tries = 0;
    let rex = fake.serve(groups(), move |ask| match ask["run"].as_str() {
        Some("group") => {
            tries += 1;
            Some(json!({"done": {"group": format!("made-{tries}")}}))
        }
        _ if ask["group"] == "made-1" => Some(json!({"no": "code=session_not_found status=404"})),
        _ => willing(ask),
    });
    until(&state, Rex::Connected).await;
    let opened = open(&state, new_pane("one")).await.unwrap();
    assert!(matches!(opened, Opened::Pane { group, .. } if group == "made-2"));
    let asked = list(&rex);
    assert_eq!(runs(&asked), ["group", "open", "group", "open"]);
    assert_ne!(asked[0]["key"], asked[2]["key"]);
}

#[tokio::test]
async fn a_pane_whose_answer_was_lost_may_still_appear() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let _rex = fake.serve(groups(), |ask| {
        (ask["run"] == "group").then(|| willing(ask).unwrap())
    });
    until(&state, Rex::Connected).await;
    let opened = open(&state, new_pane("one")).await.unwrap();
    assert_eq!(opened, Opened::Unsure);
}

/// The sessions `one` in the pane `b-1`, `two` in `b-2`, and `three` in `b-3`.
fn sessions(state: &DaemonState) {
    for (id, block) in [("one", "b-1"), ("two", "b-2"), ("three", "b-3")] {
        let task = serde_json::from_value(json!({
            "id": id, "prompt": "", "title": "Fix the build", "provider": "claude", "cwd": "/",
            "project": "/", "rex_session": "", "rex_block": block, "state": "working",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
            "host_id": state.host_id(), "facets": {"vapor.label": ["Older title"]},
        }));
        state.hold_tasks().upsert(task.unwrap());
    }
}

fn seen(groups: Value) -> Seen {
    serde_json::from_value(json!({ "groups": groups })).unwrap()
}

// [shepherd.disk]
#[test]
fn shepherd_ignores_the_cached_layout_when_rex_disconnects() {
    use vapor_proto::shepherd_sweep::SweepRexStatus;
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), None, None).with_home_dir(home.path().into());
    sessions(&state);
    let link = state.rex_link();
    link.now().layout = Some(Arc::new(Layout::default()));
    link.rex.send_replace(Rex::NotRunning);
    let sweep = || crate::shepherd_sweep::collect_and_evaluate(&state, &Default::default());
    let offline = sweep();
    assert_eq!(offline.rex_status, SweepRexStatus::Disconnected);
    assert!(offline.unknowns.iter().any(|u| u.scope == "rex"));
    assert!(
        offline
            .findings
            .iter()
            .all(|f| f.kind != vapor_proto::shepherd_sweep::SweepKind::OrphanedRexPane)
    );
    link.rex.send_replace(Rex::Connected);
    assert_eq!(sweep().rex_status, SweepRexStatus::Connected { panes: 0 });
}

#[tokio::test]
async fn a_closed_pane_ends_its_session_at_once_and_an_undo_brings_it_back() {
    use crate::home::actions::{Ended as Why, ended};
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), None, None).with_home_dir(home.path().into());
    sessions(&state);
    let mut link = Ended::default();
    let mut hear = |groups: Value| {
        let said = Said {
            layout: Some(seen(groups)),
            ..Said::default()
        };
        heard(&state, said, &mut link);
        ["one", "two", "three"].map(|id| ended(&state.get_task(id).unwrap()))
    };
    // Rex restarted while Vapor wasn't looking. That closes nothing.
    assert_eq!(hear(json!([groups()[0]])), [None, None, None]);
    assert_eq!(hear(groups()), [None, None, None]);
    let work = json!([{"id": "s-1", "name": "Work", "tabs": [tab("w-1", "b-1")]}]);
    // The pane was the only one in `Home`.
    let closed = Some(Why::Closed);
    assert_eq!(hear(work), [None, closed, closed]);
    assert_eq!(hear(groups()), [None, None, None]);
    let whole = Some(Why::GroupClosed);
    assert_eq!(hear(json!([groups()[1]])), [whole, whole, None]);
}

#[test]
fn a_name_from_a_person_stands_out_from_vapors_own() {
    let state = DaemonState::new(Default::default(), None, None);
    sessions(&state);
    let row = |label: &str, tab: &str| {
        let pane = json!({"block": "b-1", "label": label, "layer": 1, "x": 0, "y": 0});
        let seen = seen(json!([{"id": "s", "name": "", "tabs": [
            {"id": "w", "name": tab, "panes": [pane]},
        ]}]));
        let shown = labels(&seen);
        let given = state.pane_labels(&shown);
        shown["b-1"].named(&given["b-1"]).cloned()
    };
    for (pane, tab, named) in [
        ("shell", "Window 01a2b3c4", None),
        ("Fix the build", "Fix the build", None),
        ("Older title", "main", None),
        ("Block 01a2b3c4", "Recovered · Fix the build", None),
        ("My pane", "Fix the build", Some("My pane")),
        ("Older title", "My tab", Some("My tab")),
        ("shell", "Window 1", Some("Window 1")),
    ] {
        assert_eq!(row(pane, tab).as_deref(), named, "{pane}, {tab}");
    }
}

/// Ends the Rex server that a test started.
struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// [sessions.open]
/// How long a person waits for a jump inside a group. It starts a Rex server of its own, so
/// that it never touches the person's:
/// `VAPOR_TEST_REX=/path/to/rex cargo test --release -p vapord --lib two_hundred_jumps -- --ignored --nocapture`
#[tokio::test]
#[ignore = "needs a Rex install; set VAPOR_TEST_REX"]
async fn two_hundred_jumps_on_a_rex_server() {
    let rex = std::env::var("VAPOR_TEST_REX").expect("VAPOR_TEST_REX is the path of rex");
    // The path of a socket has to be short.
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    let home = folder.path().display();
    let program = folder.path().join("rex");
    let private = format!(
        "#!/bin/sh\nexec env -i PATH=/usr/bin:/bin SHELL=/bin/sh HOME='{home}' \
         REX_RUNTIME_DIR='{home}' REX_SERVER='unix://{home}/s.sock' '{rex}' \"$@\"\n"
    );
    vapor_test_support::write_executable(&program, private, 0o755);
    let server = ["server", "run", "--restore=false", "--listen"];
    let server = Command::new(&program)
        .args(server)
        .arg(format!("unix://{home}/s.sock"))
        .args(["--state-dir", &format!("{home}/state")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let _server = Server(server.unwrap());
    let state = DaemonState::new(Default::default(), None, None)
        .with_home_dir(folder.path().to_owned())
        .with_rex_client(Arc::new(crate::rex_client::CliRexClient::with_binary(
            program,
        )));
    keep_open(&state);
    until(&state, Rex::Connected).await;
    let mut blocks = Vec::new();
    for key in ["one", "two"] {
        let pane = NewPane {
            command: vec!["/bin/sleep".into(), "600".into()],
            ..new_pane(key)
        };
        match open(&state, pane).await.unwrap() {
            Opened::Pane { block, .. } => blocks.push(block),
            Opened::Unsure => panic!("Rex didn't say whether it opened a pane"),
        }
    }
    let listed = || layout(&state).is_some_and(|now| blocks.iter().all(|b| now.pane(b).is_some()));
    reported(&state, listed).await;
    let mut took = Vec::new();
    for turn in 0..200 {
        let (from, to) = (&blocks[(turn + 1) % 2], &blocks[turn % 2]);
        let began = Instant::now();
        focus(&state, to, Some(from)).await.unwrap();
        took.push(began.elapsed());
    }
    took.sort();
    let [median, most, slowest] = [100, 189, 199].map(|n| took[n]);
    println!("200 jumps: median {median:?}, 95% within {most:?}, slowest {slowest:?}");
    assert!(median < Duration::from_millis(20));
}

// [queue.first] Optional switches never queue behind a command or make
// the shared connection restart. A normal command keeps its watchdog.
#[test]
fn a_late_or_busy_review_leaves_the_rex_connection_alone() {
    let link = Link::default();
    link.now().commands = Some(tempfile::tempfile().unwrap());
    let late = link.send(Duration::ZERO, "review", json!({})).unwrap();
    link.now().check();
    assert!(link.now().commands.is_some());
    assert!(link.now().waiting.is_empty());
    drop(late);
    let other = link.send(JUMP, "focus", json!({})).unwrap();
    assert!(matches!(
        link.send(JUMP, "review", json!({})),
        Err(Miss::Unsent)
    ));
    assert!(matches!(
        link.send(JUMP, "finish", json!({"clock": true})),
        Err(Miss::Unsent)
    ));
    assert!(matches!(
        link.send(JUMP, "close", json!({"ended_only": true})),
        Err(Miss::Unsent)
    ));
    assert_eq!(link.now().waiting.len(), 1);
    drop(other);
    let _late = link.send(Duration::ZERO, "focus", json!({})).unwrap();
    link.now().check();
    assert!(link.now().commands.is_none());
}

// [sessions.open] Neither a stale receipt nor a stale connection permits
// the second request. A missing or uncertain answer never means closed.
#[tokio::test(start_paused = true)]
async fn finish_needs_the_same_connection_pane_and_explicit_confirmation() {
    let state = DaemonState::new(Default::default(), None, None);
    let link = state.rex_link();
    let seen = serde_json::from_value(json!({"groups": groups()})).unwrap();
    let snapshot = || Arc::new(arrange(&seen, |_| false, |_| None));
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut sent = BufReader::new(file.reopen().unwrap())
        .lines()
        .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap());
    link.now().layout = Some(snapshot());
    link.now().commands = Some(file.reopen().unwrap());
    let receipt = |group: &str| {
        link.now()
            .marks
            .session_panes
            .insert("b-1".into(), (group.into(), 0));
    };
    link.rex.send_replace(Rex::Connected);
    assert!(!finish(&state, "b-1", 5, || true).await);
    receipt("s-2");
    assert!(!finish(&state, "b-1", 5, || true).await);
    receipt("s-1");
    assert!(!finish(&state, "b-1", 0, || true).await);
    link.rex.send_replace(Rex::Connecting);
    assert!(!finish(&state, "b-1", 5, || true).await);
    link.rex.send_replace(Rex::Connected);
    assert!(sent.next().is_none());

    let reply = |ask: &Value, done: Value| {
        let id = ask["id"].as_u64().unwrap();
        let waiting = link.now().waiting.remove(&id).unwrap();
        assert!(waiting.optional);
        waiting.tell.send(Ok(done)).unwrap();
    };
    for scenario in [
        "reconnect",
        "moved",
        "disconnected",
        "slow",
        "lost",
        "unknown",
        "closed",
    ] {
        let connected = std::cell::Cell::new(true);
        let mut pending = std::pin::pin!(finish(&state, "b-1", 5, || connected.get()));
        assert!(futures_util::poll!(&mut pending).is_pending());
        let clock = sent.next().unwrap();
        assert_eq!(clock["run"], "finish");
        assert_eq!(clock["clock"], true);
        reply(&clock, json!({"at": 4.5}));
        match scenario {
            "reconnect" => link.now().layout = Some(snapshot()),
            "moved" => receipt("s-2"),
            "disconnected" => connected.set(false),
            "slow" => time::advance(Duration::from_millis(251)).await,
            _ => {
                assert!(futures_util::poll!(&mut pending).is_pending());
                let ask = sent.next().unwrap();
                assert_eq!(
                    ask,
                    json!({
                        "id": ask["id"], "run": "finish", "group": "s-1", "tab": "w-1",
                        "block": "b-1", "pid": 5, "at": 4.5,
                    })
                );
                match scenario {
                    "lost" => link.now().waiting.clear(),
                    "unknown" => reply(&ask, json!({})),
                    _ => reply(&ask, json!({"closed": true})),
                }
            }
        }
        assert_eq!(pending.await, scenario == "closed", "{scenario}");
        assert!(sent.next().is_none());
        receipt("s-1");
    }
}
