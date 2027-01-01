// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::sample;
use Found::{Asking, NotInstalled, SignedIn, SignedOut};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use vapor_proto::home::{HomeRequest, Refusal};
use vapor_proto::settings::{Quality, Row};

/// Only here so that a broken part fails the test instead of hanging it.
const PATIENCE: Duration = Duration::from_secs(20);
const CONNECTIONS: &str = "In another terminal, run vapor connections add";

/// So wide that no words wrap, except those beside a name.
const WIDE: Cx = Cx {
    width: 400,
    rows: 40,
    focused: true,
    now: 0,
    utc_offset: 0,
    pictures: false,
    room: None,
    tall: false,
    foot: true,
    tiles: false,
    beside: None,
};

fn here(claude: Found, codex: Found, antigravity: Found) -> Here {
    Here {
        rex: Rex::Connected,
        startup: Startup::Automatic,
        login: false,
        clients: vec![
            (Client::Claude, claude),
            (Client::Codex, codex),
            (Client::Antigravity, antigravity),
        ],
    }
}

/// The rows with words. The highlighted one starts with `>`. The words beside a name are in one
/// row with it, however many rows they take.
fn rows(part: &FirstRun, home: &Home) -> Vec<String> {
    rows_in(part, home, &WIDE)
}

fn rows_in(part: &FirstRun, home: &Home, cx: &Cx) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for line in part.lines(home, cx).iter().filter(|line| !is_blank(line)) {
        let mark = if line.marked { "> " } else { "" };
        let words = line.text();
        match rows.last_mut() {
            Some(row) if line.indent > 30 => *row = format!("{row} {words}"),
            _ => rows.push(format!("{mark}{}", words.trim())),
        }
    }
    rows
}

// [settings.first-run]
#[test]
fn it_shows_only_the_next_thing() {
    let new = sample::first_run();
    let shown = |home: &Home, here: Here| rows(&FirstRun::showing(here), home);

    let found = Here {
        startup: Startup::Install,
        ..here(SignedIn, SignedIn, NotInstalled)
    };
    let list = [
        "API or cloud (no subscription)",
        CONNECTIONS,
        "Options · vapor connections --help",
        "Use a subscription login",
        "> Add Claude Code and Codex",
        "Claude Code  signed in  Add",
        "Codex        signed in  Add",
        "Antigravity  not installed  Install",
        "Adding a login starts a small Vapor service that runs while you are logged in to this \
         computer.",
    ];
    assert_eq!(shown(&new, found.clone()), list);
    // The same before the daemon ever answered.
    assert_eq!(shown(&Home::empty(), found.clone()), list);
    // Words that a narrow pane would cut stay away. The button says as much.
    let row = |width, name: &str| {
        let cx = Cx { width, ..WIDE };
        let rows = rows_in(&FirstRun::showing(found.clone()), &new, &cx);
        rows.into_iter().find(|row| row.starts_with(name)).unwrap()
    };
    assert_eq!(row(33, "Codex"), "Codex        signed in  Add");
    assert_eq!(row(33, "Antigravity"), "Antigravity    Install");
    assert_eq!(row(35, "Antigravity"), list[7]);

    let button = |here| shown(&new, here).swap_remove(4);
    let all = "> Add Claude Code, Codex, and Antigravity";
    assert_eq!(button(here(SignedIn, SignedIn, SignedIn)), all);
    let one = here(SignedOut, SignedIn, SignedOut);
    assert_eq!(button(one), "> Add Codex");
    let nobody = here(NotInstalled, SignedOut, SignedOut);
    assert_eq!(button(nobody), "> Sign in to Codex");
    let nothing = here(NotInstalled, NotInstalled, NotInstalled);
    assert_eq!(button(nothing), "> Claude Code  not installed  Install");
    let asking = shown(&new, here(Asking, SignedOut, NotInstalled));
    let looking = ["Looking for your sign-ins…", "Claude Code"];
    assert_eq!(asking[4..6], looking);
    assert_eq!(asking[6], "> Codex        not signed in  Sign in");

    // Rex comes first, whoever noticed that it is missing.
    let steps = |home: &Home, here| {
        let rows = shown(home, here);
        (rows.len(), rows.last().cloned().unwrap_or_default())
    };
    let without = |rex| Home { rex, ..new.clone() };
    let get = (4, "> Get Rex".to_owned());
    assert_eq!(steps(&without(Rex::NotInstalled), found.clone()), get);
    let mut missing = found.clone();
    missing.rex = Rex::NotInstalled;
    assert_eq!(steps(&without(Rex::Connecting), missing), get);
    // Vapor sees by itself when these are done.
    for (rex, then) in [
        (Rex::NotRunning, "Open Rex, and run `vapor` in it."),
        (Rex::TooOld, "Update Rex, and open it again."),
    ] {
        assert_eq!(steps(&without(rex), found.clone()), (3, then.to_owned()));
    }

    // With a login, only the service can be missing.
    let quiet = sample::quiet();
    let install = (2, "> Install the service".to_owned());
    assert_eq!(steps(&quiet, found.clone()), install);
    let mut done = found;
    done.startup = Startup::Automatic;
    assert_eq!(steps(&quiet, done.clone()), (0, String::new()));
    // A login that is there already, while the daemon doesn't run.
    done.login = true;
    assert_eq!(steps(&Home::empty(), done), (0, String::new()));
}

// [settings.first-run] [screen.widths] [prompt.choice]
#[test]
fn a_fresh_screen_keeps_the_sign_in_action_and_api_setup_command_in_view() {
    for width in [24, 27, 37, 40, 60, 80] {
        let cx = Cx {
            width,
            rows: 16,
            ..WIDE
        };
        let mut part = FirstRun::showing(here(SignedOut, SignedOut, NotInstalled));
        let home = sample::first_run();
        let lines = part.lines(&home, &cx);
        let visible = &lines[..lines.len().min(usize::from(cx.rows))];
        assert!(
            visible
                .iter()
                .any(|line| line.marked && line.text().contains("Sign in to Claude Code"))
        );
        for command in ["vapor connections add", "vapor connections --help"] {
            assert!(visible.iter().any(|line| line.text().contains(command)));
        }
        assert!(
            visible
                .iter()
                .all(|line| line.text().width() <= usize::from(width))
        );
        let configured = sample::connections();
        part.changed(&configured, &cx);
        assert!(part.lines(&configured, &cx).is_empty());
    }
}

#[test]
fn arrows_leave_at_the_ends_and_a_tap_presses_a_row() {
    let home = sample::first_run();
    let stage = Stage::new(home.clone(), here(SignedIn, SignedIn, NotInstalled));
    let Stage { mut part, .. } = stage;
    let mut press = |code| {
        let did = part.key(Key::plain(code), &home, &WIDE);
        let marked = rows(&part, &home)
            .iter()
            .position(|row| row.starts_with('>'));
        (did, marked.unwrap())
    };
    assert_eq!(press(Code::Up), (Did::Pass, 4));
    assert_eq!(press(Code::Char('x')), (Did::Pass, 4));
    assert_eq!(press(Code::Down), (Did::Done, 5));
    assert_eq!(press(Code::Right), (Did::Done, 6));
    assert_eq!(press(Code::Down), (Did::Done, 7));
    assert_eq!(press(Code::Down), (Did::Pass, 7));
    assert_eq!(press(Code::Up), (Did::Done, 6));

    let codex = part.lines(&home, &WIDE);
    let codex = codex.iter().find(|line| line.key == "Codex").unwrap();
    part.tap(codex.tap.as_ref().unwrap(), &home, &WIDE);
    assert_eq!(stage.calls.recv_timeout(PATIENCE).unwrap(), "add Codex");
}

#[test]
fn on_a_phone_everything_to_press_has_space_under_it() {
    let narrow = Cx { width: 27, ..WIDE };
    let taps = |line: &Line| {
        let pills = line.left.iter().filter_map(|piece| match piece {
            Piece::Text { tap, .. } => tap.as_ref(),
            _ => None,
        });
        let mut taps: Vec<_> = line.tap.iter().chain(pills).cloned().collect();
        taps.dedup();
        taps
    };
    for (home, part_fn, things) in [
        // The button adds Claude Code, and so does the first row.
        (
            sample::first_run(),
            FirstRun::without_key as fn(Here) -> FirstRun,
            3,
        ),
        // Two qualities, the switches, and the button.
        (
            sample::defaults(),
            FirstRun::without_key,
            Setting::FIRST_RUN.len() + 3,
        ),
        (sample::quiet(), FirstRun::without_key, 2),
        (sample::quiet(), FirstRun::without_remote_control, 2),
        (
            sample::quiet(),
            |here| {
                let part = FirstRun::without_remote_control(here);
                lock(&part.local).can_guide = true;
                part
            },
            3,
        ),
    ] {
        let mut part = part_fn(here(SignedIn, SignedOut, NotInstalled));
        part.changed(&home, &narrow);
        let lines = part.lines(&home, &narrow);
        let mut to_press: Vec<_> = lines.iter().map(taps).collect();
        for (n, line) in lines.iter().enumerate() {
            assert!(to_press[n].len() < 2, "{line:?}");
            // Each row of an item does the same.
            let next = lines.get(n + 1).filter(|_| to_press[n] != to_press[n + 1]);
            let space = next.is_none_or(is_blank);
            assert!(to_press[n].is_empty() || space, "{line:?}");
        }
        to_press.retain(|taps| !taps.is_empty());
        to_press.dedup();
        assert_eq!(to_press.len(), things);
    }
}

// [screen.foot]
#[test]
fn the_first_login_points_to_individual_choices_and_help() {
    let home = sample::first_run();
    let mut part = FirstRun::showing(here(SignedIn, SignedIn, NotInstalled));
    for width in [30, 40, 80] {
        let words = foot(&part, &home, width);
        assert!(
            words.contains("↑↓") && words.contains("? keys") && words.ends_with("add"),
            "{words}"
        );
    }
    assert_eq!(
        part.tap(&Tap("help".into()), &home, &WIDE),
        Did::And(Then::Keys)
    );
    assert_eq!(part.key(Key::plain(Code::Down), &home, &WIDE), Did::Done);
    assert!(foot(&part, &home, 40).ends_with("add"));
}

#[test]
fn tab_goes_around_and_leaves_a_single_button_to_the_prompt() {
    let home = sample::first_run();
    let mut part = FirstRun::showing(here(SignedIn, SignedOut, NotInstalled));
    let mut press = |shift| {
        let key = Key {
            shift,
            ..Key::plain(Code::Tab)
        };
        assert_eq!(part.key(key, &home, &WIDE), Did::Done);
        let rows = rows(&part, &home);
        rows.iter().position(|row| row.starts_with('>')).unwrap()
    };
    assert_eq!([(); 5].map(|()| press(false)), [5, 6, 7, 4, 5]);
    assert_eq!([(); 3].map(|()| press(true)), [4, 7, 6]);

    let without_service = Here {
        startup: Startup::Install,
        ..here(SignedIn, SignedOut, NotInstalled)
    };
    let mut part = FirstRun::showing(without_service);
    let did = part.key(Key::plain(Code::Tab), &sample::quiet(), &WIDE);
    assert_eq!(did, Did::Pass);
}

