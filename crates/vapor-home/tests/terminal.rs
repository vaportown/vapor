// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The whole screen, in a real terminal and in a program of its own. A stand-in takes the
//! daemon's place. Nothing here sleeps: each test waits for output, and a limit ends the wait
//! only when something is broken.

#![cfg(unix)]

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, SlavePty, native_pty_system};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};
use vapor_home::link::{FromDaemon, Link};
use vapor_home::run::{Options, run};
use vapor_home::sample;
use vapor_proto::home::{Home, HomeEvent, HomeRequest, SessionState};
use vapor_vt::VtScreen;

/// Says what the stand-in for the daemon does. Only the program in the terminal has it.
const ROLE: &str = "VAPOR_HOME_TEST_ROLE";
const SAVED: &str = "VAPOR_HOME_TEST_SAVED";
/// What the session said that asks first. The saved screen has no such words.
const SAID: &str = "The script writes the new public key";
/// The request in the queue, also left out of the saved screen.
const COMMAND: &str = "Run ./scripts/rotate-keys.sh";
/// Ends each frame, and nothing else.
const FRAME: &str = "\x1b[?2026l";
/// Reads a line the way a shell does, and saves other words.
const EDITOR: &str = r#"sh -c '
    trap "" INT QUIT
    printf "The editor is open."
    IFS= read -r line
    printf "%s, saved" "$line" > "$1"
' editor"#;

/// The other tests start this one again, inside a terminal.
#[test]
fn the_program_in_the_terminal() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let options = Options {
        saved: std::env::var_os(SAVED).map(PathBuf::from),
        terminal: "test".into(),
        // Each step of a sign is a frame, and most tests count those that a key makes.
        motion: role.starts_with("works"),
        ..Options::default()
    };
    let link = StandIn {
        role,
        feeds: Mutex::default(),
    };
    let ended = run(Box::new(link), options);
    println!("The screen ended: {ended:?}");
}

struct StandIn {
    role: String,
    /// The feeds stay open, as the daemon's do.
    feeds: Mutex<Vec<Sender<FromDaemon>>>,
}

