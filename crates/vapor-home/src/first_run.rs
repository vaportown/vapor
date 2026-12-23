// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left to set up, one thing at a time: Rex, a first login, the service, whether Vapor
//! may write summaries, and a key in Rex. It confirms the key until the highlight leaves.
//!
//! Most of it has to work before the daemon ever ran. So this part asks the computer itself,
//! through [`Computer`], and never on the thread that draws.

use crate::view::{Code, Cx, Did, From, Key, Line, Part, Piece, Tap, Then, Tone, wrap};
use serde_json::json;
use std::fmt::{self, Debug};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use vapor_proto::home::{
    Client, Home, HomeReply, HomeRequest, LoginState, Outlook, Rex, SUMMARY_FUEL, Summaries,
};

/// What this computer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    pub rex: Rex,
    pub startup: Startup,
    /// Vapor has a login. The daemon says that too, but only while it runs.
    pub login: bool,
    pub clients: Vec<(Client, Found)>,
}

impl Here {
    /// Nothing is left that the person signs in to or installs.
    fn is_ready(&self) -> bool {
        self.login && self.startup != Startup::Install && rex_trouble(self.rex).is_none()
    }
}

/// How the daemon starts on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    Install,
    Automatic,
    Manual,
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

/// Something that Vapor needs and that the person installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Rex,
    Client(Client),
}

/// What only a program on this computer can find out or do. Each call may take a while.
pub trait Computer: Debug + Send + Sync {
    /// Reports what is here: first without waiting for the clients, and then with what they
    /// say. It looks again from time to time until `report` returns false, because the person
    /// signs in and installs things elsewhere.
    fn look(&self, report: &mut dyn FnMut(Here) -> bool);
    /// Makes the service run, and gives Vapor the sign-ins that the last look found for these
    /// clients.
    fn add(&self, clients: &[Client]) -> Result<(), String>;
    /// Makes the service run, and opens this client's own sign-in in a pane.
    fn sign_in(&self, client: Client) -> Result<(), String>;
    /// Opens the page that says how to install it.
    fn show_page(&self, program: Program) -> Result<(), String>;
    /// This screen runs in Rex, and Rex has no key that goes to it.
    fn lacks_key(&self) -> bool;
    /// Adds that key to the person's settings for Rex.
    fn add_key(&self) -> Result<(), String>;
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
            "Vapor opens each session in Rex, and this Rex is too old for that.",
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
    Summaries(bool),
    Key(bool),
}

impl Act {
    /// Does it, and returns what the person has to do then.
    fn run(&self, computer: &dyn Computer) -> Result<Option<String>, String> {
        match self {
            Self::Add(clients) => computer.add(clients).map(|()| None),
            Self::Service => computer.add(&[]).map(|()| None),
            Self::SignIn(client) => computer.sign_in(*client).map(|()| {
                let client = name(*client);
                Some(format!("Sign in to {client} in the pane that opened."))
            }),
            Self::Install(program) => computer.show_page(*program).map(|()| match program {
                Program::Rex => None,
                Program::Client(client) => Some(format!(
                    "Install {} as its page says, then come back here.",
                    name(*client)
                )),
            }),
            Self::Key(true) => computer.add_key().map(|()| None),
            Self::Key(false) | Self::Summaries(_) => Ok(None),
        }
    }

    /// Its words, or the words that say that it runs.
    fn words(&self, words: &str, running: Option<&Self>) -> String {
        if running != Some(self) {
            return words.into();
        }
        match self {
            Self::Add(clients) => format!("Adding {}…", names(clients)),
            Self::SignIn(_) | Self::Install(_) => "Opening…".into(),
            Self::Service => "Installing the service…".into(),
            Self::Key(_) => "Adding the key…".into(),
            Self::Summaries(_) => words.into(),
        }
    }