/// A computer that does what a test says. Each call waits for its answer, and so does each
/// look after the first.
#[derive(Debug)]
struct Fake {
    here: Mutex<Here>,
    calls: Mutex<Sender<String>>,
    answers: Mutex<Receiver<Result<(), String>>>,
    pauses: Mutex<Sender<Sender<()>>>,
    lacks_key: AtomicBool,
    remote_control: Mutex<Option<bool>>,
    /// When set, `remote_control()` blocks on `call("remote control")` before reading the state.
    gate_remote: AtomicBool,
    /// Counts finished `look()` calls so tests can wait for a cancelled thread to exit.
    looks_done: AtomicUsize,
    /// Whether this fake computer supports showing the floating guide.
    can_guide: AtomicBool,
    /// Error to return from `open_guide`, if any.
    guide_error: Mutex<Option<String>>,
    /// Counts `remote_control()` calls for focus-return and debounce assertions.
    remote_checks: AtomicUsize,
}

impl Fake {
    fn call(&self, what: String) -> Result<(), String> {
        let _ = self.calls.lock().unwrap().send(what);
        let answer = self.answers.lock().unwrap().recv_timeout(PATIENCE);
        // The test may have ended.
        answer.unwrap_or_else(|gone| Err(gone.to_string()))
    }
}

impl Computer for Fake {
    fn look(&self, report: &mut dyn FnMut(Here) -> bool) {
        loop {
            let here = self.here.lock().unwrap().clone();
            if !report(here) {
                self.looks_done.fetch_add(1, SeqCst);
                return;
            }
            let (end, ended) = channel();
            let _ = self.pauses.lock().unwrap().send(end);
            // The test has no more use for this look.
            if ended.recv().is_err() {
                return;
            }
        }
    }

    fn add(&self, clients: &[Client]) -> Result<(), String> {
        self.call(format!("add {}", names(clients)))
    }

    fn sign_in(&self, client: Client) -> Result<(), String> {
        self.call(format!("sign in to {}", client.product_name()))
    }

    fn show_page(&self, program: Program) -> Result<(), String> {
        self.call(format!("page of {program:?}"))
    }

    fn lacks_key(&self) -> bool {
        self.lacks_key.load(SeqCst)
    }

    fn add_key(&self) -> Result<(), String> {
        self.call("add the key".into())?;
        self.lacks_key.store(false, SeqCst);
        Ok(())
    }

    fn remote_control(&self) -> Option<bool> {
        self.remote_checks.fetch_add(1, SeqCst);
        if self.gate_remote.load(SeqCst) {
            let _ = self.call("remote control".into());
        }
        *self.remote_control.lock().unwrap()
    }

    fn can_guide(&self) -> bool {
        self.can_guide.load(SeqCst)
    }

    fn open_guide(&self, topic: GuideTopic) -> Result<Option<guide::Handle>, String> {
        let _ = self
            .calls
            .lock()
            .unwrap()
            .send(format!("guide {}", topic.id()));
        if let Some(err) = self.guide_error.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(None)
    }
}

struct Stage {
    part: FirstRun,
    home: Home,
    computer: Arc<Fake>,
    calls: Receiver<String>,
    answers: Sender<Result<(), String>>,
    woken: Receiver<()>,
    pauses: Receiver<Sender<()>>,
    /// Ends the pause after the last look.
    pause: Option<Sender<()>>,
}

impl Stage {
    fn new(home: Home, here: Here) -> Self {
        Self::in_rex(home, here, false)
    }

    fn in_rex(home: Home, here: Here, lacks_key: bool) -> Self {
        Self::in_rex_with(home, here, lacks_key, None)
    }

    fn in_rex_with(home: Home, here: Here, lacks_key: bool, remote_control: Option<bool>) -> Self {
        let ((call, calls), (answers, answer), (wake, woken)) = (channel(), channel(), channel());
        let (rest, pauses) = channel();
        let computer = Arc::new(Fake {
            here: Mutex::new(here),
            calls: Mutex::new(call),
            answers: Mutex::new(answer),
            pauses: Mutex::new(rest),
            lacks_key: lacks_key.into(),
            remote_control: Mutex::new(remote_control),
            gate_remote: false.into(),
            looks_done: 0.into(),
            can_guide: false.into(),
            guide_error: Mutex::new(None),
            remote_checks: 0.into(),
        });
        let part = FirstRun::new(computer.clone(), move || {
            let _ = wake.send(());
        });
        let mut stage = Self {
            part,
            home,
            computer,
            calls,
            answers,
            woken,
            pauses,
            pause: None,
        };
        stage.wait();
        stage
    }

    /// Waits for a single background wake notification.
    fn wake(&self) {
        self.woken.recv_timeout(PATIENCE).expect("nobody woke");
    }

    /// Waits until a look has reported. The last one is followed by a question to Rex.
    fn wait(&mut self) {
        let woken = || self.woken.recv_timeout(PATIENCE).expect("nobody looked");
        woken();
        let ready = self.computer.here.lock().unwrap().is_ready();
        self.pause = (!ready).then(|| self.pauses.recv_timeout(PATIENCE).unwrap());
        if ready {
            woken();
        }
    }

    /// The pause is over, and nobody pressed anything.
    fn later(&mut self) {
        self.pause.take().unwrap().send(()).unwrap();
        self.wait();
    }

    fn finds(&self, here: Here) {
        *self.computer.here.lock().unwrap() = here;
    }

    fn enter(&mut self) {
        let did = self.part.key(Key::plain(Code::Enter), &self.home, &WIDE);
        assert_eq!(did, Did::Done);
    }

    /// Presses Enter, answers the call, and returns what was called.
    fn does(&mut self, answer: Result<(), &str>) -> String {
        self.enter();
        self.answers.send(answer.map_err(str::to_owned)).unwrap();
        self.wait();
        self.calls.recv_timeout(PATIENCE).unwrap()
    }

    fn row(&self, at: usize) -> String {
        rows(&self.part, &self.home).swap_remove(at)
    }

    fn last(&self) -> String {
        rows(&self.part, &self.home).pop().unwrap()
    }
}

#[test]
fn a_manual_daemon_needs_no_install_and_explains_the_next_restart_once() {
    let mut found = here(SignedIn, NotInstalled, NotInstalled);
    found.startup = Startup::Install;
    let mut stage = Stage::new(sample::first_run(), found.clone());
    stage.does(Err("Start the daemon in another pane."));
    found.startup = Startup::Manual;
    found.login = true;
    assert!(found.is_ready());
    stage.finds(found);
    assert_eq!(stage.does(Ok(())), "add Claude Code");
    // The list of what Vapor does by itself has the page to itself.
    stage.home = sample::defaults();
    stage.part.changed(&stage.home, &WIDE);
    assert_eq!(rows(&stage.part, &stage.home).last().unwrap(), KEEPS);
    stage.home = sample::quiet();
    stage.part.changed(&stage.home, &WIDE);
    assert_eq!(
        rows(&stage.part, &stage.home),
        ["> After you restart this computer, start Vapor's daemon again."]
    );
    stage.part.leave();
    stage.part.enter(From::Above, &stage.home, &WIDE);
    assert!(rows(&stage.part, &stage.home).is_empty());
}

#[test]
fn a_button_says_that_it_works_and_then_what_came_of_it() {
    let found = here(SignedIn, NotInstalled, NotInstalled);
    let mut stage = Stage::new(sample::first_run(), found.clone());
    assert_eq!(stage.row(4), "> Add Claude Code");
    stage.enter();
    assert_eq!(stage.row(4), "> Adding Claude Code…");
    // A second press does nothing while the first one works.
    stage.enter();
    let failed = Err("The service didn't start.".to_owned());
    stage.answers.send(failed).unwrap();
    stage.wait();
    assert_eq!(stage.row(4), "> Add Claude Code");
    assert_eq!(stage.last(), "The service didn't start.");

    stage.finds(Here {
        login: true,
        ..found
    });
    stage.does(Ok(()));
    // The login is there, so the list is gone before the daemon says anything.
    assert!(rows(&stage.part, &stage.home).is_empty());
    assert_eq!(stage.calls.try_iter().count(), 1, "one call for each try");
}

#[test]
fn signing_in_and_installing_say_what_to_do_next() {
    let nothing = here(NotInstalled, NotInstalled, NotInstalled);
    let mut stage = Stage::new(sample::first_run(), nothing);
    assert_eq!(stage.does(Ok(())), "page of Client(Claude)");
    let next = "Install Claude Code as its page says, then come back here.";
    assert_eq!(stage.last(), next);

    stage.finds(here(SignedOut, NotInstalled, NotInstalled));
    stage.later();
    assert_eq!(stage.row(4), "> Sign in to Claude Code");
    assert_eq!(stage.does(Ok(())), "sign in to Claude Code");
    let next = "Sign in to Claude Code in the pane that opened.";
    assert_eq!(stage.last(), next);
    // The client is slow to answer. It is what it was before.
    stage.finds(here(Asking, NotInstalled, NotInstalled));
    stage.part.enter(From::Above, &stage.home, &WIDE);
    stage.wait();
    assert_eq!(stage.row(4), "> Sign in to Claude Code");
    assert_eq!(stage.last(), next);

    // The daemon has the login, and the next question is about something else.
    let home = sample::defaults();
    stage.part.changed(&home, &WIDE);
    assert_eq!(rows(&stage.part, &home).last().unwrap(), KEEPS);
}

#[test]
fn the_list_follows_what_the_person_does_elsewhere() {
    let nothing = here(NotInstalled, NotInstalled, NotInstalled);
    let mut stage = Stage::new(sample::first_run(), nothing);
    stage.part.key(Key::plain(Code::Down), &stage.home, &WIDE);
    let failed = "Open https://example.com in your browser.";
    assert_eq!(stage.does(Err(failed)), "page of Client(Codex)");
    // The words stay for as long as they are true.
    stage.later();
    assert_eq!(stage.last(), failed);

    // A button comes above the highlighted row, and the row keeps the highlight.
    stage.finds(here(NotInstalled, SignedOut, NotInstalled));
    stage.later();
    let list = [
        "API or cloud (no subscription)",
        CONNECTIONS,
        "Options · vapor connections --help",
        "Use a subscription login",
        "Sign in to Codex",
        "Claude Code  not installed  Install",
        "> Codex        not signed in  Sign in",
        "Antigravity  not installed  Install",
    ];
    assert_eq!(rows(&stage.part, &stage.home), list);
    stage.finds(here(NotInstalled, SignedIn, NotInstalled));
    stage.later();
    assert_eq!(stage.row(6), "> Codex        signed in  Add");
}

#[test]
fn it_looks_again_when_the_last_login_is_gone() {
    let with_login = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    let mut stage = Stage::new(sample::quiet(), with_login);
    stage.part.changed(&stage.home, &WIDE);
    stage.finds(here(SignedOut, NotInstalled, NotInstalled));
    stage.home = sample::first_run();
    stage.part.changed(&stage.home, &WIDE);
    stage.wait();
    assert_eq!(stage.row(4), "> Sign in to Claude Code");
}

