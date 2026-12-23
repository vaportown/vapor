// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left to set up, one thing at a time: Rex, a first login, the service, and whether
//! Vapor may write summaries. It shows nothing once that is done.
//!
//! Most of it has to work before the daemon ever ran. So this part asks the computer itself,
//! through [`Computer`], and never on the thread that draws.

use crate::view::{Code, Cx, Did, From, Key, Line, Part, Piece, Tap, Then, Tone, wrap};
use std::fmt::{self, Debug};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use vapor_proto::home::{
    Client, Home, HomeReply, HomeRequest, LoginState, Outlook, Rex, SUMMARY_FUEL, Summaries,
};

/// What this computer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    pub rex: Rex,
    /// The system starts the daemon when the person logs in.
    pub service: bool,
    /// Vapor has a login. The daemon says that too, but only while it runs.
    pub login: bool,
    pub clients: Vec<(Client, Found)>,
}

/// Whether somebody is signed in to a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    NotInstalled,
    /// The client hasn't answered so far.
    Asking,
    SignedOut,
    SignedIn,
}

/// Something to install that Vapor needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Rex,
    Client(Client),
}

/// What only a program on this computer can find out or do. Each call may take a while.
pub trait Computer: Debug + Send + Sync {
    /// Reports what is here, first what it knows at once, and then what the clients say.
    fn look(&self, report: &mut dyn FnMut(Here));
    /// Makes the service run, and gives Vapor the sign-ins that the last look found for these
    /// clients.
    fn add(&self, clients: &[Client]) -> Result<(), String>;
    /// Makes the service run, and opens this client's own sign-in in a pane.
    fn sign_in(&self, client: Client) -> Result<(), String>;
    /// Opens the page that says how to install it.
    fn show_page(&self, program: Program) -> Result<(), String>;
}

/// What keeps Vapor from opening sessions in Rex, and what the person does about it.
pub const fn rex_trouble(rex: Rex) -> Option<(&'static str, &'static str)> {
    match rex {
        Rex::Connected | Rex::Connecting => None,
        Rex::NotInstalled => Some((
            "Vapor opens each session in Rex, which isn't installed here.",
            "Get Rex from superlogical.com/rex, and run `vapor` in it.",
        )),
        Rex::NotRunning => Some((
            "Vapor opens each session in Rex, which isn't running.",
            "Open Rex, and run `vapor` in it.",
        )),
        Rex::TooOld => Some((
            "Vapor opens each session in Rex, and this one is too old for that.",
            "Update Rex, and open it again.",
        )),
    }
}

/// What a button or a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Add(Vec<Client>),
    SignIn(Client),
    Install(Program),
    Service,
    Look,
    Summaries(bool),
}

impl Act {
    /// Its words while it runs.
    fn running(&self) -> String {
        match self {
            Self::Add(clients) => format!("Adding {}", names(clients)),
            Self::SignIn(_) => "Opening the sign-in".into(),
            Self::Install(_) => "Opening the page".into(),
            Self::Service => "Installing the service".into(),
            Self::Look | Self::Summaries(_) => "Looking".into(),
        }
    }

    /// Names it from one frame to the next. A button that does something else is a new one.
    fn key(&self) -> String {
        format!("{self:?}")
    }
}

fn name(client: Client) -> &'static str {
    match client {
        Client::Claude => "Claude Code",
        other => other.name(),
    }
}

fn names(clients: &[Client]) -> String {
    match clients {
        [] => String::new(),
        [one] => name(*one).into(),
        [one, two] => format!("{} and {}", name(*one), name(*two)),
        [first, rest @ ..] => {
            let (last, middle) = rest.split_last().unwrap_or((first, &[]));
            let middle: String = middle.iter().map(|c| format!("{}, ", name(*c))).collect();
            format!("{}, {middle}and {}", name(*first), name(*last))
        }
    }
}

/// What the threads found out.
#[derive(Debug, Default)]
struct Local {
    here: Option<Here>,
    looking: bool,
    running: Option<Act>,
    /// What came of the last action, and whether it failed.
    said: Option<(bool, String)>,
    /// The person has its page open, so the next step is to look for it.
    page: Option<Program>,
}

/// The computer, and the call that draws the screen again.
#[derive(Clone)]
struct Setup(Arc<dyn Computer>, Arc<dyn Fn() + Send + Sync>);