    /// Names it from one frame to the next, and in a tap.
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

/// `A`, `A and B`, or `A, B, and C`.
fn names(clients: &[Client]) -> String {
    let names: Vec<_> = clients.iter().map(|client| name(*client)).collect();
    match names.as_slice() {
        [first, second] => format!("{first} and {second}"),
        [first @ .., last] if !first.is_empty() => format!("{}, and {last}", first.join(", ")),
        names => names.concat(),
    }
}

/// What this part knows about the computer, and what it does there.
#[derive(Debug, Default)]
struct Local {
    here: Option<Here>,
    /// How many looks began. Only the newest one counts.
    looks: u64,
    running: Option<Act>,
    /// What came of the last action.
    said: Option<(Tone, String)>,
    /// Rex could have a key that goes to this screen.
    lacks_key: bool,
    /// This screen just added the key. An existing binding needs no announcement.
    added_key: bool,
}

impl Local {
    /// Takes in what a look found. A client that hasn't answered so far is what it was before.
    fn learn(&mut self, mut here: Here) {
        if let Some(old) = &self.here {
            for (client, found) in &mut here.clients {
                let before = old.clients.iter().find(|(c, _)| c == client);
                if let (Found::Asking, Some((_, before))) = (*found, before) {
                    *found = *before;
                }
            }
            if *old != here {
                // The last words were about how it was before.
                self.said = None;
            }
        }
        self.here = Some(here);
    }

    fn end(&mut self, came: Result<Option<String>, String>) {
        self.added_key = self.running.take() == Some(Act::Key(true)) && came.is_ok();
        if self.added_key {
            self.lacks_key = false;
        }
        self.said = match came {
            Ok(words) => words.map(|words| (Tone::Text, words)),
            Err(why) => Some((Tone::Low, why)),
        };
    }
}

fn lock(local: &Mutex<Local>) -> MutexGuard<'_, Local> {
    local.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `with`, unless the screen closed or a newer look began. Returns whether it did.
fn note(local: &Weak<Mutex<Local>>, look: u64, with: impl FnOnce(&mut Local)) -> bool {
    let Some(local) = local.upgrade() else {
        return false;
    };
    let mut now = lock(&local);
    let newest = now.looks == look;
    if newest {
        with(&mut now);
    }
    newest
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
    /// Absent in samples, which show a computer and never touch one.
    setup: Option<Setup>,
    local: Arc<Mutex<Local>>,
    /// The highlighted button or row.
    at: usize,
    /// The client in that row. The highlight stays with it when other rows come or go.
    on: Option<Client>,
    /// Some login was set up at the last change.
    set_up: bool,
    /// The person said yes or no to summaries. The daemon learns it in a moment.
    answered: bool,
    /// The person doesn't want the key in Rex.
    no_key: bool,
    /// Leaving setup dismisses the reminder even if another look reports the same daemon.
    saw_manual: bool,
}

impl FirstRun {
    /// Starts to look at the computer. `wake` has to draw the screen again.
    pub fn new(computer: Arc<dyn Computer>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let part = Self {
            setup: Some(Setup(computer, Arc::new(wake))),
            ..Self::default()
        };
        part.start(None);
        part
    }

    /// Shows what a computer has, for samples and tests.
    pub fn showing(here: Here) -> Self {
        let part = Self::default();
        lock(&part.local).here = Some(here);
        part
    }

    /// The same in a Rex without the key.
    pub fn without_key(here: Here) -> Self {
        let part = Self::showing(here);
        lock(&part.local).lacks_key = true;
        part
    }

    /// Does this, and looks at the computer again. Both take a while, so they get a thread.
    fn start(&self, act: Option<Act>) {
        let mut now = lock(&self.local);
        // An action ends with a look of its own.
        let free = now.running.is_none();
        let Some(Setup(computer, wake)) = self.setup.clone().filter(|_| free) else {
            return;
        };
        now.looks += 1;
        let number = now.looks;
        if act.is_some() {
            (now.running, now.said) = (act.clone(), None);
        }
        let local = Arc::downgrade(&self.local);
        std::thread::spawn(move || {
            let mut came = act.map(|act| act.run(&*computer));
            let mut ready = false;
            computer.look(&mut |here| {
                ready = here.is_ready();
                let newest = note(&local, number, |now| {
                    now.learn(here);
                    if let Some(came) = came.take() {
                        now.end(came);
                    }
                });
                if newest {
                    wake();
                }
                newest && !ready
            });
            if ready {
                let lacks_key = computer.lacks_key();
                if note(&local, number, |now| now.lacks_key = lacks_key) {
                    wake();
                }
            }
        });
    }

