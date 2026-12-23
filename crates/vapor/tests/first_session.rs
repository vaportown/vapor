// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! From an empty home folder to a first session, with the real program in a real terminal. The
//! client, Rex, the browser, and the daemon are stand-ins.

use portable_pty::{Child, CommandBuilder, PtyPair, PtySize, native_pty_system};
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
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_vapor"));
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
            let output = self
                .output
                .recv_timeout(remaining.min(Duration::from_millis(50)));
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
            self.press(&format!("\x1b[<0;{column};{row}M"));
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
        if asked.what.starts_with(&format!("GET {}", wire::FEED)) {
            let mut feed = [asked.answer(200, "")];
            self.send(&mut feed);
            self.feeds.lock().unwrap().extend(feed);
            return;
        }
        if asked.what == format!("POST {}", wire::ACT) {
            let reply = match serde_json::from_slice(&asked.body).unwrap() {
                HomeRequest::Show { from, folder } => {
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
        screen.until(|text| !text.contains("Add a harness"));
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

#[test]
#[should_panic(expected = "Test failed: program exited (Success) with \"vapor ")]
fn an_early_exit_reports_the_final_terminal_text() {
    let (_folder, daemon) = Daemon::start(false);
    let mut window = daemon.open(&["--version"]);
    window.until(|_| false);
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
    let held = home
        .store()
        .hold_account(&id, "OAuth audit".into())
        .unwrap();
    browser.write_all(b"continue\n").unwrap();
    pane.until(|text| {
        text.contains("still on hold") && text.contains("vapor harness unhold claude:ann-example")
    });
    assert!(pane.child.wait().unwrap().success());
    assert_eq!(home.row(&id.0).readiness, held.readiness);
}

#[test]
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
    screen.until(|text| !text.contains("Cmd+J"));
    assert!(fs::read_to_string(settings).unwrap().contains("cmd+j"));
    // The key goes to the group that this prints.
    let mut key = daemon.open(&["rex", "open"]);
    assert!(key.child.wait().unwrap().success());
    key.until(|text| text.trim() == "vapor");
}