#[test]
fn rex_gets_a_key_after_a_yes_and_a_no_is_kept() {
    let ready = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    let mut stage = Stage::in_rex(sample::defaults(), ready.clone(), true);
    stage.part.changed(&stage.home, &WIDE);
    // One question after the other, and none before the daemon says what is set up.
    assert_eq!(stage.last(), KEEPS);
    assert!(rows(&stage.part, &Home::empty()).is_empty());
    stage.home = sample::quiet();
    stage.part.changed(&stage.home, &WIDE);
    assert!(stage.row(0).contains("Cmd+J") && stage.row(1).contains("Option+Cmd+["));
    assert_eq!(stage.last(), "> Add the key    No");

    let failed = "Rex refused: the file has an error.";
    assert_eq!(stage.does(Err(failed)), "add the key");
    assert_eq!(stage.last(), failed);
    stage.enter();
    assert_eq!(stage.last(), "> Adding the key…    No");
    stage.answers.send(Ok(())).unwrap();
    stage.wait();
    assert_eq!(stage.calls.recv_timeout(PATIENCE).unwrap(), "add the key");
    assert_eq!(rows(&stage.part, &stage.home), ["> Cmd+J opens Vapor."]);
    assert_eq!(stage.part.save(), serde_json::Value::Null);
    stage.part.leave();
    assert!(rows(&stage.part, &stage.home).is_empty());
    let already_set = Stage::in_rex(sample::quiet(), ready.clone(), false);
    assert!(rows(&already_set.part, &already_set.home).is_empty());

    let home = sample::quiet();
    let mut part = FirstRun::without_key(ready.clone());
    assert_eq!(part.save(), serde_json::Value::Null);
    for code in [Code::Right, Code::Enter] {
        assert_eq!(part.key(Key::plain(code), &home, &WIDE), Did::Done);
    }
    assert!(rows(&part, &home).is_empty());
    let mut next = FirstRun::without_key(ready);
    assert_eq!(rows(&next, &home).len(), 4);
    assert!(rows(&next, &home)[2].contains("[⌘J]"));
    next.restore(part.save());
    assert!(rows(&next, &home).is_empty());
}

#[test]
fn second_look_the_words_about_lines_to_remove_by_hand_stay_on_the_screen() {
    let ready = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    let mut stage = Stage::in_rex(sample::quiet(), ready, true);
    // The lines stayed in the file, so the computer finds a key there.
    stage.computer.lacks_key.store(false, SeqCst);
    let why = "Rex refused: line 1. In init.lua, remove only Vapor's lines.";
    assert_eq!(stage.does(Err(why)), "add the key");
    let shown = rows(&stage.part, &stage.home);
    assert!(shown.iter().any(|row| row.contains(why)), "{shown:?}");
    for width in [40, 60, 80] {
        let lines = stage.part.lines(&stage.home, &Cx { width, ..WIDE });
        let words = lines.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        assert_eq!(words, why);
    }
    stage.part.leave();
    assert!(rows(&stage.part, &stage.home).is_empty());
}