    fn act(&mut self, act: Act) -> Did {
        match act {
            Act::Summaries(on) => {
                self.answered = true;
                return Did::And(Then::Ask(HomeRequest::Summaries { on }));
            }
            Act::Key(false) => {
                self.no_key = true;
                lock(&self.local).said = None;
            }
            act => self.start(Some(act)),
        }
        Did::Done
    }

    /// Runs `with` on the rows of the one thing that is next.
    fn page<T>(&self, home: &Home, cx: &Cx, with: impl FnOnce(Page<'_>) -> T) -> T {
        let local = lock(&self.local);
        let here = local.here.as_ref();
        let mut page = Page {
            cx,
            running: local.running.as_ref(),
            lines: Vec::new(),
            stops: Vec::new(),
        };
        let rex = match (home.rex, here) {
            (Rex::Connecting, Some(here)) => here.rex,
            (rex, _) => rex,
        };
        // Before the daemon answers, its empty state says that no login is set up.
        let new = !is_set_up(home) && here.is_some_and(|here| !here.login);
        if let Some((says, then)) = rex_trouble(rex) {
            page.words(Tone::Text, says);
            page.words(Tone::Dim, then);
            if rex == Rex::NotInstalled {
                page.gap();
                page.buttons(&[(Act::Install(Program::Rex), "Get Rex")]);
            }
        } else if let Some(here) = here.filter(|_| new) {
            page.first_login(here);
        } else if here.is_some_and(|here| here.startup == Startup::Install) {
            page.words(
                Tone::Text,
                "Vapor needs a small service that runs while you are logged in to this computer.",
            );
            page.gap();
            page.buttons(&[(Act::Service, "Install the service")]);
        } else if home.summaries == Summaries::NotAsked && !self.answered {
            page.summaries(home);
        } else if is_set_up(home) && local.lacks_key && !self.no_key {
            page.words(
                Tone::Text,
                "Should Cmd+J bring you to Vapor from anywhere in Rex?",
            );
            page.words(
                Tone::Dim,
                "Vapor adds this key to your Rex settings. Option+Cmd+[ takes you back, and Rex \
                 has that key already.",
            );
            page.gap();
            page.buttons(&[(Act::Key(true), "Add the key"), (Act::Key(false), "No")]);
        } else if is_set_up(home) && local.added_key && cx.focused {
            page.words(Tone::Text, "Cmd+J opens Vapor.");
        }
        if !self.saw_manual
            && here.is_some_and(|here| here.startup == Startup::Manual)
            && rex_trouble(rex).is_none()
            && (new || cx.focused)
        {
            page.gap();
            page.words(
                Tone::Dim,
                "After you restart this computer, start Vapor's daemon again.",
            );
        }
        // A failed reload can leave the key in the file and hide the question.
        // The person still needs the instructions for removing those lines.
        if let Some((tone, words)) = &local.said {
            page.gap();
            page.words(*tone, words);
        }
        with(page)
    }

    /// What there is to press, and which one has the highlight.
    fn stops(&self, home: &Home, cx: &Cx) -> (Vec<Stop>, usize) {
        self.page(home, cx, |page| {
            let at = self.stand(&page.stops);
            (page.stops, at)
        })
    }

    fn stand(&self, stops: &[Stop]) -> usize {
        let on = |stop: &Stop| stop.client.is_some() && stop.client == self.on;
        let last = stops.len().saturating_sub(1);
        stops.iter().position(on).unwrap_or(self.at.min(last))
    }
}

fn is_set_up(home: &Home) -> bool {
    home.usage.outlook != Outlook::NotSetUp
}

/// Something to press: its row, and its piece when it is a button or else its client.
struct Stop {
    act: Act,
    line: usize,
    button: Option<usize>,
    client: Option<Client>,
}

struct Page<'a> {
    cx: &'a Cx,
    running: Option<&'a Act>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
}

impl Page<'_> {
    fn gap(&mut self) {
        if self.lines.last().is_some_and(|line| !line.key.is_empty()) {
            self.lines.push(Line::blank());
        }
    }