impl Link for StandIn {
    fn listen(&self, into: Sender<FromDaemon>) {
        match self.role.as_str() {
            "crash" => panic!("The stand-in broke."),
            "restart" => into.send(FromDaemon::Restart).unwrap(),
            "silent" => {}
            role => {
                let home = match role.split_once(' ') {
                    #[cfg(feature = "desktop")]
                    _ if role == "history" => {
                        // [missions.list] The scan finished answering issues.
                        // The repairs still need an owner.
                        let mut home = sample::busy();
                        home.missions[2]
                            .findings
                            .push(vapor_proto::home::FindingLine {
                                text: "Current findings · 4 unassigned · 4 P1 pending".into(),
                                mission: None,
                                repair_status: Some("4 P1 unassigned".into()),
                            });
                        home
                    }
                    #[cfg(feature = "desktop")]
                    _ if role == "refresh" => {
                        let mut home = sample::busy();
                        home.usage.logins.truncate(1);
                        let login = &mut home.usage.logins[0];
                        login.id = "only-recipient".into();
                        login.name = "Synthetic reading".into();
                        login.state = vapor_proto::home::LoginState::Unknown;
                        login.antigravity = None;
                        home
                    }
                    #[cfg(feature = "desktop")]
                    _ if matches!(role, "setting" | "defaults") => {
                        use vapor_proto::settings::{Row, Setting};
                        let mut home = sample::busy();
                        home.settings.confirmed = role == "setting";
                        if role == "defaults" {
                            home.settings.quality = None;
                            home.needs.clear();
                        }
                        home.settings.rows = vec![
                            Row {
                                setting: Setting::ContinueTurns,
                                on: true,
                                note: None,
                                fixed: None,
                            },
                            Row {
                                setting: Setting::ApprovePermissions,
                                on: false,
                                note: None,
                                fixed: Some("Managed".into()),
                            },
                        ];
                        home
                    }
                    #[cfg(feature = "desktop")]
                    _ if matches!(role, "reply" | "queue" | "steer") => {
                        let mut home = sample::busy();
                        home.needs.clear();
                        let idle = role == "reply";
                        let session = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
                        session.client = vapor_proto::home::Client::Codex;
                        session.state = if idle {
                            SessionState::Done
                        } else {
                            SessionState::Working
                        };
                        session.archive_revision = idle.then_some(7);
                        home
                    }
                    #[cfg(feature = "desktop")]
                    _ if role == "permission" => {
                        let mut home = sample::busy();
                        let mut need = home.needs.remove(0);
                        need.care = true;
                        need.unchecked = true;
                        need.held = None;
                        need.text = "make **check**\nverify 'café'".into();
                        home.needs = vec![need];
                        home
                    }
                    #[cfg(feature = "desktop")]
                    _ if matches!(role, "review" | "writing" | "several" | "other") => {
                        use vapor_proto::home::{Cost, Reply};
                        let mut home = sample::busy();
                        for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
                            model.cost = Some(Cost::for_family(model.family));
                        }
                        let mut need = home.needs.remove(1);
                        let Reply::One { answers } = &mut need.reply else {
                            unreachable!()
                        };
                        match role {
                            "writing" => need.reply = Reply::Text,
                            "several" | "other" => {
                                need.text = "Which stores should we compare?".into();
                                need.reply = Reply::Several {
                                    answers: std::mem::take(answers),
                                };
                            }
                            _ => answers.truncate(2),
                        }
                        home.needs = vec![need];
                        home
                    }
                    _ if role == "many" => sample::many(40),
                    _ if role == "markdown" => sample::markdown(),
                    #[cfg(feature = "desktop")]
                    _ if role == "article" => {
                        let mut home = sample::markdown();
                        home.sessions[0].state = SessionState::Working;
                        home.recent[0].moments = serde_json::from_value(serde_json::json!([
                            {"at":sample::NOW-1,"kind":"said","text":"[See the plan](https://example.invalid/review?tab=1#approval)."},
                            {"at":sample::NOW,"kind":"said","text":"🍇 café\n# Release plan\n\nTry **local mode** with `vapor home`.\n\n## Checks\n\n```sh\nvapor --version\n```\n\nVerify the preview before sending."},
                            {"at":sample::NOW,"kind":"edited","text":"plan.md","lines":[
                                {"kind":"removed","text":"DRAFT"},{"kind":"added","text":"REVIEW"}
                            ]},
                            {"at":sample::NOW,"kind":"ran","text":"# just a command","lines":[
                                {"kind":"failed","text":"No preview found"}
                            ]}
                        ])).unwrap();
                        home
                    }
                    _ if role == "long-request" => {
                        let mut home = sample::busy();
                        let request = &mut home.needs[0];
                        request.text = "Read this line.\n".repeat(100);
                        request.held = None;
                        request.care = false;
                        home
                    }
                    Some((_, count)) => all_at_work(count.parse().unwrap()),
                    None => sample::busy(),
                };
                let all = HomeEvent::All(Box::new(home));
                into.send(FromDaemon::Event(all)).unwrap();
            }
        }
        self.feeds.lock().unwrap().push(into);
    }

    fn ask(&self, _number: u64, _request: HomeRequest, _into: Sender<FromDaemon>) {
        // [sessions.search] The native search field waits for history to finish ranking.
        // Leave the timing fixture alone. It counts terminal frames for each key.
        #[cfg(feature = "desktop")]
        if matches!(self.role.as_str(), "history" | "reopen")
            && matches!(_request, HomeRequest::FindClosed { .. })
        {
            let mut sessions = Vec::new();
            if self.role == "reopen" {
                let mut old = sample::busy().sessions.remove(0);
                old.title = "Caraway notes".into();
                old.summary.clear();
                old.id = "closed-caraway".into();
                old.state = SessionState::Closed;
                old.place = vapor_proto::home::Place::Nowhere;
                old.mission = None;
                old.cut_off = false;
                old.uses_current_settings = true;
                sessions.push(old);
            }
            _into
                .send(FromDaemon::Reply(
                    _number,
                    vapor_proto::home::HomeReply::Found {
                        sessions,
                        chapters: Vec::new(),
                    },
                ))
                .unwrap();
            return;
        }
        #[cfg(feature = "desktop")]
        if matches!(
            self.role.as_str(),
            "review"
                | "permission"
                | "reply"
                | "queue"
                | "steer"
                | "writing"
                | "several"
                | "other"
                | "setting"
                | "defaults"
                | "reopen"
                | "refresh"
        ) {
            use vapor_proto::home::{Given, HomeReply, SessionInput};
            use vapor_proto::session_approval::Subject;
            use vapor_proto::session_input::{self, Availability, Timing};
            let mut start_id = None;
            let mut reply_id = None;
            let effect = match _request {
                HomeRequest::Look { .. } => return,
                HomeRequest::Open {
                    session,
                    need: None,
                    from: None,
                } if self.role == "reopen" && session == "closed-caraway" => "reopen",
                HomeRequest::Input {
                    action: SessionInput::Read { session },
                } if session == "s0"
                    && matches!(self.role.as_str(), "reply" | "queue" | "steer") =>
                {
                    let idle = self.role == "reply";
                    let offer = Availability {
                        target: session_input::Target {
                            subject: Subject {
                                host_id: "home".into(),
                                task_id: session,
                                created_at_secs: 1,
                                session_id: "wrapper-s0".into(),
                            },
                            instance: "1".repeat(32),
                            generation: "2".repeat(32),
                        },
                        prompt_revision: 42,
                        idle,
                        steer_turn: (!idle).then(|| "3".repeat(32)),
                    };
                    _into
                        .send(FromDaemon::Reply(
                            _number,
                            HomeReply::Input {
                                offer: Box::new(offer),
                            },
                        ))
                        .unwrap();
                    return;
                }
                HomeRequest::Input {
                    action: SessionInput::Send { input },
                } if input.target.subject.task_id == "s0"
                    && input.prompt_revision == 42
                    && input.text == "Reply for the café"
                    && !input.request_id.is_empty() =>
                {
                    let effect = match input.timing {
                        Timing::Reply if input.steer_turn.is_none() => "reply",
                        Timing::Queue if input.steer_turn.is_none() => "queue",
                        Timing::Steer if input.steer_turn == Some("3".repeat(32)) => "steer",
                        _ => "unexpected",
                    };
                    reply_id = Some(input.request_id);
                    effect
                }
                HomeRequest::Input {
                    action: SessionInput::Check { key, cancel },
                } if self.role == "queue"
                    && key.subject.task_id == "s0"
                    && key.subject.session_id == "wrapper-s0"
                    && !key.request_id.is_empty() =>
                {
                    reply_id = Some(key.request_id);
                    if cancel { "withdraw" } else { "check" }
                }
                HomeRequest::Login {
                    id,
                    act: vapor_proto::home::LoginAct::ReadAgain,
                } if self.role == "refresh" && id == "only-recipient" => "refresh",
                HomeRequest::Set {
                    to,
                    confirm: true,
                    quality: None,
                    local_model: None,
                } if self.role == "defaults"
                    && to == [(vapor_proto::settings::Setting::ContinueTurns, false)].into() =>
                {
                    "defaults"
                }
                HomeRequest::Set {
                    to,
                    confirm: false,
                    quality: None,
                    local_model: None,
                } if self.role == "setting"
                    && to == [(vapor_proto::settings::Setting::ContinueTurns, false)].into() =>
                {
                    "setting"
                }
                HomeRequest::Start { key, prompt, .. }
                    if !key.is_empty() && prompt == "Collect the notes\nfor the café" =>
                {
                    start_id = Some(key);
                    "prompt"
                }
                HomeRequest::Answer {
                    need,
                    seen,
                    given: Given::One(answer),
                } if need == "need-s2" && !seen.is_empty() && answer == "1" => "question",
                HomeRequest::Answer {
                    need,
                    seen,
                    given: Given::One(answer),
                } if need == "need-s1" && !seen.is_empty() && answer == "reject_once" => {
                    "permission"
                }
                HomeRequest::Answer {
                    need,
                    seen,
                    given: Given::Several(ids),
                } if need == "need-s2" && !seen.is_empty() && ids == ["0", "2"] => "several",
                HomeRequest::Answer {
                    need,
                    seen,
                    given: Given::Text(words),
                } if need == "need-s2" && !seen.is_empty() => match words.as_str() {
                    "SQLite\nfor the café" => "writing",
                    "Postgres\nSQLite\nfor the café" => "other",
                    _ => "unexpected",
                },
                _ => "unexpected",
            };
            // Record only a fixed name. Unless explicitly asked, withhold
            // the reply to exercise the pending state and retry protection.
            let path = PathBuf::from(std::env::var_os(SAVED).unwrap()).with_extension("effects");
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            writeln!(log, "{effect}").unwrap();
            if let Ok(result) = std::env::var("VAPOR_HOME_TEST_RECEIPT") {
                use vapor_proto::home::Refusal;
                let reply = match result.as_str() {
                    "withdraw" if matches!(effect, "queue" | "withdraw" | "check") => {
                        HomeReply::Delivery {
                            receipt: session_input::Receipt {
                                request_id: reply_id.unwrap(),
                                phase: if effect == "withdraw" {
                                    session_input::Phase::Cancelled
                                } else {
                                    session_input::Phase::Queued
                                },
                            },
                        }
                    }
                    "draft" if effect == "reopen" => HomeReply::Draft {
                        prompt: "Original request".into(),
                        choice: sample::busy().choices.default,
                    },
                    "done" => HomeReply::Done,
                    "started" => HomeReply::Started {
                        id: start_id.unwrap(),
                    },
                    "changed" => HomeReply::Refused {
                        why: Refusal::Changed,
                        say: "Question changed".into(),
                    },
                    "failed" => HomeReply::Refused {
                        why: Refusal::Failed,
                        say: "No response".into(),
                    },
                    _ => return,
                };
                _into.send(FromDaemon::Reply(_number, reply)).unwrap();
            }
        }
    }
}