#[test]
fn a_rex_without_remote_control_asks_once_and_rechecks_until_enabled() {
    let ready = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    // When both key and Remote Control are missing, key comes first and Remote Control follows.
    let mut stage = Stage::in_rex_with(sample::quiet(), ready.clone(), true, Some(false));
    assert!(stage.row(0).contains("Cmd+J"));
    assert_eq!(stage.does(Ok(())), "add the key");
    assert_eq!(stage.row(0), "Cmd+J opens Vapor.");
    assert!(stage.row(1).contains("Turn on Remote Control in Rex"));
    assert!(stage.row(2).contains("separate Rex groups"));
    assert!(stage.row(3).contains("[⌘,]"));
    assert!(stage.row(3).contains("Settings > General"));
    assert!(stage.row(3).contains("[─●]"));
    assert_eq!(stage.last(), "> Check again    Not now");

    // Fits at 27, 40, 60, and 80 columns without cutting the instructions or buttons.
    for width in [27, 40, 60, 80] {
        let rendered = rows_in(&stage.part, &stage.home, &Cx { width, ..WIDE }).join(" ");
        assert!(
            rendered.contains("Settings > General"),
            "width {width}: {rendered}"
        );
        assert!(
            rendered.contains("Remote Control"),
            "width {width}: {rendered}"
        );
        assert!(rendered.contains("[─●]"), "width {width}: {rendered}");
        assert!(
            rendered.contains("Check again"),
            "width {width}: {rendered}"
        );
        assert!(rendered.contains("Not now"), "width {width}: {rendered}");
    }

    // Pressing Check again while Remote Control is still off tells the person what to do.
    stage.enter();
    stage.wait();
    assert!(stage.last().contains("Remote Control is still off in Rex."));
    assert!(stage.last().contains("Settings > General."));

    // A silent or timed-out Rex check (None) never falsely confirms Remote Control is on.
    *stage.computer.remote_control.lock().unwrap() = None;
    stage.enter();
    stage.wait();
    assert_eq!(stage.last(), "Rex didn't answer. Try again.");
    assert!(
        rows(&stage.part, &stage.home)
            .iter()
            .any(|row| row.contains("Check again"))
    );

    // Once Remote Control is enabled in Rex, Check again confirms and clears on leave.
    *stage.computer.remote_control.lock().unwrap() = Some(true);
    stage.enter();
    stage.wait();
    assert_eq!(
        rows(&stage.part, &stage.home),
        ["> Vapor can switch to sessions you open in Rex."]
    );
    assert_eq!(stage.part.save(), serde_json::Value::Null);
    stage.part.leave();
    assert!(rows(&stage.part, &stage.home).is_empty());

    // Pressing Not now while Check again is in flight cancels the stale result so no error
    // resurfaces after dismissal.
    let mut in_flight = Stage::in_rex_with(sample::quiet(), ready.clone(), false, Some(false));
    let before_looks = in_flight.computer.looks_done.load(SeqCst);
    in_flight.computer.gate_remote.store(true, SeqCst);
    in_flight.enter();
    assert_eq!(
        in_flight.calls.recv_timeout(PATIENCE).unwrap(),
        "remote control"
    );
    assert_eq!(in_flight.last(), "> Checking…    Not now");
    for code in [Code::Right, Code::Enter] {
        assert_eq!(
            in_flight.part.key(Key::plain(code), &in_flight.home, &WIDE),
            Did::Done
        );
    }
    assert!(rows(&in_flight.part, &in_flight.home).is_empty());
    in_flight.answers.send(Ok(())).unwrap();
    let deadline = std::time::Instant::now() + PATIENCE;
    while in_flight.computer.looks_done.load(SeqCst) == before_looks {
        assert!(
            std::time::Instant::now() < deadline,
            "cancelled look never finished"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rows(&in_flight.part, &in_flight.home).is_empty());

    // Dismissing Key with No resets the highlight to Check again instead of pre-selecting Not now.
    let home = sample::quiet();
    let mut both = FirstRun::without_key(ready.clone());
    lock(&both.local).lacks_remote_control = true;
    for code in [Code::Right, Code::Enter] {
        assert_eq!(both.key(Key::plain(code), &home, &WIDE), Did::Done);
    }
    assert_eq!(
        rows(&both, &home).last().unwrap(),
        "> Check again    Not now"
    );
    assert!(
        foot(&both, &home, 80).contains("check again"),
        "{}",
        foot(&both, &home, 80)
    );
    // Moving right and pressing Enter then dismisses Remote Control and saves both flags.
    for code in [Code::Right, Code::Enter] {
        assert_eq!(both.key(Key::plain(code), &home, &WIDE), Did::Done);
    }
    assert!(rows(&both, &home).is_empty());
    assert_eq!(
        both.save(),
        json!({"no_key": true, "no_remote_control": true})
    );

    // Pressing Not now alone saves only no_remote_control and restores across restarts.
    let mut part = FirstRun::without_remote_control(ready.clone());
    assert_eq!(part.save(), serde_json::Value::Null);
    for code in [Code::Right, Code::Enter] {
        assert_eq!(part.key(Key::plain(code), &home, &WIDE), Did::Done);
    }
    assert!(rows(&part, &home).is_empty());
    let saved = part.save();
    assert_eq!(saved, json!({"no_remote_control": true}));

    let mut next = FirstRun::without_remote_control(ready);
    assert_eq!(rows(&next, &home).len(), 4);
    next.restore(saved);
    assert!(rows(&next, &home).is_empty());
}

#[test]
fn returning_focus_silently_rechecks_remote_control_with_debounce() {
    let ready = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    let mut stage = Stage::in_rex_with(sample::quiet(), ready, false, Some(false));
    let before = stage.computer.remote_checks.load(SeqCst);

    // Leaving focus does not check.
    stage
        .part
        .focus(false, &stage.home, &Cx { now: 10, ..WIDE });
    assert_eq!(stage.computer.remote_checks.load(SeqCst), before);

    // Returning focus while Remote Control is still off checks silently without flashing an error.
    stage.part.focus(true, &stage.home, &Cx { now: 10, ..WIDE });
    let deadline = std::time::Instant::now() + PATIENCE;
    while stage.computer.remote_checks.load(SeqCst) == before {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !rows(&stage.part, &stage.home)
            .iter()
            .any(|row| row.contains("still off")),
        "focus return should stay quiet while still off"
    );

    // A second focus event within the cooldown window is debounced.
    let after_first = stage.computer.remote_checks.load(SeqCst);
    stage.part.focus(true, &stage.home, &Cx { now: 11, ..WIDE });
    assert_eq!(stage.computer.remote_checks.load(SeqCst), after_first);

    // Once Remote Control turns on, returning focus after the cooldown clears the step automatically.
    *stage.computer.remote_control.lock().unwrap() = Some(true);
    stage.part.focus(true, &stage.home, &Cx { now: 12, ..WIDE });
    stage.wake();
    assert_eq!(
        rows(&stage.part, &stage.home),
        ["> Vapor can switch to sessions you open in Rex."]
    );
}

#[test]
fn show_guide_button_appears_when_supported_and_launches_the_floating_guide() {
    let ready = Here {
        login: true,
        ..here(Asking, Asking, Asking)
    };
    let ((call, calls), (answers, answer), (wake, woken)) = (channel(), channel(), channel());
    let (rest, pauses) = channel();
    let computer = Arc::new(Fake {
        here: Mutex::new(ready),
        calls: Mutex::new(call),
        answers: Mutex::new(answer),
        pauses: Mutex::new(rest),
        lacks_key: false.into(),
        remote_control: Mutex::new(Some(false)),
        gate_remote: false.into(),
        looks_done: 0.into(),
        can_guide: true.into(),
        guide_error: Mutex::new(None),
        remote_checks: 0.into(),
    });
    let part = FirstRun::new(computer.clone(), move || {
        let _ = wake.send(());
    });
    let mut stage = Stage {
        part,
        home: sample::quiet(),
        computer,
        calls,
        answers,
        woken,
        pauses,
        pause: None,
    };
    stage.wait();

    assert_eq!(stage.last(), "> Show guide    Check again    Not now");
    assert!(foot(&stage.part, &stage.home, 80).contains("show floating guide"));

    // Narrow 27-col phones stack all three buttons with space under each.
    let narrow = Cx { width: 27, ..WIDE };
    let narrow_rows = rows_in(&stage.part, &stage.home, &narrow);
    assert!(narrow_rows.iter().any(|r| r.contains("Show guide")));
    assert!(narrow_rows.iter().any(|r| r.contains("Check again")));
    assert!(narrow_rows.iter().any(|r| r.contains("Not now")));

    // Pressing Enter on Show guide launches the rex-remote-control guide.
    stage.enter();
    assert_eq!(
        stage.calls.recv_timeout(PATIENCE).unwrap(),
        "guide rex-remote-control"
    );
    stage.wake();
    assert!(stage.last().contains("Floating guide opened beside Rex."));

    // Pressing Check again while the guide is open does not invalidate the guide generation.
    let guide_gen_before = lock(&stage.part.local).guide_gen;
    assert_eq!(
        stage.part.key(Key::plain(Code::Right), &stage.home, &WIDE),
        Did::Done
    );
    stage.enter();
    stage.wait();
    assert_eq!(lock(&stage.part.local).guide_gen, guide_gen_before);
    assert_eq!(
        stage.part.key(Key::plain(Code::Left), &stage.home, &WIDE),
        Did::Done
    );

    // If launching the guide fails, the error is shown and Check again / Not now still work.
    *stage.computer.guide_error.lock().unwrap() = Some("Guide unavailable.".into());
    stage.enter();
    assert_eq!(
        stage.calls.recv_timeout(PATIENCE).unwrap(),
        "guide rex-remote-control"
    );
    stage.wake();
    assert_eq!(stage.last(), "Guide unavailable.");
}

/// The last row of the list, with the highlight.
const KEEPS: &str = "> Keep these";

/// Somebody who has a login and nothing else to do.
fn asked(home: &Home) -> FirstRun {
    let here = Here {
        login: true,
        ..here(SignedIn, SignedIn, SignedIn)
    };
    let mut part = FirstRun::showing(here);
    part.changed(home, &WIDE);
    part
}

fn press(part: &mut FirstRun, home: &Home, codes: &[Code]) -> Did {
    let mut did = Did::Done;
    for code in codes {
        did = part.key(Key::plain(*code), home, &WIDE);
    }
    did
}

/// What the last row of the screen says.
fn foot(part: &FirstRun, home: &Home, width: u16) -> String {
    let foot = part.foot(home, &Cx { width, ..WIDE });
    crate::settings::tests::foot(foot, width)
}

/// The names in the list. In this pane, the sentences stand in rows of their own.
fn listed(part: &FirstRun, home: &Home) -> Vec<String> {
    crate::settings::tests::listed(&part.lines(home, &Cx { width: 60, ..WIDE }))
}

fn row(home: &mut Home, setting: Setting) -> &mut Row {
    let mut rows = home.settings.rows.iter_mut();
    rows.find(|row| row.setting == setting).unwrap()
}

/// Keeps the list with these off, and with this quality if the person chose one.
fn keeps(quality: Option<Quality>, off: &[Setting]) -> Did {
    let to = Setting::FIRST_RUN.map(|setting| {
        let on = !off.contains(&setting) && setting != Setting::QuestionHints;
        if on && setting == Setting::SummarizeSessions {
            (Setting::SummarizeWithClaudeCodexAntigravity, true)
        } else {
            (setting, on)
        }
    });
    Did::And(Then::Ask(HomeRequest::Set {
        to: to.into(),
        quality,
        local_model: None,
        confirm: true,
    }))
}

// [settings.first-run]
#[test]
fn the_list_says_everything_and_one_enter_keeps_it() {
    let home = sample::defaults();
    let mut part = asked(&home);
    assert!(part.open());
    let row = |setting: Setting| {
        let says = match setting {
            Setting::ClaimResets => "Free ones only, never paid ones.",
            Setting::ApprovePermissions | Setting::MissionScaling => setting.says(),
            Setting::ContinueTurns => "After errors, limits, or missed work.",
            Setting::SwitchLogins => "The conversation can go to any client.",
            Setting::Shepherd => {
                "Checks health and GitHub PRs every 2h. Removes merged worktrees after 7 days."
            }
            Setting::QuestionHints => {
                return format!(
                    "[ ] {:<31}Send question lines to local Ollama.",
                    setting.label()
                );
            }
            _ => Setting::SummarizeWithClaudeCodexAntigravity.says(),
        };
        format!("[✓] {:<31}{says}", setting.label())
    };
    let mut all = vec![
        "Preview build caches in a Git checkout".to_owned(),
        "vapor shepherd reclaim --dry-run".to_owned(),
        "Default effort for new sessions    Best uses up your limits sooner.".to_owned(),
        "(•) Best                           Opus max, Astra persistent, Neon xhigh.".to_owned(),
        "( ) Balanced                       Opus, Astra, and Neon at medium.".to_owned(),
        "Vapor does these without asking.".to_owned(),
    ];
    all.extend(Setting::FIRST_RUN.map(row));
    all.push(KEEPS.to_owned());
    assert_eq!(rows(&part, &home), all);
    // The name of the page and its keys stand above and below that.
    let heading = |width| {
        let head = part.head(&home, &Cx { width, ..WIDE }).unwrap();
        let words = Foot {
            left: vec![Token::new(Tone::Name, head.name)],
            right: head.right,
        };
        crate::settings::tests::foot(words, width)
    };
    assert_eq!(heading(76), "Vapor defaults  Esc later");
    assert_eq!(heading(37), "Vapor defaults  Esc later");
    for (width, says) in [
        (
            76,
            "Change them here, or later in Settings.  Enter keep these",
        ),
        (50, "Change them here, or later in Settings.  ↵ keep"),
        (37, "Change them later in Settings.  ↵ keep"),
        (27, "↵ keep"),
    ] {
        assert_eq!(foot(&part, &home, width), says);
    }
    // Nobody chose the quality, so a default that the person saved goes on.
    let keep = keeps(None, &[]);
    assert_eq!(press(&mut part, &home, &[Code::Enter]), keep);

    // Nothing changes while the daemon saves it, and nothing moves.
    let codes = [Code::Enter, Code::Up, Code::Enter, Code::Down];
    assert_eq!(press(&mut part, &home, &codes), Did::Done);
    *all.last_mut().unwrap() = "> Saving…".to_owned();
    assert_eq!(rows(&part, &home), all);
    // Its answer comes before its state, which can still be about something else.
    part.reply(HomeReply::Done, &home, &WIDE);
    part.changed(&home, &WIDE);
    assert!(!part.open() && rows(&part, &home).is_empty());
    let home = sample::quiet();
    part.changed(&home, &WIDE);
    assert!(!part.open() && rows(&part, &home).is_empty());
}

// [missions.reserve] [settings.first-run] [screen.widths]
#[test]
fn spare_quota_is_visible_and_can_be_refused_before_setup_saves() {
    let home = sample::defaults();
    let tap = Tap(Setting::MissionScaling.name().into());
    for width in 24..=100 {
        let mut part = asked(&home);
        let cx = Cx {
            width,
            rows: 19,
            ..WIDE
        };
        let lines = part.lines(&home, &cx);
        let names = |tap: &Tap| {
            lines
                .iter()
                .filter(|line| line.tap.as_ref() == Some(tap))
                .map(|line| {
                    assert!(
                        usize::from(line.indent) + line.text().width() <= usize::from(width),
                        "{line:?}"
                    );
                    line.text()
                })
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(names(&tap).contains("Use spare weekly quota"), "{width}");
        let local = Tap(Setting::QuestionHints.name().into());
        assert!(names(&local).contains("local Ollama"), "{width}");
        assert_eq!(part.tap(&tap, &home, &cx), Did::Done);
        assert!(part.open());
        assert_eq!(
            part.tap(&Tap("Keep".into()), &home, &cx),
            keeps(None, &[Setting::MissionScaling])
        );
    }
}

// [settings.first-run]
#[test]
fn the_list_comes_after_the_login_and_before_the_key() {
    let mut rex = sample::defaults();
    rex.rex = Rex::NotInstalled;
    let install = Here {
        startup: Startup::Install,
        ..here(SignedIn, SignedIn, SignedIn)
    };
    let here = here(SignedIn, SignedIn, SignedIn);
    let defaults = sample::defaults();
    for (home, here, last) in [
        (&rex, &here, "> Get Rex"),
        (&sample::first_run(), &here, "Antigravity  signed in  Add"),
        (&defaults, &install, "> Install the service"),
        (&defaults, &here, KEEPS),
        (&sample::quiet(), &here, "> Add the key    No"),
    ] {
        let mut part = FirstRun::without_key(here.clone());
        part.changed(home, &WIDE);
        assert_eq!(rows(&part, home).last().unwrap(), last);
        assert_eq!(part.open(), last == KEEPS);
    }
    // Nobody is asked because of what an earlier screen has saved, or by an earlier daemon.
    let part = FirstRun::showing(here.clone());
    assert!(rows(&part, &defaults).is_empty() && !part.open());
    let mut earlier = defaults.clone();
    earlier.settings.rows.clear();
    assert!(rows(&asked(&earlier), &earlier).is_empty());
}

// [settings.first-run]
#[test]
fn a_choice_waits_for_the_button() {
    let home = sample::defaults();
    let mut part = asked(&home);
    // Space, Enter, and a tap turn a switch. The arrows leave it alone.
    let codes = [Code::Up, Code::Char(' '), Code::Left, Code::Right];
    assert_eq!(press(&mut part, &home, &codes), Did::Done);
    assert_eq!(listed(&part, &home)[9], "> [ ] Summarize sessions");
    // Enter is for that switch, and the last row of the screen says what it does there.
    let says = "Titles and chapters, covered by your plans.  Enter turn on";
    assert_eq!(foot(&part, &home, 76), says);
    let codes = [
        Code::Up,
        Code::Up,
        Code::Up,
        Code::Up,
        Code::Enter,
        Code::Up,
        Code::Enter,
        Code::Enter,
    ];
    assert_eq!(press(&mut part, &home, &codes), Did::Done);
    let tap = Tap(Setting::ClaimResets.name().into());
    assert_eq!(part.tap(&tap, &home, &WIDE), Did::Done);
    let all = [
        "(•) Best",
        "( ) Balanced",
        "> [ ] Claim usage resets",
        "[✓] Approve routine permissions",
        "[✓] Continue incomplete turns",
        "[ ] Switch logins at usage limits",
        "[✓] Run Vapor Shepherd",
        "[✓] Scale missions",
        "[ ] Local question hints",
        "[ ] Summarize sessions",
    ];
    assert_eq!(listed(&part, &home), all);

    // One of the qualities is always chosen. Another press on it changes nothing.
    let qualities = |part: &FirstRun| listed(part, &home)[..2].to_vec();
    press(&mut part, &home, &[Code::Up]);
    assert_eq!(qualities(&part), ["(•) Best", "> ( ) Balanced"]);
    let says = "The models think less. Limits last longer.";
    assert_eq!(foot(&part, &home, 50), format!("{says}  ↵ choose"));
    for code in [Code::Enter, Code::Enter, Code::Char(' '), Code::Left] {
        assert_eq!(press(&mut part, &home, &[code]), Did::Done);
        assert_eq!(qualities(&part), ["( ) Best", "> (•) Balanced"]);
        assert_eq!(foot(&part, &home, 50), says);
    }
    for (tap, then) in [
        ("best", ["> (•) Best", "( ) Balanced"]),
        ("best", ["> (•) Best", "( ) Balanced"]),
        ("balanced", ["( ) Best", "> (•) Balanced"]),
    ] {
        assert_eq!(part.tap(&Tap(tap.into()), &home, &WIDE), Did::Done);
        assert_eq!(qualities(&part), then);
    }

    // Space never keeps the list, and the button sends all of it.
    let off = [
        Setting::ClaimResets,
        Setting::SwitchLogins,
        Setting::SummarizeSessions,
    ];
    let codes = [Code::End, Code::Char(' '), Code::Left, Code::Right];
    assert_eq!(press(&mut part, &home, &codes), Did::Done);
    assert_eq!(rows(&part, &home).last().unwrap(), KEEPS);
    let tap = Tap("Keep".into());
    let did = part.tap(&tap, &home, &WIDE);
    assert_eq!(did, keeps(Some(Quality::Balanced), &off));
}

// [settings.first-run]
#[test]
fn a_list_that_nobody_could_save_stays_as_it_is() {
    let home = sample::defaults();
    let mut part = asked(&home);
    press(&mut part, &home, &[Code::Up, Code::Enter, Code::Down]);
    let keep = keeps(None, &[Setting::SummarizeSessions]);
    let say = "Vapor couldn't write the settings.".to_owned();
    // The person can press the button again, however many times that fails.
    for _ in 0..2 {
        assert_eq!(press(&mut part, &home, &[Code::Enter]), keep);
        let refused = HomeReply::Refused {
            why: Refusal::Failed,
            say: say.clone(),
        };
        let did = part.reply(refused, &home, &WIDE);
        assert_eq!(did, Did::And(Then::Say(say.clone())));
        assert!(part.open());
        assert_eq!(rows(&part, &home).last().unwrap(), KEEPS);
        assert_eq!(listed(&part, &home)[9], "[ ] Summarize sessions");
    }
}

// [settings.first-run]
#[test]
fn the_list_keeps_its_highlight_until_somebody_goes_on_without_it() {
    let home = sample::defaults();
    let mut part = asked(&home);
    // An arrow too many doesn't leave it, and a letter does.
    assert_eq!(press(&mut part, &home, &[Code::Down]), Did::Done);
    assert_eq!(rows(&part, &home).last().unwrap(), KEEPS);
    assert_eq!(press(&mut part, &home, &[Code::Up; 10]), Did::Done);
    assert_eq!(listed(&part, &home)[0], "> (•) Best");
    let tabs = [Code::Tab, Code::Tab, Code::Tab, Code::Enter];
    press(&mut part, &home, &tabs);
    assert_eq!(press(&mut part, &home, &[Code::Home]), Did::Done);
    assert_eq!(listed(&part, &home)[0], "> (•) Best");
    for code in [Code::Char('x'), Code::Esc] {
        assert_eq!(press(&mut part, &home, &[code]), Did::Pass);
    }

    // Then it waits as one row, with what was chosen in it.
    part.leave();
    assert!(!part.open());
    let review = "> Review Vapor defaults…";
    part.enter(From::Above, &home, &WIDE);
    assert_eq!(rows(&part, &home), [review]);
    assert_eq!(part.head(&home, &WIDE), None);
    assert_eq!(foot(&part, &home, 76), "Enter open");
    part.changed(&home, &WIDE);
    assert_eq!(rows(&part, &home), [review]);
    press(&mut part, &home, &[Code::Enter]);
    assert!(part.open());
    assert_eq!(rows(&part, &home).last().unwrap(), KEEPS);
    assert_eq!(listed(&part, &home)[3], "[ ] Approve routine permissions");
    // The word in its heading leads to the prompt, as Esc does.
    let closed = part.tap(&Tap("close".into()), &home, &WIDE);
    assert_eq!(closed, Did::And(Then::Focus(Which::Prompt)));

    // Whoever leaves an earlier step hasn't seen the list.
    let mut part = FirstRun::showing(here(SignedIn, SignedIn, SignedIn));
    part.changed(&sample::first_run(), &WIDE);
    part.leave();
    part.changed(&home, &WIDE);
    assert!(part.open());
}

#[test]
fn the_list_follows_the_daemon_and_keeps_what_the_person_chose() {
    let mut home = sample::defaults();
    // Vapor 0.7.85 had a no for summaries, and it stays a no.
    row(&mut home, Setting::SummarizeSessions).on = false;
    let no = [Setting::SummarizeSessions];
    let did = press(&mut asked(&home), &home, &[Code::Enter]);
    assert_eq!(did, keeps(None, &no));

    // The person turns one off, and then the daemon changes the rows under them.
    let mut part = asked(&home);
    let claim = [Code::Home, Code::Down, Code::Down, Code::Enter];
    press(&mut part, &home, &claim);
    row(&mut home, Setting::ApprovePermissions).on = false;
    let why = "Vapor's service turns this off.";
    let fixed = row(&mut home, Setting::ContinueTurns);
    (fixed.on, fixed.fixed) = (false, Some(why.into()));
    part.changed(&home, &WIDE);
    let mut all = [
        "(•) Best",
        "( ) Balanced",
        "> [ ] Claim usage resets",
        "[ ] Approve routine permissions",
        "[ ] Continue incomplete turns",
        "[✓] Switch logins at usage limits",
        "[✓] Run Vapor Shepherd",
        "[✓] Scale missions",
        "[ ] Local question hints",
        "[ ] Summarize sessions",
    ];
    assert_eq!(listed(&part, &home), all);
    // Nobody can change that one, and the daemon would refuse the whole list because of it.
    press(&mut part, &home, &[Code::Down, Code::Down, Code::Enter]);
    (all[2], all[4]) = ("[ ] Claim usage resets", "> [ ] Continue incomplete turns");
    assert_eq!(listed(&part, &home), all);
    assert!(rows(&part, &home)[8].ends_with(why));
    assert_eq!(foot(&part, &home, 76), "You can't change this here.");
    let to = |did| match did {
        Did::And(Then::Ask(HomeRequest::Set { to, .. })) => Vec::from_iter(to),
        other => panic!("{other:?}"),
    };
    let sent = [
        (Setting::ClaimResets, false),
        (Setting::ApprovePermissions, false),
        (Setting::SwitchLogins, true),
        (Setting::SummarizeSessions, false),
        (Setting::MissionScaling, true),
        (Setting::QuestionHints, false),
        (Setting::Shepherd, true),
    ];
    let mut other = asked(&home);
    press(&mut other, &home, &claim);
    assert_eq!(
        to(press(&mut other, &home, &[Code::End, Code::Enter])),
        sent
    );

    // One that goes away leaves the highlight to the button.
    let rows_left = &mut home.settings.rows;
    rows_left.retain(|row| row.setting != Setting::ContinueTurns);
    part.changed(&home, &WIDE);
    assert_eq!(rows(&part, &home).last().unwrap(), KEEPS);
    assert_eq!(to(press(&mut part, &home, &[Code::Enter])), sent);

    // Somebody kept the list on another screen. What was chosen here is gone with it.
    home.settings.confirmed = true;
    part.changed(&home, &WIDE);
    assert!(!part.open() && rows(&part, &home).is_empty());
    home.settings.confirmed = false;
    row(&mut home, Setting::ClaimResets).on = true;
    part.changed(&home, &WIDE);
    assert_eq!(listed(&part, &home)[2], "[✓] Claim usage resets");
}

// [settings.first-run]
#[test]
fn the_whole_list_shows_at_once_from_54_by_24_on() {
    let home = sample::defaults();
    let part = asked(&home);
    let shown = |width, rows| {
        let cx = Cx {
            width,
            rows,
            ..WIDE
        };
        part.lines(&home, &cx).len()
    };
    // Terminals of 54 by 24 and of 80 by 24 leave 19 rows for it. At 54 columns, shorter
    // switch descriptions move to the footer so the whole list and button fit without scrolling.
    assert_eq!(shown(50, 19), 19);
    assert_eq!(shown(76, 19), 19);
    // With more rows, all switch sentences show, and at last space between the switches.
    assert_eq!(shown(50, 30), 30);
    assert_eq!(shown(50, 37), 30);
    assert_eq!(shown(50, 38), 38);
    assert_eq!(shown(50, 5), 22);
}

// [settings.first-run] [screen.guard]
#[test]
fn the_button_counts_with_the_price_and_an_item_without_it() {
    let home = sample::defaults();
    let part = asked(&home);
    for width in [27, 37, 40, 60, 75, 80, 100] {
        let lines = part.lines(&home, &Cx { width, ..WIDE });
        let button = lines.iter().position(|line| line.marked).unwrap();
        let key = &lines[button].key;
        let rows = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.key == *key);
        let (at, rows): (Vec<_>, Vec<_>) = rows.unzip();
        // They follow each other, so the loop sees one item.
        assert!(at.windows(2).all(|pair| pair[0] + 1 == pair[1]));
        assert_eq!(at.last(), Some(&button));
        let (asks, others): (Vec<_>, Vec<_>) = rows.into_iter().partition(|line| line.asks);
        let words: Vec<_> = asks.iter().map(|line| line.text()).collect();
        let words = words.join(" ");
        let words: Vec<_> = words.split_whitespace().collect();
        let words = words.join(" ");
        let mut price = "] Summarize sessions Session text goes to Claude, Codex, or Antigravity, \
                         at most 20 cents a day."
            .to_owned();
        if width < 48 {
            // On a phone the last row of the screen has no room for this.
            price += " Titles and chapters, covered by your plans.";
        }
        assert!(words.ends_with(&price), "{words}");
        // A tap on the item doesn't wait for the button, which can be out of view.
        let button = others.last().unwrap();
        assert_eq!(button.text().trim(), "Keep these");
        assert!(others.iter().all(|line| is_blank(line) || line == button));
    }
}

// [settings.first-run] [settings.now]
#[test]
fn reviewing_setup_only_saves_edits_even_across_feed_updates() {
    let mut home = sample::quiet();
    let mut part = asked(&home);
    let review = Tap(settings::REVIEW.into());
    let hints = Setting::QuestionHints;
    let switch = Tap(hints.name().into());
    assert!(!part.open());
    assert_eq!(part.tap(&review, &home, &WIDE), Did::Done);
    assert!(part.open());
    assert_eq!(part.tap(&switch, &home, &WIDE), Did::Done);
    // A second screen changes the summary setting while this list is open.
    row(&mut home, Setting::SummarizeSessions).on = false;
    part.changed(&home, &WIDE);
    assert!(part.open());
    assert_eq!(
        press(&mut part, &home, &[Code::End, Code::Enter]),
        Did::And(Then::Ask(HomeRequest::Set {
            confirm: false,
            quality: None,
            local_model: None,
            to: [(hints, true)].into(),
        }))
    );
    assert_eq!(press(&mut part, &home, &[Code::Enter]), Did::Done);
    assert_eq!(
        part.reply(HomeReply::Done, &home, &WIDE),
        Did::And(Then::Focus(Which::Prompt))
    );
    part.leave();
    assert!(!part.open());
    // Esc discards the review draft. A subsequent unchanged review writes nothing.
    part.tap(&review, &home, &WIDE);
    part.tap(&switch, &home, &WIDE);
    part.leave();
    part.tap(&review, &home, &WIDE);
    assert_eq!(
        press(&mut part, &home, &[Code::End, Code::Enter]),
        Did::And(Then::Focus(Which::Prompt))
    );
    part.leave();

    // Toggling a switch or quality and reverting it back sends no write.
    part.tap(&review, &home, &WIDE);
    part.tap(&switch, &home, &WIDE);
    part.tap(&switch, &home, &WIDE);
    part.tap(&Tap(Quality::Balanced.name().into()), &home, &WIDE);
    part.tap(&Tap(Quality::Best.name().into()), &home, &WIDE);
    assert_eq!(
        press(&mut part, &home, &[Code::End, Code::Enter]),
        Did::And(Then::Focus(Which::Prompt))
    );
}

// [settings.first-run] [settings.now]
#[test]
fn review_setup_opens_even_when_rex_or_service_setup_is_pending() {
    let review = Tap(settings::REVIEW.into());

    // Rex unavailable (such as Linux without Rex) with confirmed settings.
    let mut no_rex = sample::quiet();
    no_rex.rex = Rex::NotInstalled;
    let mut part = FirstRun::showing(Here {
        rex: Rex::NotInstalled,
        login: true,
        ..here(SignedIn, SignedIn, SignedIn)
    });
    part.changed(&no_rex, &WIDE);
    assert!(!part.open());
    assert_eq!(part.tap(&review, &no_rex, &WIDE), Did::Done);
    assert!(part.open());
    assert!(
        rows(&part, &no_rex)
            .iter()
            .any(|r| r.contains("Keep these"))
    );
    part.leave();
    assert!(!part.open());

    // Rex not running with unconfirmed settings: Review setup confirms defaults on Keep these.
    let mut unconfirmed = sample::defaults();
    unconfirmed.rex = Rex::NotRunning;
    let mut part = FirstRun::showing(Here {
        rex: Rex::NotRunning,
        login: true,
        ..here(SignedIn, SignedIn, SignedIn)
    });
    part.changed(&unconfirmed, &WIDE);
    assert!(!part.open());
    assert_eq!(part.tap(&review, &unconfirmed, &WIDE), Did::Done);
    assert!(part.open());
    assert_eq!(
        press(&mut part, &unconfirmed, &[Code::End, Code::Enter]),
        keeps(None, &[])
    );
    assert_eq!(
        part.reply(HomeReply::Done, &unconfirmed, &WIDE),
        Did::And(Then::Focus(Which::Prompt))
    );
    part.leave();
    assert!(!part.open());

    // Startup::Install still lets Settings reopen Vapor defaults.
    let home = sample::quiet();
    let mut part = FirstRun::showing(Here {
        startup: Startup::Install,
        login: true,
        ..here(SignedIn, SignedIn, SignedIn)
    });
    part.changed(&home, &WIDE);
    assert!(!part.open());
    assert_eq!(part.tap(&review, &home, &WIDE), Did::Done);
    assert!(part.open());
    assert!(rows(&part, &home).iter().any(|r| r.contains("Keep these")));
}

// [settings.first-run] [sessions.by-hand]
#[test]
fn the_defaults_explain_what_vapor_skips_for_a_connection() {
    let mut home = sample::connections();
    home.settings = sample::defaults().settings;
    let mut part = asked(&home);
    let shown = rows(&part, &home).join(" ");
    for words in ["connections", "approvals", "summaries", "switching", KEEPS] {
        assert!(shown.contains(words), "missing {words}\n{shown}");
    }
    assert_eq!(press(&mut part, &home, &[Code::Enter]), keeps(None, &[]));
}

// [settings.first-run] [screen.widths]
#[test]
fn adding_multiple_logins_fits_a_short_row_while_it_runs() {
    let home = sample::first_run();
    let part = FirstRun::showing(here(SignedIn, SignedIn, SignedIn));
    let cx = Cx { width: 24, ..WIDE };
    let button = || {
        part.lines(&home, &cx)
            .into_iter()
            .find(|line| line.marked)
            .unwrap()
            .text()
    };
    assert_eq!(button().trim(), "Add all 3 logins");
    lock(&part.local).running = Some(Act::Add(vec![
        Client::Claude,
        Client::Codex,
        Client::Antigravity,
    ]));
    assert_eq!(button().trim(), "Adding 3 logins…");
}

// [shepherd.disk] The cache hint survives a redraw. The switch explains automatic removal.
#[test]
fn first_run_separates_the_cache_preview_from_automatic_worktree_cleanup() {
    let home = sample::defaults();
    for width in [27, 40, 48, 50, 60, 80] {
        let cx = Cx {
            width,
            rows: 19,
            ..WIDE
        };
        let mut part = asked(&home);
        for _ in 0..2 {
            let lines = part.lines(&home, &cx);
            let hint = lines
                .iter()
                .take_while(|l| l.key == "words")
                .map(|l| {
                    assert!(l.tap.is_none() && !l.asks);
                    l.text()
                })
                .collect::<Vec<_>>()
                .join(" ");
            assert!(hint.ends_with("vapor shepherd reclaim --dry-run"), "{hint}");
            let check = lines
                .iter()
                .filter(|line| line.key == Setting::Shepherd.name())
                .map(Line::text)
                .collect::<Vec<_>>()
                .join(" ");
            let check = check.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(check.contains("GitHub PRs every 2h."), "{check} at {width}");
            assert!(
                check.contains("Removes merged worktrees after 7 days."),
                "{check} at {width}"
            );
            assert_eq!(part.tap(&Tap("shepherd".into()), &home, &cx), Did::Done);
            part.changed(&home, &cx);
        }
        assert_eq!(part.tap(&Tap("Keep".into()), &home, &cx), keeps(None, &[]));
    }
}

#[derive(Debug)]
struct FakeLocal {
    here: Here,
    state: Mutex<LocalState>,
    calls: Mutex<Sender<String>>,
    start_gate: Mutex<Option<Receiver<()>>>,
    pull_calls: AtomicUsize,
    pull_gate: Mutex<Option<Receiver<()>>>,
    pull_wait_for_cancel: AtomicBool,
    pull_finished: Mutex<Option<Sender<bool>>>,
    pull_result: Mutex<Result<(), String>>,
    warm_result: Mutex<Result<(), String>>,
}

impl FakeLocal {
    fn new(state: LocalState) -> (Arc<Self>, Receiver<String>) {
        let (call, calls) = channel();
        let computer = Arc::new(Self {
            here: Here {
                login: true,
                ..here(SignedIn, SignedIn, SignedIn)
            },
            state: Mutex::new(state),
            calls: Mutex::new(call),
            start_gate: Mutex::new(None),
            pull_calls: AtomicUsize::new(0),
            pull_gate: Mutex::new(None),
            pull_wait_for_cancel: AtomicBool::new(false),
            pull_finished: Mutex::new(None),
            pull_result: Mutex::new(Ok(())),
            warm_result: Mutex::new(Ok(())),
        });
        (computer, calls)
    }
}

impl Computer for FakeLocal {
    fn look(&self, report: &mut dyn FnMut(Here) -> bool) {
        let _ = report(self.here.clone());
    }

    fn add(&self, _clients: &[Client]) -> Result<(), String> {
        Ok(())
    }

    fn sign_in(&self, _client: Client) -> Result<(), String> {
        Ok(())
    }

    fn show_page(&self, program: Program) -> Result<(), String> {
        let _ = self.calls.lock().unwrap().send(format!("page {program:?}"));
        Ok(())
    }

    fn lacks_key(&self) -> bool {
        false
    }

    fn add_key(&self) -> Result<(), String> {
        Ok(())
    }

    fn probe_local(&self) -> LocalState {
        let _ = self.calls.lock().unwrap().send("probe".into());
        self.state.lock().unwrap().clone()
    }

    fn install_ollama(&self) -> Result<(), String> {
        let _ = self.calls.lock().unwrap().send("install".into());
        self.state.lock().unwrap().status = OllamaStatus::Stopped;
        Ok(())
    }

    fn start_ollama(&self) -> Result<(), String> {
        let _ = self.calls.lock().unwrap().send("start".into());
        let gate = self.start_gate.lock().unwrap().take();
        if let Some(rx) = gate {
            let _ = rx.recv_timeout(PATIENCE);
        }
        self.state.lock().unwrap().status = OllamaStatus::Running;
        Ok(())
    }

    fn pull_ollama(
        &self,
        model: &str,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(PullProgress) -> bool,
    ) -> Result<(), String> {
        self.pull_calls.fetch_add(1, SeqCst);
        let _ = self.calls.lock().unwrap().send(format!("pull {model}"));
        if self.pull_wait_for_cancel.load(SeqCst) {
            let deadline = std::time::Instant::now() + PATIENCE;
            while !cancel.load(Ordering::Relaxed) {
                if std::time::Instant::now() >= deadline {
                    if let Some(tx) = self.pull_finished.lock().unwrap().take() {
                        let _ = tx.send(false);
                    }
                    return Err("Timed out waiting for cancel.".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some(tx) = self.pull_finished.lock().unwrap().take() {
                let _ = tx.send(true);
            }
            return Err("Download cancelled.".into());
        }
        if !on_progress(PullProgress {
            status: "pulling layer".into(),
            completed: 8_000_000_000,
            total: 19_234_564_765,
        }) {
            return Err("Download cancelled.".into());
        }
        let gate = self.pull_gate.lock().unwrap().take();
        if let Some(rx) = gate {
            let _ = rx.recv_timeout(PATIENCE);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled.".into());
        }
        if !on_progress(PullProgress {
            status: "pulling layer".into(),
            completed: 16_000_000_000,
            total: 19_234_564_765,
        }) {
            return Err("Download cancelled.".into());
        }
        let result = self.pull_result.lock().unwrap().clone();
        if result.is_ok() {
            let mut state = self.state.lock().unwrap();
            if !state.installed.iter().any(|m| m.id == model) {
                state.installed.push(LocalModelInfo {
                    id: model.to_owned(),
                    size_bytes: 6_550_825_550,
                    loaded: false,
                });
            }
        }
        result
    }

    fn warm_ollama(&self, model: &str) -> Result<(), String> {
        let _ = self.calls.lock().unwrap().send(format!("warm {model}"));
        let result = self.warm_result.lock().unwrap().clone();
        if result.is_ok() {
            let mut state = self.state.lock().unwrap();
            for info in &mut state.installed {
                if info.id == model {
                    info.loaded = true;
                }
            }
        }
        result
    }
}

fn line_width(line: &Line) -> usize {
    let left: usize = line.left.iter().map(Piece::width).sum();
    let right: usize = line.right.iter().map(Piece::width).sum();
    let gap = if right > 0 { 2 } else { 0 };
    usize::from(line.indent) + left + gap + right
}

fn open_local_showing(state: LocalState) -> FirstRun {
    let mut part = FirstRun::showing_local(
        Here {
            login: true,
            ..here(SignedIn, SignedIn, SignedIn)
        },
        state,
    );
    let home = sample::quiet();
    part.changed(&home, &WIDE);
    assert_eq!(
        part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE),
        Did::And(Then::Focus(Which::Setup))
    );
    part
}

// [screen.widths]
#[test]
fn local_models_renders_all_states_across_widths_without_overflow() {
    let widths = [30_u16, 40, 54, 80, 120];
    let check_fit = |part: &FirstRun, home: &Home, width: u16| {
        let cx = Cx { width, ..WIDE };
        let lines = part.lines(home, &cx);
        assert!(!lines.is_empty(), "empty at width {width}");
        for line in &lines {
            assert!(
                line_width(line) <= usize::from(width),
                "line too wide at {width}: {:?} (width {})",
                line.text(),
                line_width(line)
            );
        }
        rows_in(part, home, &cx).join(" ")
    };

    // 1. Checking
    let home = sample::quiet();
    let part = open_local_showing(LocalState {
        status: OllamaStatus::Checking,
        ..LocalState::default()
    });
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(shown.contains("Checking local Ollama"), "{width}\n{shown}");
        assert!(shown.contains("Check again"), "{width}\n{shown}");
        assert!(shown.contains("Skip for now"), "{width}\n{shown}");
        let head = part.head(&home, &Cx { width, ..WIDE }).unwrap();
        assert_eq!(head.name, "Local models");
    }

    // 2. NotInstalled with Homebrew
    let part = open_local_showing(LocalState {
        status: OllamaStatus::NotInstalled,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    });
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(shown.contains("36 GB RAM"), "{width}\n{shown}");
        assert!(shown.contains("Install with Homebrew"), "{width}\n{shown}");
        assert!(shown.contains("Open ollama.com"), "{width}\n{shown}");
        assert!(shown.contains("muse-glimmer-1.5:30b"), "{width}\n{shown}");
    }

    // 3. NotInstalled without Homebrew (16 GB host recommends qwen3.5:9b)
    let part = open_local_showing(LocalState {
        status: OllamaStatus::NotInstalled,
        ram_bytes: Some(16 * GIB),
        free_disk_bytes: Some(50 * GIB),
        installed: Vec::new(),
        can_brew: false,
        brew_installed: false,
    });
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(!shown.contains("Install with Homebrew"), "{width}\n{shown}");
        assert!(shown.contains("Open ollama.com"), "{width}\n{shown}");
        assert!(shown.contains("qwen3.5:9b"), "{width}\n{shown}");
    }

    // 4. Stopped
    let part = open_local_showing(LocalState {
        status: OllamaStatus::Stopped,
        ram_bytes: Some(32 * GIB),
        free_disk_bytes: Some(80 * GIB),
        ..LocalState::default()
    });
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(
            shown.contains("Ollama is installed, but not running."),
            "{width}\n{shown}"
        );
        assert!(shown.contains("Start Ollama"), "{width}\n{shown}");
        assert!(shown.contains("Check again"), "{width}\n{shown}");
        assert!(shown.contains("Skip for now"), "{width}\n{shown}");
    }

    // 5. Running with installed + curated models, cold active vs warm active
    let running_state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: vec![
            LocalModelInfo {
                id: "muse-glimmer-1.5:30b".into(),
                size_bytes: 19_234_564_765,
                loaded: false,
            },
            LocalModelInfo {
                id: "qwen3.5:4b".into(),
                size_bytes: 3_324_173_934,
                loaded: true,
            },
        ],
        can_brew: true,
        brew_installed: true,
    };
    let part = open_local_showing(running_state);
    let mut cold_home = sample::quiet();
    cold_home.settings.local_model = Some("muse-glimmer-1.5:30b".into());
    for width in widths {
        let shown = check_fit(&part, &cold_home, width);
        assert!(
            shown.contains("Active local model:") && shown.contains("(idle)"),
            "{width}\n{shown}"
        );
        assert!(shown.contains("Installed models"), "{width}\n{shown}");
        assert!(shown.contains("Download a model"), "{width}\n{shown}");
        assert!(shown.contains("qwen3.5:9b"), "{width}\n{shown}");
        assert!(shown.contains("Warm up now"), "{width}\n{shown}");
        assert!(shown.contains("Clear choice"), "{width}\n{shown}");
        assert!(shown.contains("Done"), "{width}\n{shown}");
    }

    let mut warm_home = sample::quiet();
    warm_home.settings.local_model = Some("qwen3.5:4b".into());
    for width in widths {
        let shown = check_fit(&part, &warm_home, width);
        assert!(
            shown.contains("Active local model:") && shown.contains("(warm)"),
            "{width}\n{shown}"
        );
        assert!(!shown.contains("Warm up now"), "{width}\n{shown}");
        assert!(shown.contains("Clear choice"), "{width}\n{shown}");
    }

    // 6. Fit badges for tight RAM and tight disk
    let tight_ram = open_local_showing(LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(16 * GIB),
        free_disk_bytes: Some(100 * GIB),
        ..LocalState::default()
    });
    let shown_ram = check_fit(&tight_ram, &home, 80);
    assert!(shown_ram.contains("needs 32 GB RAM"), "{shown_ram}");
    assert!(shown_ram.contains("recommended"), "{shown_ram}");
    assert!(shown_ram.contains("fits"), "{shown_ram}");

    let tight_disk = open_local_showing(LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(32 * GIB),
        free_disk_bytes: Some(15 * GIB),
        ..LocalState::default()
    });
    let shown_disk = check_fit(&tight_disk, &home, 80);
    assert!(shown_disk.contains("needs 24 GB free"), "{shown_disk}");
    assert!(shown_disk.contains("recommended"), "{shown_disk}");

    let tighter_disk = open_local_showing(LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(16 * GIB),
        free_disk_bytes: Some(10 * GIB),
        ..LocalState::default()
    });
    let shown_tighter_disk = check_fit(&tighter_disk, &home, 80);
    assert!(
        shown_tighter_disk.contains("needs 11 GB free"),
        "{shown_tighter_disk}"
    );
    assert_eq!(required_disk_bytes("qwen3.5:9b"), 11 * GIB);

    // 7. Active pull progress bar scaled safely across widths
    lock(&part.local).pulling = Some((
        "muse-glimmer-1.5:30b".into(),
        PullProgress {
            status: "pulling layer".into(),
            completed: 9_617_282_382,
            total: 19_234_564_765,
        },
    ));
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(shown.contains("Downloading"), "{width}\n{shown}");
        assert!(shown.contains("50%"), "{width}\n{shown}");
        assert!(shown.contains("9.6 GB / 19.2 GB"), "{width}\n{shown}");
        assert!(shown.contains("Cancel pull"), "{width}\n{shown}");
        let cx = Cx { width, ..WIDE };
        let bar_cells = part
            .lines(&home, &cx)
            .into_iter()
            .flat_map(|line| line.left)
            .find_map(|piece| match piece {
                Piece::Bar { cells, .. } => Some(cells),
                _ => None,
            })
            .unwrap();
        assert_eq!(bar_cells, width.saturating_sub(4).clamp(8, 32));
        let head = part.head(&home, &cx).unwrap();
        let head_text = crate::settings::tests::foot(
            Foot {
                left: vec![Token::new(Tone::Name, head.name)],
                right: head.right,
            },
            width,
        );
        assert!(head_text.contains("Cancel"), "{width}: {head_text}");
    }

    // Indeterminate pull progress (total == 0) shows status text without panicking.
    lock(&part.local).pulling = Some((
        "qwen3.5:9b".into(),
        PullProgress {
            status: "pulling manifest".into(),
            completed: 0,
            total: 0,
        },
    ));
    for width in widths {
        let shown = check_fit(&part, &home, width);
        assert!(shown.contains("Downloading qwen3.5:9b"), "{width}\n{shown}");
        assert!(shown.contains("pulling manifest"), "{width}\n{shown}");
        assert!(shown.contains("Cancel pull"), "{width}\n{shown}");
    }
}