    fn words(&mut self, tone: Tone, words: &str) {
        for row in wrap(words, self.cx.width.into(), 0) {
            let line = Line::new("words", vec![Piece::new(tone, row)]);
            self.lines.push(line);
        }
    }

    /// Buttons next to each other. A phone gets one to a row, with space for the thumb.
    fn buttons(&mut self, buttons: &[(Act, &str)]) {
        for (n, (act, label)) in buttons.iter().enumerate() {
            let key = act.key();
            let label = format!(" {} ", act.words(label, self.running));
            let pill = Piece::tap(Tone::Text, label, key.clone());
            match self.lines.last_mut() {
                Some(line) if n > 0 && !self.cx.narrow() => {
                    line.left.extend([Piece::new(Tone::Text, "  "), pill]);
                }
                _ => {
                    if n > 0 {
                        self.gap();
                    }
                    self.lines.push(Line::new(key, vec![pill]));
                }
            }
            let line = self.lines.len() - 1;
            self.stops.push(Stop {
                act: act.clone(),
                line,
                button: Some(self.lines[line].left.len() - 1),
                client: None,
            });
        }
    }

    /// A client, what Vapor knows about it, and what the person can do.
    fn client(&mut self, client: Client, found: Found) {
        let (state, act, word) = match found {
            Found::NotInstalled => {
                let install = Act::Install(Program::Client(client));
                ("not installed", Some(install), "Install")
            }
            Found::Asking => ("", None, ""),
            Found::SignedOut => ("not signed in", Some(Act::SignIn(client)), "Sign in"),
            Found::SignedIn => ("signed in", Some(Act::Add(vec![client])), "Add"),
        };
        let left = vec![
            Piece::new(Tone::Text, format!("{:<13}", name(client))),
            Piece::new(Tone::Dim, state),
        ];
        let mut line = Line::new(name(client), left);
        if let Some(act) = act {
            line.right = vec![Piece::new(Tone::Text, act.words(word, self.running))];
            line.tap = Some(Tap(act.key()));
            self.stops.push(Stop {
                act,
                line: self.lines.len(),
                button: None,
                client: Some(client),
            });
        }
        self.lines.push(line);
        if self.cx.narrow() {
            self.gap();
        }
    }

    fn first_login(&mut self, here: &Here) {
        let with = |found: Found| {
            let clients = here.clients.iter().filter(move |(_, f)| *f == found);
            clients.map(|(client, _)| *client).collect::<Vec<_>>()
        };
        self.words(Tone::Text, "Add a login to start your first session.");
        self.gap();
        let (signed_in, signed_out) = (with(Found::SignedIn), with(Found::SignedOut));
        if !with(Found::Asking).is_empty() {
            self.words(Tone::Dim, "Looking for your sign-ins…");
        } else if !signed_in.is_empty() {
            let label = format!("Add {}", names(&signed_in));
            self.buttons(&[(Act::Add(signed_in), label.as_str())]);
        } else if let Some(client) = signed_out.first() {
            let label = format!("Sign in to {}", name(*client));
            self.buttons(&[(Act::SignIn(*client), label.as_str())]);
        }
        self.gap();
        for (client, found) in &here.clients {
            self.client(*client, *found);
        }
        if here.startup == Startup::Install {
            self.gap();
            self.words(
                Tone::Dim,
                "Adding a login starts a small Vapor service that runs while you are logged in \
                 to this computer.",
            );
        }
    }

