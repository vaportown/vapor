// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample;
use Found::{Asking, NotInstalled, SignedIn, SignedOut};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use vapor_proto::home::Refusal;

/// Only here so that a broken part fails the test instead of hanging it.
const PATIENCE: Duration = Duration::from_secs(20);

/// So wide that no words wrap.
const WIDE: Cx = Cx {
    width: 400,
    rows: 20,
    focused: true,
    now: 0,
    utc_offset: 0,
    room: None,
    tiles: false,
    beside: None,
};

fn here(claude: Found, codex: Found, antigravity: Found) -> Here {
    Here {
        rex: Rex::Connected,
        service: true,
        login: false,
        clients: vec![
            (Client::Claude, claude),
            (Client::Codex, codex),
            (Client::Antigravity, antigravity),
        ],
    }
}

/// The rows with words. The highlighted one starts with `>`.
fn rows(part: &FirstRun, home: &Home) -> Vec<String> {
    let mark = |line: &Line| if line.marked { "> " } else { "" };
    part.lines(home, &WIDE)
        .iter()
        .filter(|line| !line.key.is_empty())
        .map(|line| format!("{}{}", mark(line), line.text().trim()))
        .collect()
}

#[test]
fn it_shows_only_the_next_thing() {
    let new = sample::first_run();
    let shown = |home: &Home, here: Here| rows(&FirstRun::showing(here), home);

    let found = Here {
        service: false,
        ..here(SignedIn, SignedIn, NotInstalled)
    };
    let list = [
        "Add a harness to start your first session.",
        "> Add Claude Code and Codex",
        "Claude Code  signed in  Add",
        "Codex        signed in  Add",
        "Antigravity  not installed  Install",
        "Adding a harness starts a small Vapor service that runs while you are logged in to this \
         computer.",
    ];
    assert_eq!(shown(&new, found.clone()), list);
    // The same before the daemon ever answered.
    assert_eq!(shown(&Home::empty(), found.clone()), list);

    let button = |here| shown(&new, here).swap_remove(1);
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
    assert_eq!(asking[1..3], looking);
    assert_eq!(asking[3], "> Codex        not signed in  Sign in");

    // Rex comes first, whoever noticed that it is missing.
    let steps = |home: &Home, here| {
        let rows = shown(home, here);
        (rows.len(), rows.last().cloned().unwrap_or_default())
    };
    let without = |rex| Home { rex, ..new.clone() };
    let get = (3, "> Get Rex".to_owned());
    assert_eq!(steps(&without(Rex::NotInstalled), found.clone()), get);
    let mut missing = found.clone();
    missing.rex = Rex::NotInstalled;
    assert_eq!(steps(&without(Rex::Connecting), missing), get);
    let look = (3, "> Look again".to_owned());
    for rex in [Rex::NotRunning, Rex::TooOld] {
        assert_eq!(steps(&without(rex), found.clone()), look);
    }

    // With a login, only the service can be missing.
    let quiet = sample::quiet();
    let install = (2, "> Install the service".to_owned());
    assert_eq!(steps(&quiet, found.clone()), install);
    let mut done = found;
    done.service = true;
    assert_eq!(steps(&quiet, done.clone()), (0, String::new()));
    // A login that is there already, while the daemon doesn't run.
    done.login = true;
    assert_eq!(steps(&Home::empty(), done), (0, String::new()));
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
    assert_eq!(press(Code::Up), (Did::Pass, 1));
    assert_eq!(press(Code::Char('x')), (Did::Pass, 1));
    assert_eq!(press(Code::Down), (Did::Done, 2));
    assert_eq!(press(Code::Right), (Did::Done, 3));
    assert_eq!(press(Code::Down), (Did::Done, 4));
    assert_eq!(press(Code::Down), (Did::Pass, 4));
    assert_eq!(press(Code::Up), (Did::Done, 3));

    let codex = part.lines(&home, &WIDE);
    let codex = codex.iter().find(|line| line.key == "Codex").unwrap();
    part.tap(codex.tap.as_ref().unwrap(), &home, &WIDE);
    assert_eq!(stage.calls.recv_timeout(PATIENCE).unwrap(), "add Codex");
}

#[test]
fn on_a_phone_everything_to_press_has_space_under_it() {
    let narrow = Cx { width: 27, ..WIDE };
    let mut asked = sample::quiet();
    asked.summaries = Summaries::NotAsked;
    for home in [sample::first_run(), asked] {
        let part = FirstRun::showing(here(SignedIn, SignedOut, NotInstalled));
        let lines = part.lines(&home, &narrow);
        let to_press = |line: &Line| {
            let pill = |piece: &&Piece| matches!(piece, Piece::Text { tap: Some(_), .. });
            usize::from(line.tap.is_some()) + line.left.iter().filter(pill).count()
        };
        assert!(lines.iter().map(to_press).sum::<usize>() > 1);
        for pair in lines.windows(2) {
            assert!(to_press(&pair[0]) < 2, "{:?}", pair[0]);
            let space = pair[1].key.is_empty();
            assert!(to_press(&pair[0]) == 0 || space, "{:?}", pair[0]);
        }
    }
}