#[test]
fn local_models_low_disk_preflight_refuses_pull_without_calling_computer() {
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(12 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer.clone(), move || {
        let _ = wake.send(());
    });
    // Wait for initial look + key/remote check wakes.
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // First selectable row is curated muse-glimmer-1.5:30b (needs 24 GiB, only 12 GiB free).
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &WIDE), Did::Done);
    assert_eq!(computer.pull_calls.load(SeqCst), 0);
    assert!(!part.is_busy());
    let shown = rows(&part, &home).join("\n");
    assert!(
        shown.contains("Not enough free disk space"),
        "expected disk preflight warning:\n{shown}"
    );
}

#[test]
fn local_models_selecting_warming_and_clearing_emit_requests_and_update_state() {
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: vec![LocalModelInfo {
            id: "qwen3.5:9b".into(),
            size_bytes: 6_550_825_550,
            loaded: false,
        }],
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer, move || {
        let _ = wake.send(());
    });
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // First row is installed qwen3.5:9b; Enter requests LocalChoice::Use.
    let expected_use = HomeRequest::Set {
        to: BTreeMap::new(),
        quality: None,
        local_model: Some(LocalChoice::Use("qwen3.5:9b".into())),
        confirm: false,
    };
    assert_eq!(
        part.key(Key::plain(Code::Enter), &home, &WIDE),
        Did::And(Then::Ask(expected_use.clone()))
    );
    assert_eq!(
        part.reply_to(&expected_use, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    assert!(part.open());
    let shown = rows(&part, &home).join("\n");
    assert!(
        shown.contains("Active local model: qwen3.5:9b (idle)"),
        "{shown}"
    );
    assert!(shown.contains("Warm up now"), "{shown}");
    assert!(shown.contains("Clear choice"), "{shown}");

    // Tap Warm up now -> invokes warm_ollama and re-probes.
    let warm_tap = Tap(Act::WarmOllama("qwen3.5:9b".into()).key());
    assert_eq!(part.tap(&warm_tap, &home, &WIDE), Did::Done);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "warm qwen3.5:9b");
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();
    let shown = rows(&part, &home).join("\n");
    assert!(shown.contains("qwen3.5:9b is loaded in memory."), "{shown}");
    assert!(
        shown.contains("Active local model: qwen3.5:9b (warm)"),
        "{shown}"
    );
    assert!(!shown.contains("Warm up now"), "{shown}");

    // Tap Clear choice -> emits LocalChoice::Clear.
    let expected_clear = HomeRequest::Set {
        to: BTreeMap::new(),
        quality: None,
        local_model: Some(LocalChoice::Clear),
        confirm: false,
    };
    let clear_tap = Tap(Act::ClearLocal.key());
    assert_eq!(
        part.tap(&clear_tap, &home, &WIDE),
        Did::And(Then::Ask(expected_clear.clone()))
    );
    assert_eq!(
        part.reply_to(&expected_clear, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    let shown = rows(&part, &home).join("\n");
    assert!(!shown.contains("Active local model:"), "{shown}");
}

#[test]
fn local_models_mid_pull_esc_cancels_pull_cleanly_and_stays_open() {
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    let (release_pull, pull_gate) = channel();
    *computer.pull_gate.lock().unwrap() = Some(pull_gate);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer.clone(), move || {
        let _ = wake.send(());
    });
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // Start pulling the first curated model.
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &WIDE), Did::Done);
    assert_eq!(
        calls.recv_timeout(PATIENCE).unwrap(),
        "pull muse-glimmer-1.5:30b"
    );
    woken.recv_timeout(PATIENCE).unwrap();
    assert!(part.is_busy());
    let during = rows(&part, &home).join("\n");
    assert!(
        during.contains("Downloading muse-glimmer-1.5:30b") && during.contains("Cancel pull"),
        "{during}"
    );

    // Pressing Esc mid-pull cancels download and keeps Local models open.
    assert_eq!(part.key(Key::plain(Code::Esc), &home, &WIDE), Did::Done);
    assert!(part.open());
    release_pull.send(()).unwrap();
    woken.recv_timeout(PATIENCE).unwrap();
    assert!(!part.is_busy());
    assert!(part.open());
    let after = rows(&part, &home).join("\n");
    assert!(after.contains("Download cancelled."), "{after}");

    // Pressing Esc once idle closes Local models back to the prompt.
    assert_eq!(
        part.key(Key::plain(Code::Esc), &home, &WIDE),
        Did::And(Then::Focus(Which::Prompt))
    );
    assert!(!part.open());
}