    fn summaries(&mut self, home: &Home) {
        let first = self.lines.len();
        self.words(
            Tone::Text,
            "Should Vapor write a short summary of each part of a session?",
        );
        let mut payers = home.usage.logins.iter().filter(|login| {
            let away = matches!(
                login.state,
                LoginState::SignedOut | LoginState::OnHold { .. }
            );
            login.client == Client::Claude && !away
        });
        let pays = match (payers.next(), payers.next()) {
            (Some(login), None) => format!("your Claude login {} pays", login.name),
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
        self.gap();
        self.buttons(&[
            (Act::Summaries(true), "Write summaries"),
            (Act::Summaries(false), "No"),
        ]);
        // The two taps differ, but both answer the same question at the same price.
        for line in &mut self.lines[first..] {
            if !line.key.is_empty() {
                line.key = "summaries".into();
                line.asks = true;
            }
        }
    }

    /// Puts the highlight on this stop, or on the first row when there is nothing to press.
    fn mark(&mut self, at: usize) {
        let stop = self.stops.get(at);
        let (row, button) = stop.map_or((0, None), |stop| (stop.line, stop.button));
        if let Some(line) = self.lines.get_mut(row) {
            line.marked = true;
            if let Some(Piece::Text { tone, .. }) = button.and_then(|n| line.left.get_mut(n)) {
                *tone = Tone::On;
            }
        }
    }
}

impl Part for FirstRun {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        self.page(home, cx, |mut page| {
            if cx.focused {
                page.mark(self.stand(&page.stops));
            }
            page.lines
        })
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let (mut stops, at) = self.stops(home, cx);
        let Some(last) = stops.len().checked_sub(1) else {
            return Did::Pass;
        };
        self.at = match key.code {
            _ if key.ctrl || key.alt => return Did::Pass,
            Code::Enter => return self.act(stops.swap_remove(at).act),
            // Tab goes around. A single button leaves it to the prompt.
            Code::Tab if last > 0 && key.shift => at.checked_sub(1).unwrap_or(last),
            Code::Tab if last > 0 => (at + 1) % (last + 1),
            Code::Up | Code::Left if at > 0 => at - 1,
            Code::Down | Code::Right if at < last => at + 1,
            Code::Left | Code::Right => at,
            _ => return Did::Pass,
        };
        self.on = stops[self.at].client;
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        let (mut stops, _) = self.stops(home, cx);
        match stops.iter().position(|stop| stop.act.key() == tap.0) {
            Some(at) => {
                let stop = stops.swap_remove(at);
                (self.at, self.on) = (at, stop.client);
                self.act(stop.act)
            }
            None => Did::Done,
        }
    }

    fn enter(&mut self, from: From, _home: &Home, _cx: &Cx) {
        self.on = None;
        self.at = match from {
            From::Above => 0,
            From::Below => usize::MAX,
        };
        // Whoever comes back may have signed in or installed something meanwhile.
        let here = lock(&self.local).here.clone();
        if here.is_some_and(|here| !here.is_ready()) {
            self.start(None);
        }
    }

    fn leave(&mut self) {
        let mut local = lock(&self.local);
        local.added_key = false;
        local.said = None;
        if local
            .here
            .as_ref()
            .is_some_and(|here| here.startup == Startup::Manual)
        {
            self.saw_manual = true;
        }
    }

    fn changed(&mut self, home: &Home, _cx: &Cx) {
        if std::mem::replace(&mut self.set_up, is_set_up(home)) != self.set_up {
            // The last words were about the first login.
            lock(&self.local).said = None;
            if !self.set_up {
                // What the computer said about the login that is gone is out of date.
                self.start(None);
            }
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

    fn save(&self) -> serde_json::Value {
        // Nobody is asked twice.
        self.no_key.then(|| json!({"no_key": true})).into()
    }

    fn restore(&mut self, saved: serde_json::Value) {
        self.no_key = saved["no_key"] == true;
    }
}

#[cfg(test)]
mod tests;