/// A computer that does what a test says. Each call waits for its answer.
#[derive(Debug)]
struct Fake {
    here: Mutex<Here>,
    calls: Mutex<Sender<String>>,
    answers: Mutex<Receiver<Result<(), String>>>,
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
    fn look(&self, report: &mut dyn FnMut(Here)) {
        let here = self.here.lock().unwrap().clone();
        report(here);
    }

    fn add(&self, clients: &[Client]) -> Result<(), String> {
        self.call(format!("add {}", names(clients)))
    }

    fn sign_in(&self, client: Client) -> Result<(), String> {
        self.call(format!("sign in to {}", name(client)))
    }

    fn show_page(&self, program: Program) -> Result<(), String> {
        self.call(format!("page of {program:?}"))
    }
}

struct Stage {
    part: FirstRun,
    home: Home,
    computer: Arc<Fake>,
    calls: Receiver<String>,
    answers: Sender<Result<(), String>>,
    woken: Receiver<()>,
}

impl Stage {
    fn new(home: Home, here: Here) -> Self {
        let ((call, calls), (answers, answer), (wake, woken)) = (channel(), channel(), channel());
        let computer = Arc::new(Fake {
            here: Mutex::new(here),
            calls: Mutex::new(call),
            answers: Mutex::new(answer),
        });
        let part = FirstRun::new(computer.clone(), move || {
            let _ = wake.send(());
        });
        let stage = Self {
            part,
            home,
            computer,
            calls,
            answers,
            woken,
        };
        stage.wait();
        stage
    }

    /// Waits until a look has reported.
    fn wait(&self) {
        self.woken.recv_timeout(PATIENCE).expect("nobody looked");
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
fn a_button_says_that_it_works_and_then_what_came_of_it() {
    let found = here(SignedIn, NotInstalled, NotInstalled);
    let mut stage = Stage::new(sample::first_run(), found.clone());
    assert_eq!(stage.row(1), "> Add Claude Code");
    stage.enter();
    assert_eq!(stage.row(1), "> Adding Claude Code…");
    // A second press does nothing while the first one works.
    stage.enter();
    let failed = Err("The service didn't start.".to_owned());
    stage.answers.send(failed).unwrap();
    stage.wait();
    assert_eq!(stage.row(1), "> Add Claude Code");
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
    assert_eq!(stage.row(1), "> Claude Code  not installed  Look again");
    let next = "Install Claude Code as its page says, then press Enter here.";
    assert_eq!(stage.last(), next);
    // It isn't there, so the page is one press away again.
    stage.enter();
    stage.wait();
    assert_eq!(stage.row(1), "> Claude Code  not installed  Install");

    stage.finds(here(SignedOut, NotInstalled, NotInstalled));
    stage.does(Ok(()));
    assert_eq!(stage.row(1), "> Sign in to Claude Code");
    assert_eq!(stage.does(Ok(())), "sign in to Claude Code");
    let next = "Sign in to Claude Code in the pane that opened.";
    assert_eq!(stage.last(), next);
    // The client is slow to answer. It is what it was before.
    stage.finds(here(Asking, NotInstalled, NotInstalled));
    stage.part.enter(From::Above, &stage.home, &WIDE);
    stage.wait();
    assert_eq!(stage.row(1), "> Sign in to Claude Code");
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
    assert_eq!(stage.row(1), "> Sign in to Claude Code");
}

#[test]
fn summaries_are_asked_once_with_who_pays_and_how_much() {
    let mut home = sample::quiet();
    home.summaries = Summaries::NotAsked;
    home.usage
        .logins
        .retain(|login| login.client != Client::Claude);
    let mut login = sample::quiet().usage.logins.swap_remove(0);
    (login.client, login.name, login.state) = (Client::Claude, "Work".into(), LoginState::Ready);
    let mut away = login.clone();
    away.state = LoginState::SignedOut;
    home.usage.logins.extend([login.clone(), away]);
    let mut part = FirstRun::showing(here(SignedIn, SignedIn, SignedIn));
    let means = |part: &FirstRun, home: &Home| rows(part, home).swap_remove(1);
    for words in [
        "the sessions of every client",
        "Claude Sonnet",
        "your Claude login Work pays",
        "at most 20 cents a day",
    ] {
        assert!(means(&part, &home).contains(words), "{words}");
    }
    home.usage.logins.push(login);
    assert!(means(&part, &home).contains("your Claude logins pay"));

    assert_eq!(rows(&part, &home)[2], "> Write summaries    No");
    let press = |part: &mut FirstRun, code| part.key(Key::plain(code), &home, &WIDE);
    press(&mut part, Code::Right);
    let no = Did::And(Then::Ask(HomeRequest::Summaries { on: false }));
    assert_eq!(press(&mut part, Code::Enter), no);
    // The question leaves at once, and it is back only when the answer didn't arrive.
    assert!(rows(&part, &home).is_empty());
    part.reply(HomeReply::Done, &home, &WIDE);
    assert!(rows(&part, &home).is_empty());
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "The daemon isn't running.".into(),
    };
    let said = Did::And(Then::Say("The daemon isn't running.".into()));
    assert_eq!(part.reply(refused, &home, &WIDE), said);
    assert_eq!(rows(&part, &home).len(), 3);
}