#[test]
fn local_models_auto_enters_after_keep_these_only_when_local_switch_enabled_without_model() {
    // 1. Default Keep these (neither local switch enabled) does NOT open Local models.
    let home = sample::defaults();
    let mut part = asked(&home);
    let Did::And(Then::Ask(default_req)) = press(&mut part, &home, &[Code::Enter]) else {
        panic!("expected Keep these request");
    };
    assert_eq!(
        part.reply_to(&default_req, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    assert!(!part.open());

    // 2. Enabling QuestionHints without a saved local_model opens Local models automatically.
    let mut part = asked(&home);
    part.tap(&Tap(Setting::QuestionHints.name().into()), &home, &WIDE);
    let Did::And(Then::Ask(hints_req)) = press(&mut part, &home, &[Code::End, Code::Enter]) else {
        panic!("expected Keep these request");
    };
    assert_eq!(
        part.reply_to(&hints_req, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    assert!(part.open());
    assert_eq!(part.head(&home, &WIDE).unwrap().name, "Local models");

    // Closing Local models marks it skipped so a later switch enable does not reopen it.
    assert_eq!(
        part.key(Key::plain(Code::Esc), &home, &WIDE),
        Did::And(Then::Focus(Which::Prompt))
    );
    assert!(!part.open());
    assert_eq!(
        part.reply_to(&hints_req, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    assert!(!part.open());

    // 3. When local_model is already set, enabling QuestionHints does NOT open Local models.
    let mut with_model = sample::defaults();
    with_model.settings.local_model = Some("qwen3.5:9b".into());
    let mut part = asked(&with_model);
    part.tap(
        &Tap(Setting::QuestionHints.name().into()),
        &with_model,
        &WIDE,
    );
    let Did::And(Then::Ask(req)) = press(&mut part, &with_model, &[Code::End, Code::Enter]) else {
        panic!("expected Keep these request");
    };
    assert_eq!(
        part.reply_to(&req, HomeReply::Done, &with_model, &WIDE),
        Did::Done
    );
    assert!(!part.open());

    // 4. Enabling LocalSummaries without a saved local_model also opens Local models.
    let mut part = asked(&home);
    let summaries_req = HomeRequest::Set {
        to: BTreeMap::from([(Setting::LocalSummaries, true)]),
        quality: None,
        local_model: None,
        confirm: true,
    };
    assert_eq!(
        part.reply_to(&summaries_req, HomeReply::Done, &home, &WIDE),
        Did::Done
    );
    assert!(part.open());
    assert_eq!(part.head(&home, &WIDE).unwrap().name, "Local models");
}

#[test]
fn local_models_leave_clears_in_flight_ollama_action_so_reopening_is_not_wedged() {
    let state = LocalState {
        status: OllamaStatus::Stopped,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    let (release_start, start_gate) = channel();
    *computer.start_gate.lock().unwrap() = Some(start_gate);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer, move || {
        let _ = wake.send(());
    });
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // Start Ollama blocks in flight.
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &WIDE), Did::Done);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "start");
    assert_eq!(lock(&part.local).running, Some(Act::StartOllama));

    // Leaving Local models clears the in-flight Ollama action so reopening is not wedged.
    part.leave();
    assert!(!part.open());
    assert_eq!(lock(&part.local).running, None);

    // While the abandoned StartOllama call is still blocked, reopening runs a fresh probe
    // and accepts a manual Check again action normally.
    assert_eq!(
        part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE),
        Did::And(Then::Focus(Which::Setup))
    );
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();
    let probe_tap = Tap(Act::ProbeOllama.key());
    assert_eq!(part.tap(&probe_tap, &home, &WIDE), Did::Done);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();
    assert_eq!(lock(&part.local).running, None);

    let _ = release_start.send(());
}

#[test]
fn local_models_closes_cancels_pull_and_stays_blocked_when_connections_only() {
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    computer.pull_wait_for_cancel.store(true, SeqCst);
    let (finished_tx, finished_rx) = channel();
    *computer.pull_finished.lock().unwrap() = Some(finished_tx);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer, move || {
        let _ = wake.send(());
    });
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    assert_eq!(
        part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE),
        Did::And(Then::Focus(Which::Setup))
    );
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // Start pulling so an active pull is in flight when policy restricts the host.
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &WIDE), Did::Done);
    assert_eq!(
        calls.recv_timeout(PATIENCE).unwrap(),
        "pull muse-glimmer-1.5:30b"
    );
    assert!(part.open());
    assert!(part.is_busy());

    let mut restricted = sample::quiet();
    restricted.choices.connection_policy.connections_only = true;
    // Even before changed() runs, next() respects the restricted home snapshot.
    assert_eq!(part.head(&restricted, &WIDE), None);

    part.changed(&restricted, &WIDE);
    assert!(!part.open());
    assert!(!part.is_busy());
    assert_eq!(part.head(&restricted, &WIDE), None);
    assert!(rows(&part, &restricted).is_empty());
    // The pull thread observed cancel == true immediately without waiting for progress.
    assert!(finished_rx.recv_timeout(PATIENCE).unwrap());

    // Tapping Local models does not reopen while connections_only is active.
    assert_eq!(
        part.tap(&Tap(settings::LOCAL_MODELS.into()), &restricted, &WIDE),
        Did::Done
    );
    assert!(!part.open());

    // Keep these replies do not auto-open Local models while connections_only is active.
    let hints_req = HomeRequest::Set {
        to: BTreeMap::from([(Setting::QuestionHints, true)]),
        quality: None,
        local_model: None,
        confirm: true,
    };
    assert_eq!(
        part.reply_to(&hints_req, HomeReply::Done, &restricted, &WIDE),
        Did::Done
    );
    assert!(!part.open());
    assert_eq!(part.head(&restricted, &WIDE), None);
}