impl Debug for Setup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Default)]
pub struct FirstRun {
    /// Absent when the daemon isn't one that Vapor may start.
    setup: Option<Setup>,
    local: Arc<Mutex<Local>>,
    /// The highlighted button or row.
    at: usize,
    /// The person said yes or no to summaries. The daemon learns it in a moment.
    answered: bool,
}

fn lock(local: &Mutex<Local>) -> MutexGuard<'_, Local> {
    local.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FirstRun {
    /// Starts to look at the computer. `wake` has to draw the screen again.
    pub fn new(computer: Arc<dyn Computer>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let part = Self {
            setup: Some(Setup(computer, Arc::new(wake))),
            ..Self::default()
        };
        part.look();
        part
    }

    /// Shows what a computer has, for tests and samples.
    pub fn showing(here: Here) -> Self {
        let part = Self::default();
        lock(&part.local).here = Some(here);
        part
    }

    fn look(&self) {
        let mut local = lock(&self.local);
        if let Some(setup) = &self.setup
            && !local.looking
            && local.running.is_none()
        {
            local.looking = true;
            let (setup, local) = (setup.clone(), self.local.clone());
            std::thread::spawn(move || {
                look(&setup, &local);
                lock(&local).looking = false;
            });
        }
    }

    fn act(&mut self, act: Act) -> Did {
        if let Act::Summaries(on) = act {
            self.answered = true;
            return Did::And(Then::Ask(HomeRequest::Summaries { on }));
        }
        let mut now = lock(&self.local);
        let Some(setup) = self.setup.clone().filter(|_| now.running.is_none()) else {
            return Did::Done;
        };
        (now.running, now.said, now.page) = (Some(act.clone()), None, None);
        let local = self.local.clone();
        std::thread::spawn(move || {
            let came = run(&*setup.0, &act);
            look(&setup, &local);
            let mut now = lock(&local);
            now.running = None;
            match (came, act) {
                (Ok(words), act) => {
                    now.said = words.map(|words| (false, words));
                    now.page = match act {
                        Act::Install(program) => Some(program),
                        _ => None,
                    };
                }
                (Err(words), _) => now.said = Some((true, words)),
            }
            drop(now);
            setup.1();
        });
        Did::Done
    }
}

fn look(setup: &Setup, local: &Mutex<Local>) {
    setup.0.look(&mut |here| {
        let mut now = lock(local);
        // Someone who was signed in a moment ago still is until the client says otherwise.
        let old = now.here.take();
        let kept = |client| {
            let mut old = old.iter().flat_map(|old| &old.clients);
            old.find(|(c, found)| *c == client && *found != Found::NotInstalled)
                .map(|(_, found)| *found)
        };
        let clients = here.clients.into_iter().map(|(client, found)| match found {
            Found::Asking => (client, kept(client).unwrap_or(found)),
            found => (client, found),
        });
        now.here = Some(Here {
            clients: clients.collect(),
            ..here
        });
        drop(now);
        setup.1();
    });
}

/// Does it, and returns what the person has to know then.
fn run(computer: &dyn Computer, act: &Act) -> Result<Option<String>, String> {
    match act {
        Act::Add(clients) => computer.add(clients).map(|()| None),
        Act::Service => computer.add(&[]).map(|()| None),
        Act::SignIn(client) => computer.sign_in(*client).map(|()| {
            let client = name(*client);
            Some(format!("Sign in to {client} in the pane that opened."))
        }),
        Act::Install(program) => computer.show_page(*program).map(|()| match program {
            Program::Rex => None,
            Program::Client(client) => Some(format!(
                "Install {} as its page says, then press Enter here.",
                name(*client)
            )),
        }),
        Act::Look | Act::Summaries(_) => Ok(None),
    }
}

// ---- The rows ----

/// Something to press: what it does, its row, and its piece when it is a button.
struct Stop {
    act: Act,
    line: usize,
    button: Option<usize>,
}

struct Page<'a> {
    cx: &'a Cx,
    running: Option<&'a Act>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
}