/// This many sessions, and each of them works.
fn all_at_work(count: usize) -> Home {
    let mut home = sample::many(count);
    home.needs.clear();
    home.missions.clear();
    home.sessions.retain(|session| session.mission.is_none());
    home.sessions.truncate(count);
    for session in &mut home.sessions {
        session.state = SessionState::Working;
    }
    home
}

struct Window {
    master: Box<dyn MasterPty + Send>,
    slave: Box<dyn SlavePty + Send>,
    keys: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    output: Receiver<Vec<u8>>,
    /// Everything that the program wrote.
    seen: Vec<u8>,
    screen: VtScreen,
    /// The terminal's modes before the program started.
    before: String,
}

/// What is left when the program has ended.
struct Left {
    status: portable_pty::ExitStatus,
    seen: String,
    before: String,
    after: String,
}

fn cells(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: cols * 10,
        pixel_height: rows * 20,
    }
}

fn modes(master: &dyn MasterPty) -> String {
    let modes = master.get_termios().unwrap();
    format!(
        "{:?} {:?} {:?} {:?}",
        modes.input_flags, modes.output_flags, modes.control_flags, modes.local_flags
    )
}

impl Window {
    fn open(role: &str, cols: u16, rows: u16, saved: Option<&Path>) -> Self {
        let pair = native_pty_system().openpty(cells(cols, rows)).unwrap();
        let before = modes(&*pair.master);
        let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
        command.args(["--exact", "the_program_in_the_terminal", "--nocapture"]);
        command.cwd(env!("CARGO_MANIFEST_DIR"));
        command.env(ROLE, role);
        command.env("VISUAL", EDITOR);
        if let Some(saved) = saved {
            command.env(SAVED, saved);
        }
        let child = pair.slave.spawn_command(command).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (into, output) = channel();
        thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            while let Ok(n @ 1..) = reader.read(&mut buffer) {
                if into.send(buffer[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        Self {
            keys: pair.master.take_writer().unwrap(),
            master: pair.master,
            slave: pair.slave,
            child,
            output,
            seen: Vec::new(),
            screen: VtScreen::new(rows.into(), cols.into(), 0),
            before,
        }
    }

    fn press(&mut self, bytes: &[u8]) {
        self.keys.write_all(bytes).unwrap();
    }

    fn signal(&self, signal: &str) {
        let id = self.child.process_id().unwrap().to_string();
        let kill = Command::new("kill").args([signal, &id]).status();
        assert!(kill.unwrap().success());
    }

    /// Reads until this is so.
    fn until(&mut self, what: &str, so: impl Fn(&Self) -> bool) {
        while !so(self) {
            match self.output.recv_timeout(Duration::from_secs(30)) {
                Ok(bytes) => {
                    self.screen.feed(&bytes);
                    self.seen.extend(bytes);
                }
                // The picture alone can't say that the program is gone, because this terminal
                // has no second screen to go back from.
                Err(_) => panic!(
                    "{what} never came. Ended: {:?}. {:#?}",
                    self.child.try_wait(),
                    self.screen.visible_lines()
                ),
            }
        }
    }

    /// Reads whatever comes for this long.
    fn read_for(&mut self, long: Duration) {
        let end = Instant::now() + long;
        while let Ok(bytes) = self
            .output
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            self.screen.feed(&bytes);
            self.seen.extend(bytes);
        }
    }

    fn until_shown(&mut self, words: &str) {
        self.until(words, |w| {
            w.screen.frame_complete() && w.screen.visible_lines().iter().any(|l| l.contains(words))
        });
    }

    /// What a terminal sends when the pointer comes to the leftmost of these words.
    fn pointer_at(&self, words: &str) -> Vec<u8> {
        let lines = self.screen.visible_lines();
        let found = (1..).zip(&lines).filter_map(|(row, line)| {
            let before = &line[..line.find(words)?];
            Some((before.chars().count() + 1, row))
        });
        let (col, row) = found.min().unwrap();
        format!("\x1b[<35;{col};{row}M").into_bytes()
    }

    fn count(&self, what: &str) -> usize {
        let seen = self.seen.windows(what.len());
        seen.filter(|w| *w == what.as_bytes()).count()
    }

    fn frames(&self) -> usize {
        self.count(FRAME)
    }

    /// Waits for the program to end by itself, and reads what it wrote last.
    fn end(mut self) -> Left {
        let status = self.child.wait().unwrap();
        let after = modes(&*self.master);
        // The output ends once nothing has the terminal open.
        drop(self.slave);
        while let Ok(bytes) = self.output.recv_timeout(Duration::from_secs(30)) {
            self.seen.extend(bytes);
        }
        Left {
            status,
            seen: String::from_utf8_lossy(&self.seen).into_owned(),
            before: self.before,
            after,
        }
    }
}

impl Left {
    /// The terminal is as it was, and says these words where the shell goes on.
    fn is_as_before(&self, words: &str) {
        assert_eq!(self.before, self.after);
        let mut on = std::collections::BTreeMap::new();
        for part in self.seen.split("\x1b[?").skip(1) {
            let end = part.find(|c: char| c.is_ascii_alphabetic()).unwrap();
            for mode in part[..end].split(';') {
                on.insert(mode.to_owned(), &part[end..=end] == "h");
            }
        }
        assert!(on.len() > 6, "{on:?}");
        for (mode, on) in on {
            // Lines wrap and the cursor shows, as in every shell. Nothing else is on.
            assert_eq!(on, matches!(mode.as_str(), "7" | "25"), "mode {mode}");
        }
        let (_, shell) = self.seen.rsplit_once("\x1b[?1049l").unwrap();
        assert!(shell.contains(words), "{shell:?}");
    }
}

// [screen.widths] [screen.guard]
#[test]
fn old_display_shortcuts_leave_the_draft_and_saved_preference_alone() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("screen");
    let preference = dir.path().join("session-layout");
    std::fs::write(&preference, "checks").unwrap();
    let mut window = Window::open("busy", 60, 30, Some(&saved));
    window.until_shown("Allow once");
    window.press(b"draft\x0f 123\x14 done");
    window.until_shown("draft 123 done");
    window.press(b"\x03\x03");
    window.until_shown(QUIT);
    window.press(b"\x03");
    window.end().is_as_before("Ok(Quit)");
    assert_eq!(std::fs::read_to_string(preference).unwrap(), "checks");
}

// [queue.first] [queue.show-all] A wheel moves the request, then the keys continue from there.
#[test]
fn a_long_request_scrolls_above_its_answers_in_the_terminal() {
    let mut window = Window::open("long-request", 60, 24, None);
    window.until_shown("Read this line.");
    let row = |w: &Window, label: &str| {
        w.screen
            .visible_lines()
            .iter()
            .position(|line| line.contains(label))
            .unwrap()
    };
    let answer = row(&window, "Allow once");
    let body = row(&window, "Read this line.") + 1;
    let lines = window.screen.visible_lines();
    // A session in the list below can repeat the start of the same request.
    let count = lines[..answer]
        .iter()
        .filter(|line| line.contains("Read this line."))
        .count();
    let range = |first: usize| format!("{first}-{}/100", first + count - 1);
    assert!(
        lines.iter().any(|line| line.contains(&range(1))),
        "{lines:?}"
    );
    window.press(format!("\x1b[<65;9;{body}M").as_bytes());
    window.until_shown(&range(2));
    assert_eq!(row(&window, "Allow once"), answer);
    window.press(b"\x1b[B");
    window.until_shown("↵ read");
    window.press(b"\x1b[6~");
    window.until_shown(&range(1 + count));
    assert_eq!(row(&window, "Allow once"), answer);
    window.press(b"\x1b[5~");
    window.until_shown(&range(2));
    assert_eq!(row(&window, "Allow once"), answer);
    window.press(b"\x03");
    window.until_shown(QUIT);
    window.press(b"\x03");
    window.end().is_as_before("Ok(Quit)");
}

const QUIT: &str = "Press Ctrl+C again to quit.";

#[test]
fn it_gives_the_terminal_back_when_the_person_quits() {
    let mut window = Window::open("busy", 80, 24, None);
    window.until("a frame", |w| w.frames() > 0);
    window.press(b"\x03");
    window.until_shown(QUIT);
    window.press(b"\x03");
    let left = window.end();
    assert!(left.status.success());
    left.is_as_before("The screen ended: Ok(Quit)");
}

#[test]
fn it_gives_the_terminal_back_before_it_prints_a_crash() {
    let left = Window::open("crash", 80, 24, None).end();
    assert!(!left.status.success());
    left.is_as_before("The stand-in broke.");
}

#[test]
fn a_signal_ends_it_the_usual_way_with_the_terminal_as_it_was() {
    for signal in ["-TERM", "-HUP", "-INT"] {
        let mut window = Window::open("busy", 80, 24, None);
        window.until("a frame", |w| w.frames() > 0);
        window.signal(signal);
        let left = window.end();
        assert!(
            left.status.signal().is_some(),
            "{signal}: {:?}",
            left.status
        );
        left.is_as_before("");
    }
}

#[test]
fn it_ends_at_once_when_vapor_was_updated() {
    let left = Window::open("restart", 80, 24, None).end();
    assert!(left.status.success());
    left.is_as_before("The screen ended: Ok(Restart)");
}

#[test]
fn a_new_size_draws_the_whole_screen_once() {
    let mut window = Window::open("silent", 80, 24, None);
    window.until("a frame", |w| w.frames() > 0);
    window.press(b"\x03");
    window.until_shown(QUIT);
    assert_eq!(window.count("\x1b[2J"), 1);
    window.screen.resize(12, 40);
    window.master.resize(cells(40, 12)).unwrap();
    window.until("the new size", |w| w.count("\x1b[2J") == 2);
    window.until_shown(QUIT);
    window.press(b"\x03");
    window.end().is_as_before("Ok(Quit)");
}

#[test]
fn the_editor_has_the_terminal_and_the_keys_until_it_closes() {
    let mut window = Window::open("silent", 80, 24, None);
    window.until("a frame", |w| w.frames() > 0);
    window.press(b"Before\x07");
    window.until_shown("The editor is open.");
    // Ctrl+C and Ctrl+\ belong to the editor while it has the terminal.
    window.press(b"\x03\x1cFrom the editor\n");
    window.until_shown("From the editor, saved");
    window.press(b"!");
    window.until_shown("From the editor, saved!");
    window.signal("-TERM");
    window.end().is_as_before("");
}

// [screen.restart]
#[test]
fn the_next_start_shows_the_last_screen_before_the_daemon_says_anything() {
    let folder = tempfile::tempdir().unwrap();
    let saved = folder.path().join("screen.json");
    let mut window = Window::open("busy", 80, 30, Some(&saved));
    window.until_shown("5 active");
    window.press(b"@sol Fix the login");
    window.until_shown("Codex · Sol");
    window.until_shown("Fix the login");
    // What Rex sends when the person closes the tab.
    window.signal("-HUP");
    window.end();
    let mut window = Window::open("silent", 80, 30, Some(&saved));
    window.until("a frame", |w| w.frames() > 0);
    let shown = window.screen.visible_lines().join("\n");
    for words in [
        "Fix the login",
        "Codex · Sol",
        "4 need you · 3 idle · 5 working",
        "5 active",
    ] {
        assert!(shown.contains(words), "{shown}");
    }
    window.signal("-HUP");
    window.end();
}

// [screen.fast]
#[test]
fn each_key_costs_one_small_frame_and_nothing_else_is_written() {
    let mut window = Window::open("silent", 80, 24, None);
    window.until("the questions", |w| w.count("a=q") == 1);
    window.press(b"\x03");
    window.until_shown(QUIT);
    let (frames, bytes) = (window.frames(), window.seen.len());
    for _ in 0..10 {
        // Any key but Ctrl+C takes the words away.
        window.press(b"\x1b[C");
        window.until("no words", |w| {
            w.screen.frame_complete() && !w.screen.visible_lines().concat().contains(QUIT)
        });
        window.press(b"\x03");
        window.until_shown(QUIT);
    }
    assert_eq!(window.frames(), frames + 20);
    let each = (window.seen.len() - bytes) / 20;
    assert!(each < 300, "{each} bytes for a frame");
    window.press(b"\x03");
    window.end().is_as_before("Ok(Quit)");
}

/// Leave the same first picture for every start we time.
fn keep_screen(role: &str, cols: u16, rows: u16, path: &Path) {
    let mut window = Window::open(role, cols, rows, Some(path));
    window.until_shown("5 active");
    window.signal("-TERM");
    window.end();
}

// [screen.restart]
#[test]
fn the_waiting_command_returns_after_the_terminal_questions_without_a_key() {
    let folder = tempfile::tempdir().unwrap();
    let saved = folder.path().join("screen.json");
    keep_screen("busy", 80, 30, &saved);
    let mut window = Window::open("busy", 80, 30, Some(&saved));
    window.until("the second frame", |w| w.frames() >= 2);
    window.signal("-TERM");
    let seen = window.end().seen;

    // One read of the terminal may contain both frames. Replay them separately.
    let mut frames = seen.split_inclusive(FRAME);
    let first = frames.next().unwrap();
    let second = frames.next().unwrap();
    let (questions, _) = second.split_once("\x1b[?2026h").unwrap();
    assert!(questions.contains("a=q"));
    let mut screen = VtScreen::new(30, 80, 0);
    screen.feed(first.as_bytes());
    let kept = screen.visible_lines().join("\n");
    assert!(
        kept.contains("5 active") && !kept.contains(COMMAND),
        "{kept}"
    );
    screen.feed(second.as_bytes());
    let live = screen.visible_lines().join("\n");
    assert!(live.contains(COMMAND), "{live}");
}

// [screen.fast]
/// Prints the two times that `budgets.json` limits:
/// `cargo test --release -p vapor-home --test terminal -- --ignored --nocapture`
#[test]
#[ignore = "It times the screen, which says nothing about a debug build."]
fn time_the_first_frame_and_each_key() {
    let p95 = |mut times: Vec<Duration>| {
        times.sort_unstable();
        times[times.len() * 95 / 100].as_secs_f64() * 1_000.0
    };
    let mut worst = (0.0_f64, 0.0_f64);
    // A pane among others, one that has a laptop's display, and one that has a large one.
    for (cols, rows) in [(80, 30), (220, 60), (360, 93)] {
        let (program, first, keys) = times_at(cols, rows);
        let (program, first, keys) = (p95(program), p95(first), p95(keys));
        println!(
            "The system needed {program:.2} ms to start the program. At {cols} by {rows}, the \
             first frame was there after {first:.2} ms, and a key took {keys:.2} ms."
        );
        worst = (worst.0.max(first), worst.1.max(keys));
    }
    println!("PERF_METRIC home_first_frame_ms_p95={:.2}", worst.0);
    println!("PERF_METRIC home_key_to_frame_ms_p95={:.2}", worst.1);
}

/// Prints what the signs of working sessions cost on a large display, with this many of them:
/// the bytes, and how much of one processor core. The same command as above.
// [screen.fast]
#[test]
#[ignore = "It times the screen, which says nothing about a debug build."]
fn time_the_signs_that_move() {
    const SECONDS: u64 = 20;
    for count in [9, 40] {
        // The same day with the signs standing still, for what else goes on.
        let [moves, still] = ["works", "still"].map(|role| {
            let mut window = Window::open(&format!("{role} {count}"), 360, 93, None);
            window.until_shown("Fix the flaky upload test");
            window.read_for(Duration::from_secs(2));
            let id = window.child.process_id().unwrap();
            let (before, seen) = (worked(id), window.seen.len());
            window.read_for(Duration::from_secs(SECONDS));
            let cost = (worked(id) - before, window.seen.len() - seen);
            let signs = |c: &char| ('\u{2801}'..='\u{28ff}').contains(c);
            let shown = window.screen.visible_lines().concat();
            window.signal("-TERM");
            window.end();
            (cost, shown.chars().filter(signs).count())
        });
        let ((worked, bytes), signs) = moves;
        // The curve of the usage is made of the same letters.
        let signs = signs - still.1;
        let share = |worked: Duration| worked.as_secs_f64() * 100.0 / SECONDS as f64;
        println!(
            "PERF_METRIC home_signs_{count}: {signs} signs in view, {} bytes a second, {:.3}% of \
             a core, and {:.3}% while they stand still",
            bytes as u64 / SECONDS,
            share(worked),
            share(still.0.0),
        );
    }
}

/// How long the processor has worked for this program so far.
fn worked(id: u32) -> Duration {
    // Linux counts it for each thread, in nanoseconds.
    if let Ok(threads) = std::fs::read_dir(format!("/proc/{id}/task")) {
        let each = threads.filter_map(|thread| {
            let line = std::fs::read_to_string(thread.ok()?.path().join("schedstat")).ok()?;
            line.split(' ').next()?.parse::<u64>().ok()
        });
        return Duration::from_nanos(each.sum());
    }
    // Everywhere else, `ps` says it as `0:01.23`.
    let id = id.to_string();
    let said = Command::new("ps").args(["-o", "time=", "-p", &id]).output();
    let said = String::from_utf8(said.unwrap().stdout).unwrap();
    let parts = said
        .trim()
        .split(':')
        .map(|part| part.parse::<f64>().unwrap());
    Duration::from_secs_f64(parts.fold(0.0, |all, part| all * 60.0 + part))
}

/// Replay only on failure. A frame that ended one wait too soon can put the
/// following keys a frame behind, so show the earlier steps as well.
fn frame_report(cols: u16, rows: u16, seen: &str, steps: &[Vec<u8>], counts: &[usize]) -> String {
    use std::fmt::Write as _;

    let mut report = String::new();
    let mut screen = VtScreen::new(rows.into(), cols.into(), 0);
    let mut frames = seen.split_inclusive(FRAME);
    for frame in frames.by_ref().take(counts[0]) {
        screen.feed(frame.as_bytes());
    }
    for (i, (step, pair)) in steps.iter().zip(counts.windows(2)).enumerate() {
        let count = pair[1] - pair[0];
        let key = String::from_utf8_lossy(step);
        let unit = if count == 1 { "frame" } else { "frames" };
        writeln!(report, "step {} {key:?} saw {count} {unit}", i + 1).unwrap();
        for number in pair[0] + 1..=pair[1] {
            let frame = frames.next().unwrap();
            let before = screen.visible_lines();
            let cursor = screen.cursor();
            screen.feed(frame.as_bytes());
            writeln!(
                report,
                "  frame {number} cursor {cursor:?} -> {:?}",
                screen.cursor()
            )
            .unwrap();
            let lines = before.into_iter().zip(screen.visible_lines()).enumerate();
            let mut changed = lines.filter(|(_, (a, b))| a != b).peekable();
            if changed.peek().is_none() {
                let output: String = frame.chars().take(160).collect();
                writeln!(report, "    same text, output {output:?}").unwrap();
            }
            for (row, (a, b)) in changed {
                writeln!(report, "    row {} {a:?} -> {b:?}", row + 1).unwrap();
                if count == 1 {
                    break;
                }
            }
        }
    }
    report
}

#[test]
fn an_extra_frame_reports_the_step_and_the_rows_that_changed() {
    let seen = format!("ready{FRAME}\rF    {FRAME}\rFi{FRAME}\x1b[2;1Hrequest{FRAME}cleanup");
    let report = frame_report(80, 30, &seen, &[b"F".to_vec(), b"i".to_vec()], &[1, 2, 4]);
    assert!(report.contains(r#"step 2 "i" saw 2 frames"#), "{report}");
    assert!(report.contains(r#"row 1 "F" -> "Fi""#), "{report}");
    assert!(report.contains(r#"row 2 "" -> "request""#), "{report}");
    assert!(!report.contains("cleanup"), "{report}");
}

/// How long the start of the program took, the first frame, and each key, in 40 runs.
fn times_at(cols: u16, rows: u16) -> (Vec<Duration>, Vec<Duration>, Vec<Duration>) {
    let folder = tempfile::tempdir().unwrap();
    let [kept, saved] = ["kept.json", "screen.json"].map(|name| folder.path().join(name));
    let (role, live) = if cols < 100 {
        ("busy", COMMAND)
    } else {
        ("many", SAID)
    };
    keep_screen(role, cols, rows, &kept);
    let kept = std::fs::read(&kept).unwrap();
    let (mut program, mut first, mut keys) = (Vec::new(), Vec::new(), Vec::new());
    for run in 1..=40 {
        // Without what the last one typed.
        std::fs::write(&saved, &kept).unwrap();
        let start = Instant::now();
        let mut window = Window::open(role, cols, rows, Some(&saved));
        window.until("the program", |w| w.count("running 1 test") == 1);
        program.push(start.elapsed());
        window.until("a frame", |w| w.frames() > 0);
        first.push(start.elapsed());
        window.until("the questions", |w| w.count("a=q") == 1);
        // The daemon restores words missing from the saved screen in a frame of its own.
        // Wait for that frame before timing the first key.
        window.until_shown(live);
        // Letters change one row, and what comes after them changes nearly every row.
        let mut steps: Vec<Vec<u8>> = b"Fix the up".iter().map(|c| vec![*c]).collect();
        if role == "many" {
            // The preview follows the highlight, and then the pointer.
            steps.extend([b"\x1b[B", b"\x1b[B", b"\x1b[B", b"\x1b[A", b"\x1b[A"].map(Vec::from));
            let [login, mission, request] = [" clb ", "Keep the test", "Rotate the signing"]
                .map(|words| window.pointer_at(words));
            steps.extend([login.clone(), mission.clone(), request, login, mission]);
            // Back to the text, which goes, and through the sessions, each with its preview.
            steps.extend(["\x1b[27u", "\x15"].map(Vec::from));
            steps.extend("CCDBBBAA".chars().map(|c| format!("\x1b[{c}").into_bytes()));
        } else {
            // Ctrl+F shows the sessions, and Esc hides them.
            steps.extend(
                [&b"\x06"[..], b"\x1b[27u"]
                    .repeat(5)
                    .into_iter()
                    .map(Vec::from),
            );
        }
        let mut counts = Vec::with_capacity(steps.len() + 1);
        for step in &steps {
            let frames = window.frames();
            counts.push(frames);
            let start = Instant::now();
            window.press(step);
            window.until("a frame", |w| w.frames() > frames);
            keys.push(start.elapsed());
        }
        window.signal("-TERM");
        // A second frame for one key would have ended the wait for the next one too early.
        let seen = window.end().seen;
        let before = counts[0];
        let total = seen.matches(FRAME).count();
        counts.push(total);
        assert_eq!(
            total,
            before + steps.len(),
            "{role} {cols} by {rows}, run {run}, {before} frames before the first key\n{}",
            frame_report(cols, rows, &seen, &steps, &counts)
        );
    }
    (program, first, keys)
}