#[test]
fn local_models_esc_sets_pull_cancel_immediately_while_blocked_without_progress() {
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: Vec::new(),
        can_brew: true,
        brew_installed: true,
    };
    let (computer, calls) = FakeLocal::new(state);
    computer.pull_wait_for_cancel.store(true, SeqCst);
    let (finished_tx, finished_rx) = channel();
    *computer.pull_finished.lock().unwrap() = Some(finished_tx);
    let (wake, woken) = channel();
    let mut part = FirstRun::new(computer, move || {
        let _ = wake.send(());
    });
    let _ = woken.recv_timeout(PATIENCE);
    let _ = woken.recv_timeout(PATIENCE);

    let home = sample::quiet();
    part.changed(&home, &WIDE);
    part.tap(&Tap(settings::LOCAL_MODELS.into()), &home, &WIDE);
    assert_eq!(calls.recv_timeout(PATIENCE).unwrap(), "probe");
    woken.recv_timeout(PATIENCE).unwrap();

    // Start pulling while pull_ollama blocks waiting solely on cancel without calling on_progress.
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &WIDE), Did::Done);
    assert_eq!(
        calls.recv_timeout(PATIENCE).unwrap(),
        "pull muse-glimmer-1.5:30b"
    );
    assert!(part.is_busy());

    assert_eq!(part.key(Key::plain(Code::Esc), &home, &WIDE), Did::Done);
    assert!(finished_rx.recv_timeout(PATIENCE).unwrap());
    woken.recv_timeout(PATIENCE).unwrap();
    assert!(!part.is_busy());
    assert!(part.open());
    let after = rows(&part, &home).join("\n");
    assert!(after.contains("Download cancelled."), "{after}");
}