impl Page<'_> {
    fn words(&mut self, tone: Tone, words: &str) {
        let rows = wrap(words, self.cx.width.into(), 0).into_iter();
        self.lines
            .extend(rows.map(|row| Line::new("words", vec![Piece::new(tone, row)])));
    }

    /// A phone gets a blank row under each thing to press, for the thumb.
    fn pressed(&mut self, line: Line) {
        self.lines.push(line);
        if self.cx.narrow() {
            self.lines.push(Line::blank());
        }
    }

    fn button(&mut self, act: Act, label: &str) {
        self.buttons(vec![(act, label.into())]);
    }

    /// Buttons next to each other, or below each other on a phone.
    fn buttons(&mut self, buttons: Vec<(Act, String)>) {
        let mut line = Line::default();
        for (act, label) in buttons {
            let key = act.key();
            let label = match self.running {
                Some(running) if *running == act => act.running(),
                _ => label,
            };
            if line.left.is_empty() {
                line.key.clone_from(&key);
            } else if self.cx.narrow() {
                let new = Line::new(&key, Vec::new());
                self.pressed(std::mem::replace(&mut line, new));
            } else {
                line.left.push(Piece::new(Tone::Text, "  "));
            }
            self.stops.push(Stop {
                act,
                line: self.lines.len(),
                button: Some(line.left.len()),
            });
            line.left
                .push(Piece::tap(Tone::Text, format!(" {label} "), key));
        }
        self.pressed(line);
    }

    /// A client, what Vapor knows about it, and what the person can do.
    fn client(&mut self, client: Client, found: Found, page_open: bool) {
        let (state, act, word) = match found {
            Found::NotInstalled if page_open => ("not installed", Some(Act::Look), "Look again"),
            Found::NotInstalled => (
                "not installed",
                Some(Act::Install(Program::Client(client))),
                "Install",
            ),
            Found::Asking => ("checking", None, ""),
            Found::SignedOut => ("not signed in", Some(Act::SignIn(client)), "Sign in"),
            Found::SignedIn => ("signed in", Some(Act::Add(vec![client])), "Add"),
        };
        let left = vec![
            Piece::new(Tone::Text, format!("{:<13}", name(client))),
            Piece::new(Tone::Dim, state),
        ];
        let mut line = Line::new(name(client), left);
        if let Some(act) = act {
            let word = match self.running {
                Some(running) if *running == act => act.running(),
                _ => word.into(),
            };
            line.right = vec![Piece::new(Tone::Text, word)];
            line.tap = Some(Tap(act.key()));
            self.stops.push(Stop {
                act,
                line: self.lines.len(),
                button: None,
            });
        }
        self.pressed(line);
    }

    fn harnesses(&mut self, here: &Here, open: Option<Program>) {
        let with = |found| {
            let clients = here.clients.iter().filter(move |(_, f)| *f == found);
            clients.map(|(client, _)| *client).collect::<Vec<_>>()
        };
        let (signed_in, signed_out) = (with(Found::SignedIn), with(Found::SignedOut));
        let asking = !with(Found::Asking).is_empty();
        let start = match (signed_in.as_slice(), signed_out.first()) {
            ([], Some(_)) if !asking => "Sign in to a harness",
            ([], None) if !asking => "Install a harness",
            _ => "Add a harness",
        };
        self.words(Tone::Text, &format!("{start} to start your first session."));
        self.lines.push(Line::blank());
        match (signed_in.as_slice(), signed_out.first()) {
            _ if asking => {}
            ([], Some(client)) => {
                self.button(
                    Act::SignIn(*client),
                    &format!("Sign in to {}", name(*client)),
                );
                self.lines.push(Line::blank());
            }
            ([], None) => {}
            (clients, _) => {
                self.button(
                    Act::Add(clients.to_vec()),
                    &format!("Add {}", names(clients)),
                );
                self.lines.push(Line::blank());
            }
        }
        for (client, found) in &here.clients {
            self.client(*client, *found, open == Some(Program::Client(*client)));
        }
        if !here.service {
            self.lines.push(Line::blank());
            self.words(
                Tone::Dim,
                "Adding a harness starts a small Vapor service that runs while you are logged in \
                 to this computer.",
            );
        }
    }

    fn summaries(&mut self, home: &Home) {
        self.words(
            Tone::Text,
            "Should Vapor write a short summary of each part of a session?",
        );
        let mut payers = home.usage.logins.iter().filter(|login| {
            let away = matches!(login.state, LoginState::SignedOut | LoginState::OnHold { .. });
            login.client == Client::Claude && !away
        });
        let pays = match (payers.next(), payers.next()) {
            (Some(login), None) => format!("your login {} pays", login.name),
            _ => "your Claude logins pay".into(),
        };
        self.words(
            Tone::Dim,
            &format!(
                "You can read and search them in the list of sessions. Vapor sends text from the \
                 sessions of every client to Claude Sonnet, and {pays}: at most {SUMMARY_FUEL} \
                 cents a day at API prices."
            ),
        );
        self.lines.push(Line::blank());
        self.buttons(vec![
            (Act::Summaries(true), "Write summaries".into()),
            (Act::Summaries(false), "No".into()),
        ]);
    }

    /// Puts the highlight on this stop.
    fn mark(&mut self, at: usize) {
        if let Some(stop) = self.stops.get(at.min(self.stops.len().saturating_sub(1))) {
            let line = &mut self.lines[stop.line];
            line.marked = true;
            if let Some(Piece::Text { tone, .. }) = stop.button.and_then(|n| line.left.get_mut(n)) {
                *tone = Tone::On;
            }
        }
    }
}

