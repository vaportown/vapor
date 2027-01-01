// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! From an empty home folder to a first session, with the real program in a real terminal. The
//! client, Rex, the browser, and the daemon are stand-ins.

use portable_pty::{Child, CommandBuilder, PtyPair, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::{fs, thread};
use tempfile::TempDir;
// The stand-ins are also part of the program's own tests, where the pool file is `crate::client`.
use vapor::client;
use vapor_home::sample;
use vapor_proto::home::{
    self as wire, Client, HomeEvent, HomeReply, HomeRequest, Place, Session, SessionState, TypedIn,
};
use vapor_vt::VtScreen;

#[path = "../src/onboarding/stand_in.rs"]
#[allow(dead_code)]
mod stand_in;
use stand_in::{Asked, Home, serve};

const PROMPT: &str = "Fix the flaky upload test";
// The setup command appears before sign-in and disappears when setup finishes.
const FIRST_RUN: &str = "vapor connections add";

/// A terminal that runs the program.
struct Window {
    child: Box<dyn Child + Send + Sync>,
    keys: Box<dyn Write + Send>,
    output: Receiver<Vec<u8>>,
    screen: VtScreen,
    // Darwin can discard the last output when the last slave closes.
    _pair: PtyPair,
}

impl Window {
    fn open(folder: &Path, args: &[&str], environment: &[(&'static str, OsString)]) -> Self {
        let (rows, cols) = (40, 100);
        let size = PtySize {
            rows,
            cols,
            ..PtySize::default()
        };
        let pair = native_pty_system().openpty(size).unwrap();
        // Reuse the same journeys to qualify a copied Mac release.
        let program = std::env::var_os("VAPOR_TEST_MAC_BUNDLE")
            .map(|app| Path::new(&app).join("Contents/Helpers/vapor"))
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_vapor").into());
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.cwd(folder);
        command.env_clear();
        command.env("TERM", "xterm-256color");
        for (name, value) in environment {
            command.env(name, value);
        }
        let child = pair.slave.spawn_command(command).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (into, output) = channel();
        thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            loop {
                let n = match reader.read(&mut buffer) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) | Ok(0) => return,
                    Ok(n) => n,
                };
                if into.send(buffer[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            keys: pair.master.take_writer().unwrap(),
            output,
            screen: VtScreen::new(rows.into(), cols.into(), 0),
            _pair: pair,
        }
    }

    fn text(&self) -> String {
        self.screen.visible_lines().join("\n")
    }

    fn press(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    // The lane report keeps "Test failed:" and the text on that same line.
    #[track_caller]
    fn failed(&self, why: &str) -> ! {
        panic!("Test failed: {why} with {:?}", self.text().trim())
    }

    /// Reads for at most this long, until the terminal shows it.
    #[track_caller]
    fn sees(&mut self, within: Duration, it: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if self.screen.frame_complete() && it(&self.text()) {
                return true;
            }
            // The parent keeps the slave open, so EOF cannot tell us the program
            // finished. Check first, then let the reader deliver the last output.
            let ended = self.child.try_wait().unwrap();
            let remaining = deadline.saturating_duration_since(Instant::now());
            // A busy machine can take a while to deliver what a program wrote last.
            let patience = Duration::from_millis(if ended.is_some() { 1000 } else { 50 });
            let output = self.output.recv_timeout(remaining.min(patience));
            match (output, ended) {
                (Ok(bytes), _) => self.screen.feed(&bytes),
                (Err(_), Some(status)) => self.failed(&format!("program exited ({status})")),
                (Err(RecvTimeoutError::Disconnected), _) => self.failed("terminal closed"),
                (Err(RecvTimeoutError::Timeout), _) => {}
            }
            if Instant::now() >= deadline {
                return self.screen.frame_complete() && it(&self.text());
            }
        }
    }

    #[track_caller]
    fn until(&mut self, it: impl Fn(&str) -> bool) {
        // Only here so that something broken fails the test instead of hanging it.
        if !self.sees(Duration::from_secs(30), it) {
            self.failed("program still running");
        }
    }

    /// Presses Enter until it shows these words. The screen ignores a key that comes in the
    /// moment after a button did, because nobody can mean it.
    #[track_caller]
    fn enter_until(&mut self, words: &str) {
        for _ in 0..40 {
            self.press("\r");
            if self.sees(Duration::from_millis(600), |text| text.contains(words)) {
                return;
            }
        }
        self.failed(&format!("Enter never showed {words:?}"));
    }

    /// Clicks these words until they leave. The screen ignores a click on a row that moved a
    /// moment ago, because nobody can mean it.
    #[track_caller]
    fn click(&mut self, words: &str) {
        for _ in 0..40 {
            let lines = self.screen.visible_lines();
            let at = lines.iter().enumerate().find_map(|(row, line)| {
                let before = line.split_once(words)?.0;
                Some((row + 1, before.chars().count() + 1))
            });
            let Some((row, column)) = at else {
                return;
            };
            // The button goes down and up again.
            self.press(&format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m"));
            self.sees(Duration::from_millis(600), |text| !text.contains(words));
        }
        self.failed(&format!("clicking {words:?} left it on screen"));
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The daemon, and Rex, which opens a pane for it.
struct Daemon {
    home: Home,
    environment: OnceLock<Vec<(&'static str, OsString)>>,
    /// The old daemon normally answers 404. None drops a connection without replying.
    old_feed: Mutex<VecDeque<Option<u16>>>,
    feeds: Mutex<Vec<TcpStream>>,
    pane: Mutex<Option<Window>>,
    /// Where the person typed `vapor`, once the terminal has said so.
    typed: Mutex<Option<TypedIn>>,
    /// The prompts that started a session, and where.
    started: Mutex<Vec<(String, Option<String>)>>,
}

/// The pane in Rex with the person's shell.
const SHELL: &str = "shell";
/// The folder of that shell, in the home folder.
const WORK: &str = "work";

impl Daemon {
    /// Also returns the home folder's owner, which removes it at the end of the test.
    fn start(in_rex: bool) -> (TempDir, Arc<Self>) {
        let folder = tempfile::tempdir().unwrap();
        let daemon = Arc::new(Self {
            home: Home(folder.path().canonicalize().unwrap()),
            environment: OnceLock::new(),
            old_feed: Mutex::default(),
            feeds: Mutex::default(),
            pane: Mutex::default(),
            typed: Mutex::default(),
            started: Mutex::default(),
        });
        let answers = daemon.clone();
        let at = serve(move |asked| answers.answer(asked));
        let mut environment = daemon.home.furnish(at);
        if in_rex {
            environment.extend([("TERM_PROGRAM", "rex".into()), ("REX_BLOCK", SHELL.into())]);
        }
        daemon.environment.set(environment).unwrap();
        daemon.home.daemon_runs();
        fs::create_dir(daemon.home.0.join(WORK)).unwrap();
        (folder, daemon)
    }

    /// Rex opens its panes in the home folder.
    fn open(&self, args: &[&str]) -> Window {
        Window::open(&self.home.0, args, self.environment.get().unwrap())
    }

    /// The person types `vapor` in the folder of their project.
    fn vapor(&self) -> Window {
        let folder = self.home.0.join(WORK);
        Window::open(&folder, &[], self.environment.get().unwrap())
    }

    fn state(&self) -> wire::Home {
        let logins = self.home.logins();
        let mut state = if logins.is_empty() {
            sample::first_run()
        } else {
            sample::quiet()
        };
        // The daemon knows it before the screen opens, also while there is no login.
        state.choices.typed.clone_from(&self.typed.lock().unwrap());
        let Some((id, name, _)) = logins.first() else {
            return state;
        };
        state.usage.logins.retain(|l| l.client == Client::Claude);
        state.usage.logins.truncate(1);
        (state.usage.logins[0].id, state.usage.logins[0].name) = (id.clone(), name.clone());
        let session = |_| Session {
            id: "first".into(),
            title: PROMPT.into(),
            client: Client::Claude,
            family: None,
            effort: None,
            folder: "/src/api".into(),
            state: SessionState::Working,
            place: Place::Rex {
                group: "vapor".into(),
                tab: "first".into(),
                order: 0,
            },
            started: sample::NOW,
            updated: sample::NOW,
            summary: String::new(),
            mission: None,
            role: None,
            login: None,
            launch: None,
            cut_off: false,
            turn_end: None,
            summary_at: None,
            uses_current_settings: false,
            archive_revision: None,
            ultra: false,
            repository: None,
            branch: None,
        };
        state.sessions = self.started.lock().unwrap().iter().map(session).collect();
        state
    }

    fn send(&self, to: &mut [TcpStream]) {
        let event = HomeEvent::All(Box::new(self.state()));
        let line = serde_json::to_string(&event).unwrap() + "\n";
        for feed in to {
            let _ = feed.write_all(line.as_bytes());
        }
    }

    fn answer(&self, asked: Asked) {
        if self.home.0.join("old").exists() {
            return self.answer_as_old(asked);
        }
        if asked.what.starts_with(&format!("GET {}", wire::FEED)) {
            let mut feed = [asked.answer(200, "")];
            self.send(&mut feed);
            self.feeds.lock().unwrap().extend(feed);
            return;
        }
        if asked.what == format!("POST {}", wire::ACT) {
            let reply = match serde_json::from_slice(&asked.body).unwrap() {
                HomeRequest::Show { from, folder, .. } => {
                    // Rex's own key names no pane.
                    if let Some(pane) = from {
                        assert_eq!(pane, SHELL);
                        let typed = folder.map(|folder| TypedIn { folder, at: 1 });
                        *self.typed.lock().unwrap() = typed;
                        *self.pane.lock().unwrap() = Some(self.open(&["--here"]));
                    }
                    HomeReply::Shown {
                        group: "vapor".into(),
                        say: None,
                    }
                }
                HomeRequest::AddLogin {
                    client: Client::Claude,
                } => {
                    let sign_in = ["harness", "login", "claude"];
                    let mut pane = self.pane.lock().unwrap();
                    pane.get_or_insert_with(|| self.open(&sign_in));
                    HomeReply::Done
                }
                HomeRequest::Start { prompt, choice, .. } => {
                    self.started.lock().unwrap().push((prompt, choice.folder));
                    HomeReply::Started { id: "first".into() }
                }
                other => panic!("nobody pressed anything for {other:?}"),
            };
            asked.answer(200, &serde_json::to_string(&reply).unwrap());
        } else {
            self.home.answer(asked);
        }
        self.send(&mut self.feeds.lock().unwrap());
    }

    /// Types the first prompt. This is the last step, however the login got here.
    fn first_session(&self, screen: &mut Window) {
        screen.until(|text| !text.contains(FIRST_RUN));
        screen.press(PROMPT);
        screen.until(|text| text.contains(PROMPT));
        screen.enter_until("Started");
        screen.until(|text| text.contains("1 working"));
        // It runs where the person typed `vapor`.
        let work = self.home.0.join(WORK).to_str().map(str::to_owned);
        assert_eq!(*self.started.lock().unwrap(), [(PROMPT.to_owned(), work)]);
        assert_eq!(self.home.logins()[0].1, "ann@example.com");
    }
}

/// Keep both ends open so the test can send a line even if the client stops.
fn pause_in_browser(home: &Home) -> fs::File {
    let browser = home.0.join("browser");
    let made = std::process::Command::new("mkfifo").arg(&browser).status();
    assert!(made.unwrap().success());
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(browser)
        .unwrap()
}

#[test]
fn signing_in_reports_a_hold_set_while_the_browser_is_open() {
    let (_folder, daemon) = Daemon::start(false);
    let home = &daemon.home;
    home.person_picks(&["ann@example.com/1", "ann@example.com/1"]);
    let mut first = daemon.open(&["harness", "login", "claude"]);
    first.until(|text| text.contains("is signed in as ann@example.com"));
    assert!(first.child.wait().unwrap().success());
    let id = home.row("claude:ann-example").id;

    let mut browser = pause_in_browser(home);
    let mut pane = daemon.open(&["harness", "login", &id.0]);
    pane.until(|text| text.contains("Choosing an account"));
    let held = home.paused(&id, "OAuth audit");
    browser.write_all(b"continue\n").unwrap();
    pane.until(|text| {
        text.contains("paused in an earlier release")
            && text.contains("vapor harness unhold claude:ann-example")
    });
    assert!(pane.child.wait().unwrap().success());
    assert_eq!(home.row(&id.0).readiness, held.readiness);
}

#[test]
#[ignore = "waits for the terminal and browser stand-in (scripts/long-tests.sh)"]
fn an_issue_draft_can_start_before_a_login_and_survives_a_missing_browser() {
    let (_folder, daemon) = Daemon::start(false);
    let home = &daemon.home;
    let mut screen = daemon.vapor();
    screen.until(|text| text.contains("Sign in to Claude Code"));
    let draft = "opened https://github.com/vaportown/vapor/issues/new?body=";
    screen.press("?");
    screen.until(|text| text.contains("GitHub bug"));
    screen.press("\x1b");
    screen.until(|text| text.contains("Sign in to Claude Code"));
    assert_eq!(home.calls(draft), 0);
    fs::write(home.0.join("no-browser"), "").unwrap();
    screen.press("?");
    screen.until(|text| text.contains("GitHub bug"));
    screen.press("\x02");
    screen.until(|text| text.contains("Steps to reproduce"));
    assert_eq!(home.calls(draft), 0);
    screen.press("\x1b");
    screen.until(|text| text.contains("GitHub bug"));
    assert_eq!(home.calls(draft), 0);
    screen.press("\x02");
    screen.until(|text| text.contains("Steps to reproduce"));
    screen.enter_until("vapor bug");
    assert_eq!(home.calls(draft), 1);
    assert!(home.logins().is_empty());
}

#[test]
#[ignore = "waits for the screen to accept Enter (scripts/long-tests.sh)"]
fn someone_new_signs_in_and_starts_a_session_in_three_steps() {
    let (_folder, daemon) = Daemon::start(false);
    let home = &daemon.home;
    let mut browser = pause_in_browser(home);
    home.person_picks(&["ann@example.com/1"]);

    let mut screen = daemon.vapor();
    screen.until(|text| text.contains("Sign in to Claude Code"));
    // 1. The button.
    screen.enter_until("in the pane that opened");
    let mut pane = daemon.pane.lock().unwrap().take().unwrap();
    pane.until(|text| text.contains("claude.ai is open in that browser"));
    // 2. The sign-in on Claude's own page.
    browser.write_all(b"continue\n").unwrap();
    pane.until(|text| text.contains("ann@example.com"));
    assert!(pane.child.wait().unwrap().success());
    // 3. The prompt.
    daemon.first_session(&mut screen);
}

#[test]
#[ignore = "waits for the screen to accept taps (scripts/long-tests.sh)"]
fn someone_in_rex_who_uses_claude_code_already_starts_a_session_in_two_steps() {
    let (_folder, daemon) = Daemon::start(true);
    daemon.home.uses_claude("ann@example.com/1");
    // Vapor opens in a group of its own, and the shell is free again.
    let mut shell = daemon.vapor();
    assert!(shell.child.wait().unwrap().success());
    let mut screen = daemon.pane.lock().unwrap().take().unwrap();
    screen.until(|text| text.contains("Add Claude Code"));
    // 1. The button.
    screen.click("Add Claude Code");
    // 2. The prompt.
    daemon.first_session(&mut screen);
    assert!(daemon.pane.lock().unwrap().is_none());

    // The person's settings for Rex change only after a yes.
    let settings = daemon.home.0.join(".config/rex/init.lua");
    screen.until(|text| text.contains("Add the key"));
    assert!(!settings.exists());
    screen.click("Add the key");
    screen.until(|text| text.contains("Cmd+J opens Vapor."));
    assert!(fs::read_to_string(settings).unwrap().contains("cmd+j"));
    screen.press("\x1b");
    screen.until(|text| !text.contains("Cmd+J"));
    // The key goes to the group that this prints.
    let mut key = daemon.open(&["rex", "open"]);
    assert!(key.child.wait().unwrap().success());
    key.until(|text| text.trim() == "vapor");
}

/// What 0.7.85 says about itself while three sessions run.
const OLD_META: &str = r#"{"host":"mac","features":[{"name":"events","levels":[]}],
"log":{"id":"0a","head":1,"lost":0},"event_types":[],"open_families":[],"reserved_prefixes":[],
"v1_aliases":{},"version":"0.7.85","daemonProtocol":{"min":1,"max":1},"updatePending":null,
"liveSessions":3,"runningJobs":JOBS}"#;
const IN_PLACE: &str = r#"[{"name":"restart-in-place"},{"name":"events""#;

impl Daemon {
    /// An update came, and the daemon from before it runs on. While the file `busy` is there, it
    /// works on something itself. With the file `in-place`, it can start the new one itself.
    fn is_old(&self) {
        let home = &self.home.0;
        let program = home.join("bin/vapord");
        let script = "#!/bin/sh\necho \"vapord $(cat \"$HOME/installed\")\"\n";
        vapor_test_support::write_ready_script(&program, script, 0o755);
        fs::write(home.join("installed"), env!("CARGO_PKG_VERSION")).unwrap();
        fs::write(home.join("service-pid"), std::process::id().to_string()).unwrap();
        let program = program.display();
        let plist = format!("<key>ProgramArguments</key><array><string>{program}</string></array>");
        for (service, text) in [
            ("Library/LaunchAgents/town.vapor.vapord.plist", plist),
            (
                ".config/systemd/user/vapord.service",
                format!("ExecStart=\"{program}\"\n"),
            ),
        ] {
            let service = home.join(service);
            fs::create_dir_all(service.parent().unwrap()).unwrap();
            fs::write(service, text).unwrap();
        }
        fs::write(home.join("old"), "").unwrap();
    }

    /// It knows no screen.
    fn answer_as_old(&self, asked: Asked) {
        let jobs = u8::from(self.home.0.join("busy").exists());
        let mut meta = OLD_META.replace("JOBS", &jobs.to_string());
        if self.home.0.join("in-place").exists() {
            meta = meta.replace(r#"[{"name":"events""#, IN_PLACE);
        }
        let body = match asked.what.as_str() {
            "GET /v1/health" if fs::remove_file(self.home.0.join("slow")).is_ok() => return,
            "GET /v1/health" => r#"{"status":"ok","version":"0.7.85"}"#.to_owned(),
            "GET /v2/meta" => meta,
            what if what.starts_with(&format!("GET {}", wire::FEED)) => {
                let next = self.old_feed.lock().unwrap().pop_front();
                if let Some(status) = next.unwrap_or(Some(404)) {
                    asked.answer(status, "");
                }
                return;
            }
            what if what.contains("/v1/home/") => return drop(asked.answer(404, "")),
            _ => return self.home.answer(asked),
        };
        asked.answer(200, &body);
    }

    fn restarts(&self) -> usize {
        self.home.calls("service: kickstart -k ") + self.home.calls("service: --user restart ")
    }
}

const STARTS: &str = "Vapor was updated. Starting its new service. Your sessions go on.";

#[test]
fn after_an_update_vapor_replaces_the_old_daemon_and_opens_in_its_group() {
    let (_folder, daemon) = Daemon::start(true);
    daemon.is_old();
    let mut shell = daemon.vapor();
    assert!(shell.child.wait().unwrap().success(), "{}", shell.text());
    shell.until(|text| text.contains(STARTS));
    let mut screen = daemon.pane.lock().unwrap().take().unwrap();
    screen.until(|text| text.contains(FIRST_RUN));
    assert_eq!(daemon.restarts(), 1);
}

// [screen.restart]
/// launchd refuses the first start of a new release. The old daemon doesn't need it for that.
#[test]
fn after_an_update_an_old_daemon_that_can_starts_the_new_one_itself() {
    let (_folder, daemon) = Daemon::start(true);
    daemon.is_old();
    fs::write(daemon.home.0.join("in-place"), "").unwrap();
    let mut shell = daemon.vapor();
    assert!(shell.child.wait().unwrap().success(), "{}", shell.text());
    let asked = daemon.home.calls("service: kill SIGUSR2 ");
    let expected = if cfg!(target_os = "macos") {
        (1, 0)
    } else {
        (0, 1)
    };
    assert_eq!((asked, daemon.restarts()), expected);
}

#[test]
#[ignore = "waits for the restart prompt and checks for an early restart (scripts/long-tests.sh)"]
fn an_old_daemon_ends_its_work_first() {
    an_old_daemon(false);
}

#[test]
#[ignore = "waits for the restart prompt and checks for an early restart (scripts/long-tests.sh)"]
fn an_old_daemon_is_replaced_at_once_when_the_person_presses_enter() {
    an_old_daemon(true);
}

fn an_old_daemon(enter: bool) {
    const QUESTION: &str = "Press Enter to restart it now.";
    let (_folder, daemon) = Daemon::start(false);
    daemon.is_old();
    let busy = daemon.home.0.join("busy");
    fs::write(&busy, "").unwrap();
    // Lose the first health reply and hold the feed until setup draws.
    let slow = daemon.home.0.join("slow");
    fs::write(&slow, "").unwrap();
    let mut hold = daemon.old_feed.lock().unwrap();
    let mut first = daemon.vapor();
    first.until(|text| text.contains(FIRST_RUN));
    // The screen loses one feed reply, then sees a 404 and starts again.
    // With Enter, the new process loses its health reply. Without Enter, it loses its feed reply.
    *hold = [None, Some(404)].into();
    if enter {
        fs::write(&slow, "").unwrap();
    } else {
        hold.push_back(None);
    }
    drop(hold);
    first.until(|text| text.contains(QUESTION));
    assert!(!slow.exists() && daemon.old_feed.lock().unwrap().is_empty());
    let mut second = daemon.vapor();
    second.press("\r");
    second.until(|text| text.contains(QUESTION));
    // That Enter came before the question.
    assert!(!second.sees(Duration::from_millis(600), |text| text.contains(STARTS)));
    assert_eq!(daemon.restarts(), 0);
    // VtScreen keeps the first screen's rows when Vapor leaves the alternate screen.
    // Wait for the service call and a new frame that clears the question.
    let reopened =
        |text: &str| !text.contains(QUESTION) && text.contains(FIRST_RUN) && daemon.restarts() > 0;
    if enter {
        first.press("\r");
        second.until(reopened);
    } else {
        drop(second);
        fs::remove_file(busy).unwrap();
    }
    first.until(reopened);
    assert_eq!(daemon.restarts(), 1);
}

#[test]
fn an_old_daemon_that_cannot_be_replaced_says_what_the_person_does() {
    let (_folder, daemon) = Daemon::start(false);
    daemon.is_old();
    // The terminal may break a line anywhere.
    let flat = |text: &str| text.split_whitespace().collect::<String>();
    let says = |words: &str| {
        let mut window = daemon.vapor();
        window.until(|text| flat(text).contains(&flat(words)));
        assert!(!window.child.wait().unwrap().success());
    };
    fs::write(daemon.home.0.join("installed"), "0.7.85").unwrap();
    says("Run `vapor daemon install`.");
    // The person started it in a terminal.
    fs::remove_file(daemon.home.0.join("service-pid")).unwrap();
    says("Stop that `vapord`, then start it again.");
    assert_eq!(daemon.restarts(), 0);
}