// [screen.widths]
#[test]
fn local_models_long_custom_model_tag_fits_within_every_width() {
    let long_tag = "hf.co/very-long-organization-name/custom-open-weights-model-name-with-quantization-gguf:Q4_K_M_01234";
    assert_eq!(long_tag.len(), 100);
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * GIB),
        free_disk_bytes: Some(120 * GIB),
        installed: vec![LocalModelInfo {
            id: long_tag.into(),
            size_bytes: 12_345_678_901,
            loaded: true,
        }],
        can_brew: true,
        brew_installed: true,
    };
    let mut part = open_local_showing(state);

    let inactive_home = sample::quiet();
    let mut active_home = sample::quiet();
    active_home.settings.local_model = Some(long_tag.into());

    for home in [&inactive_home, &active_home] {
        for width in [30_u16, 40, 54, 80, 120] {
            let cx = Cx { width, ..WIDE };
            let lines = part.lines(home, &cx);
            assert!(!lines.is_empty(), "empty at width {width}");
            for line in &lines {
                assert!(
                    line_width(line) <= usize::from(width),
                    "line too wide at {width}: {:?} (width {})",
                    line.text(),
                    line_width(line)
                );
            }
            let row_key = format!("installed:{long_tag}");
            let first = lines.iter().find(|line| line.key == row_key).unwrap();
            let left_text: String = first
                .left
                .iter()
                .map(|piece| match piece {
                    Piece::Text { text, .. } => text.as_str(),
                    _ => "",
                })
                .collect();
            if width <= 80 {
                assert!(
                    left_text.ends_with('…'),
                    "expected truncated model tag at {width}: {left_text:?}"
                );
            }
        }
    }

    // Selecting the truncated row still requests the full untrimmed tag.
    assert_eq!(
        part.key(Key::plain(Code::Enter), &inactive_home, &WIDE),
        Did::And(Then::Ask(HomeRequest::Set {
            to: BTreeMap::new(),
            quality: None,
            local_model: Some(LocalChoice::Use(long_tag.into())),
            confirm: false,
        }))
    );
}