impl FirstRun {
    /// Runs `with` on the rows of the one thing that is next.
    fn page<T>(&self, home: &Home, cx: &Cx, with: impl FnOnce(Page<'_>) -> T) -> T {
        let local = lock(&self.local);
        let mut page = Page {
            cx,
            running: local.running.as_ref(),
            lines: Vec::new(),
            stops: Vec::new(),
        };
        let here = local.here.as_ref();
        let rex = match (home.rex, here) {
            (Rex::Connecting, Some(here)) => here.rex,
            (rex, _) => rex,
        };
        // Version 0 is no answer of the daemon's, so then this computer decides.
        let new = home.usage.outlook == Outlook::NotSetUp
            && (home.version > 0 || here.is_some_and(|here| !here.login));
        if let Some((says, then)) = rex_trouble(rex) {
            page.words(Tone::Text, says);
            page.words(Tone::Dim, then);
            page.lines.push(Line::blank());
            if rex == Rex::NotInstalled && local.page != Some(Program::Rex) {
                page.button(Act::Install(Program::Rex), "Get Rex");
            } else {
                page.button(Act::Look, "Look again");
            }
        } else if new {
            if let Some(here) = here {
                page.harnesses(here, local.page);
            }
        } else if here.is_some_and(|here| !here.service) {
            page.words(
                Tone::Text,
                "Vapor needs a small service that runs while you are logged in to this computer.",
            );
            page.lines.push(Line::blank());
            page.button(Act::Service, "Install the service");
        } else if home.summaries == Summaries::NotAsked && !self.answered {
            page.summaries(home);
        }
        if let Some((failed, words)) = &local.said
            && !page.lines.is_empty()
        {
            page.lines.push(Line::blank());
            page.words(if *failed { Tone::Low } else { Tone::Text }, words);
        }
        with(page)
    }

    fn stops(&self, home: &Home, cx: &Cx) -> Vec<Act> {
        self.page(home, cx, |page| {
            page.stops.into_iter().map(|stop| stop.act).collect()
        })
    }
}

impl Part for FirstRun {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        self.page(home, cx, |mut page| {
            if cx.focused {
                page.mark(self.at);
            }
            page.lines
        })
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let mut stops = self.stops(home, cx);
        let Some(last) = stops.len().checked_sub(1) else {
            return Did::Pass;
        };
        let at = self.at.min(last);
        self.at = match key.code {
            _ if key.ctrl || key.alt => return Did::Pass,
            Code::Enter => return self.act(stops.swap_remove(at)),
            Code::Up | Code::Left if at > 0 => at - 1,
            Code::Down | Code::Right if at < last => at + 1,
            Code::Left | Code::Right => at,
            _ => return Did::Pass,
        };
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        let mut stops = self.stops(home, cx);
        let Some(at) = stops.iter().position(|act| act.key() == tap.0) else {
            return Did::Done;
        };
        self.at = at;
        self.act(stops.swap_remove(at))
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        self.at = match from {
            From::Above => 0,
            From::Below => usize::MAX,
        };
        // Somebody may have signed in or installed something since the last look.
        if !self.stops(home, cx).is_empty() {
            self.look();
        }
    }

    fn reply(&mut self, reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        match reply {
            HomeReply::Refused { say, .. } => {
                self.answered = false;
                Did::And(Then::Say(say))
            }
            _ => Did::Done,
        }
    }
}
