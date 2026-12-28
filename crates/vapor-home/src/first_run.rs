// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left to set up, one thing at a time: Rex, a login or connection, the service, what Vapor does
//! by itself, a key in Rex, and Remote Control in Rex. Confirmations stay until the highlight
//! leaves.
//!
//! Most of it has to work before the daemon ever ran. So this part asks the computer itself,
//! through [`Computer`], and never on the thread that draws.

use crate::fit::Token;
use crate::guide::{self, Topic as GuideTopic};
use crate::layout::is_blank;
use crate::settings::{self, Chosen, Item, List, What};
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, From, Head, Key, Line, Part, Piece, Tap, Then, Tone, Which,
    wrap,
};
use std::fmt::{self, Debug};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use vapor_proto::home::{Client, Home, HomeReply, Outlook, Rex, Secs};
use vapor_proto::settings::Setting;

/// What this computer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    pub rex: Rex,
    pub startup: Startup,
    /// A login or a named connection is set up, even if the daemon isn't running.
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

/// A page the person can open from Vapor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Rex,
    Client(Client),
    BugReport,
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
    /// Opens an installation guide or an issue draft in the person's browser.
    fn show_page(&self, program: Program) -> Result<(), String>;
    /// This screen runs in Rex, and Rex has no key that goes to it.
    fn lacks_key(&self) -> bool;
    /// Adds that key to the person's settings for Rex.
    fn add_key(&self) -> Result<(), String>;
    /// Whether Rex's app lets Vapor switch groups. `None` outside Rex or when Rex didn't answer.
    fn remote_control(&self) -> Option<bool> {
        None
    }
    /// Whether this computer can show a non-blocking floating macOS setup guide.
    fn can_guide(&self) -> bool {
        false
    }
    /// Opens a non-blocking floating setup guide for `topic`.
    fn open_guide(&self, _topic: GuideTopic) -> Result<Option<guide::Handle>, String> {
        Ok(None)
    }
}

/// What keeps Vapor from opening sessions in Rex, and what the person does about it.
pub const fn rex_trouble(rex: Rex) -> Option<(&'static str, &'static str)> {
    match rex {
        Rex::Connected | Rex::Connecting => None,
        Rex::NotInstalled => Some((
            "Rex isn't installed here.",
            "Get Rex from superlogical.com/rex, and run `vapor` in it.",
        )),
        Rex::NotRunning => Some(("Rex isn't running.", "Open Rex, and run `vapor` in it.")),
        Rex::TooOld => Some((
            "Vapor needs a newer Rex to open sessions.",
            "Update Rex, then open it again.",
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
    /// Turns this item of the list.
    Turn(Item),
    /// Keeps the list as it stands there.
    Keep,
    /// Opens the list again.
    Review,
    Key(bool),
    ShowGuide,
    RemoteControl(bool),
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
                Program::Rex | Program::BugReport => None,
                Program::Client(client) => Some(format!(
                    "Install {} as its page says, then come back here.",
                    name(*client)
                )),
            }),
            Self::Key(true) => computer.add_key().map(|()| None),
            Self::ShowGuide => Ok(None),
            Self::RemoteControl(true) => match computer.remote_control() {
                Some(true) => Ok(None),
                Some(false) => Err(
                    "Remote Control is still off in Rex. Turn it on under Settings > General."
                        .into(),
                ),
                None => Err("Rex didn't answer. Try again.".into()),
            },
            Self::Key(false)
            | Self::RemoteControl(false)
            | Self::Turn(_)
            | Self::Keep
            | Self::Review => Ok(None),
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
            Self::ShowGuide => "Opening guide…".into(),
            Self::RemoteControl(_) => "Checking…".into(),
            Self::Turn(_) | Self::Keep | Self::Review => words.into(),
        }
    }

    /// What the last row of the screen says while this has the highlight.
    fn foot(&self, cx: &Cx, collapsed: bool) -> Foot {
        let (words, short) = match self {
            Self::Turn(item) => return item.foot(collapsed, cx),
            Self::Add(_) => ("add", "add"),
            Self::SignIn(_) => ("sign in", "sign in"),
            Self::Install(_) => ("open its page", "open"),
            Self::Service => ("install", "install"),
            Self::Keep => ("keep these", "keep"),
            Self::Review => ("open", "open"),
            Self::Key(true) => ("add the key", "add"),
            Self::Key(false) => ("leave Rex as it is", "no"),
            Self::ShowGuide => ("show floating guide", "guide"),
            Self::RemoteControl(true) => ("check again", "check"),
            Self::RemoteControl(false) => ("skip for now", "skip"),
        };
        let later = Token::new(Tone::Dim, "Change them here, or later in Settings.")
            .or(20, "Change them later in Settings.")
            .or(25, "");
        Foot {
            left: Vec::from_iter((*self == Self::Keep).then_some(later)),
            right: settings::enter(words, short, cx),
        }
    }

    /// Names it from one frame to the next, and in a tap.
    fn key(&self) -> String {
        match self {
            Self::Turn(item) => item.what.name().into(),
            act => format!("{act:?}"),
        }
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
    /// Rex's app refuses requests because Remote Control is off.
    lacks_remote_control: bool,
    /// The person dismissed the Remote Control reminder, mirrored here for background checks.
    no_remote_control: bool,
    /// This screen just saw Remote Control turn on.
    enabled_remote_control: bool,
    /// This computer can show a non-blocking macOS floating setup guide.
    can_guide: bool,
    /// Generation counter for the floating guide lifecycle, independent of `looks`.
    guide_gen: u64,
    /// Active floating guide panel, closed automatically when the step ends or Vapor exits.
    guide: Option<guide::Handle>,
}

impl Local {
    fn close_guide(&mut self) {
        self.guide_gen += 1;
        if let Some(mut handle) = self.guide.take() {
            handle.close();
        }
    }

    fn finish_guide(&mut self, summary: &str) {
        self.guide_gen += 1;
        if let Some(mut handle) = self.guide.take() {
            handle.finish(summary);
        }
    }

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
        let ran = self.running.take();
        self.added_key = ran == Some(Act::Key(true)) && came.is_ok();
        if self.added_key {
            self.lacks_key = false;
        }
        self.enabled_remote_control = ran == Some(Act::RemoteControl(true)) && came.is_ok();
        if self.enabled_remote_control {
            self.lacks_remote_control = false;
            self.finish_guide("Remote Control is on");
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

/// What the daemon said at the last change. A screen that opens shows an earlier state until
/// then, and nobody is asked because of that one.
#[derive(Debug, Clone, Copy)]
struct Facts {
    rex: Rex,
    /// A login or connection is set up, or the connection list needs repair.
    set_up: bool,
    /// The daemon sent settings rows that setup can edit.
    has_settings: bool,
    /// Nobody kept or changed the list of what Vapor does by itself.
    asks: bool,
}

impl Facts {
    fn of(home: &Home) -> Self {
        Self {
            rex: home.rex,
            set_up: home.usage.outlook != Outlook::NotSetUp || crate::picker::has_connections(home),
            has_settings: !home.settings.rows.is_empty(),
            asks: !home.settings.confirmed && !home.settings.rows.is_empty(),
        }
    }
}

impl Default for Facts {
    fn default() -> Self {
        Self::of(&Home::empty())
    }
}

/// The one thing that is next.
enum Next<'a> {
    Rex(Rex),
    Login(&'a Here),
    Service,
    /// What Vapor does by itself.
    List,
    Key,
    /// The key is there.
    Added,
    RemoteControl,
    /// Remote Control is on.
    RemoteControlEnabled,
    Nothing,
}

#[derive(Debug, Default)]
pub struct FirstRun {
    /// Absent in samples, which show a computer and never touch one.
    setup: Option<Setup>,
    local: Arc<Mutex<Local>>,
    /// The highlighted button or row.
    at: usize,
    /// The name of that row. The highlight stays with it when other rows come or go.
    on: Option<String>,
    facts: Facts,
    /// What the person changed in the list. It is this screen's alone until they keep it.
    chosen: Chosen,
    /// The person went on without an answer. The list waits as a single row.
    closed: bool,
    /// The daemon has the list, and hasn't answered so far.
    sent: bool,
    /// It has saved the list. Its state says so in a moment.
    kept: bool,
    /// Settings reopened setup. `Some(true)` means setup was already confirmed, so only edits
    /// are saved; `Some(false)` confirms setup on Keep these.
    review: Option<bool>,
    /// The person doesn't want the key in Rex.
    no_key: bool,
    /// The person dismissed the Remote Control reminder.
    no_remote_control: bool,
    /// Leaving setup dismisses the reminder even if another look reports the same daemon.
    saw_manual: bool,
    /// Last `cx.now` when terminal focus-return triggered a silent re-check.
    last_focus_check: Option<Secs>,
}

impl Drop for FirstRun {
    fn drop(&mut self) {
        let mut local = lock(&self.local);
        local.looks += 1;
        local.close_guide();
    }
}

/// Minimum seconds between focus-return background checks.
const FOCUS_RECHECK_COOLDOWN: Secs = 2;
/// How often the floating guide watcher checks whether Remote Control turned on.
const GUIDE_POLL_EVERY: Duration = Duration::from_millis(1500);
/// Upper bound on floating guide polling iterations (~5 minutes).
const GUIDE_POLL_MAX: usize = 200;

impl FirstRun {
    /// Starts to look at the computer. `wake` has to draw the screen again.
    pub fn new(computer: Arc<dyn Computer>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let can_guide = computer.can_guide();
        let mut part = Self::default();
        part.setup = Some(Setup(computer, Arc::new(wake)));
        lock(&part.local).can_guide = can_guide;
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

    /// The same in a Rex with Remote Control turned off.
    pub fn without_remote_control(here: Here) -> Self {
        let part = Self::showing(here);
        lock(&part.local).lacks_remote_control = true;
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
        let checked_remote = matches!(act, Some(Act::RemoteControl(true)));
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
                let skip_remote = checked_remote
                    || local
                        .upgrade()
                        .is_none_or(|local| lock(&local).no_remote_control);
                let remote = (!skip_remote).then(|| computer.remote_control()).flatten();
                if note(&local, number, |now| {
                    now.lacks_key = lacks_key;
                    if let Some(on) = remote {
                        if now.lacks_remote_control && on {
                            now.said = None;
                            now.enabled_remote_control = true;
                            now.finish_guide("Remote Control is on");
                        }
                        now.lacks_remote_control = !on;
                    }
                }) {
                    wake();
                }
            }
        });
    }

    /// Launches the floating macOS guide beside Rex and polls gently until Remote Control turns on,
    /// the card is dismissed, or the user leaves the step.
    fn start_guide(&self) {
        let Some(Setup(computer, wake)) = self.setup.clone() else {
            return;
        };
        let guide_gen = {
            let mut now = lock(&self.local);
            if now.running.is_some() {
                return;
            }
            now.close_guide();
            now.running = Some(Act::ShowGuide);
            now.said = None;
            now.guide_gen
        };
        let local = Arc::downgrade(&self.local);
        std::thread::spawn(move || {
            let opened = computer.open_guide(GuideTopic::RexRemoteControl);
            let keep_polling = match opened {
                Ok(mut handle) => {
                    let has_handle = handle.is_some();
                    let still_current = local.upgrade().is_some_and(|local| {
                        let mut now = lock(&local);
                        if now.guide_gen != guide_gen {
                            return false;
                        }
                        if now.running == Some(Act::ShowGuide) {
                            now.running = None;
                        }
                        now.guide = handle.take();
                        now.said = Some((
                            Tone::Dim,
                            "Floating guide opened beside Rex. This clears automatically once \
                             Remote Control is on."
                                .into(),
                        ));
                        true
                    });
                    if let Some(mut stale) = handle {
                        stale.close();
                    }
                    if still_current {
                        wake();
                    }
                    still_current && has_handle
                }
                Err(why) => {
                    let still_current = local.upgrade().is_some_and(|local| {
                        let mut now = lock(&local);
                        if now.guide_gen != guide_gen {
                            return false;
                        }
                        if now.running == Some(Act::ShowGuide) {
                            now.running = None;
                        }
                        now.said = Some((Tone::Low, why));
                        true
                    });
                    if still_current {
                        wake();
                    }
                    false
                }
            };
            if !keep_polling {
                return;
            }
            for _ in 0..GUIDE_POLL_MAX {
                std::thread::sleep(GUIDE_POLL_EVERY);
                let still_active = local.upgrade().is_some_and(|local| {
                    let mut now = lock(&local);
                    now.guide_gen == guide_gen
                        && now.lacks_remote_control
                        && !now.no_remote_control
                        && now.guide.as_mut().is_some_and(guide::Handle::is_open)
                });
                if !still_active {
                    return;
                }
                if computer.remote_control() == Some(true) {
                    let updated = local.upgrade().is_some_and(|local| {
                        let mut now = lock(&local);
                        if now.guide_gen != guide_gen
                            || now.no_remote_control
                            || !now.lacks_remote_control
                        {
                            return false;
                        }
                        now.lacks_remote_control = false;
                        now.enabled_remote_control = true;
                        now.said = None;
                        now.finish_guide("Remote Control is on");
                        true
                    });
                    if updated {
                        wake();
                    }
                    return;
                }
            }
        });
    }

    /// Silently checks Remote Control when the user returns focus to Vapor. Never flashes an error
    /// if the setting is still off.
    fn check_remote_silently(&self) {
        let Some(Setup(computer, wake)) = self.setup.clone() else {
            return;
        };
        let number = {
            let now = lock(&self.local);
            if now.running.is_some() || now.no_remote_control || !now.lacks_remote_control {
                return;
            }
            now.looks
        };
        let local = Arc::downgrade(&self.local);
        std::thread::spawn(move || {
            if computer.remote_control() == Some(true)
                && note(&local, number, |now| {
                    if !now.no_remote_control && now.lacks_remote_control {
                        now.lacks_remote_control = false;
                        now.enabled_remote_control = true;
                        now.said = None;
                        now.finish_guide("Remote Control is on");
                    }
                })
            {
                wake();
            }
        });
    }

    fn act(&mut self, act: Act, home: &Home) -> Did {
        match act {
            // The daemon has the list as it stands there.
            Act::Turn(_) | Act::Keep if self.sent => {}
            Act::Turn(item) => {
                self.chosen.turn(&item);
                if self.review == Some(true) {
                    self.chosen.drop_unchanged(&home.settings);
                }
            }
            Act::Keep => {
                let confirmed = self.review == Some(true);
                if confirmed && self.chosen == Chosen::default() {
                    return Did::And(Then::Focus(Which::Prompt));
                }
                self.sent = true;
                let list = self.list(home);
                return Did::And(Then::Ask(self.chosen.ask(&list.items, !confirmed)));
            }
            Act::Review => {
                self.closed = false;
                self.on = None;
            }
            Act::Key(false) => {
                self.no_key = true;
                self.at = 0;
                self.on = None;
                lock(&self.local).said = None;
            }
            Act::ShowGuide => self.start_guide(),
            Act::RemoteControl(false) => {
                self.no_remote_control = true;
                self.at = 0;
                self.on = None;
                let mut local = lock(&self.local);
                local.looks += 1;
                local.no_remote_control = true;
                local.added_key = false;
                local.enabled_remote_control = false;
                local.close_guide();
                if matches!(
                    local.running,
                    Some(Act::RemoteControl(true) | Act::ShowGuide)
                ) {
                    local.running = None;
                }
                local.said = None;
            }
            act => self.start(Some(act)),
        }
        Did::Done
    }

    fn list(&self, home: &Home) -> List {
        List::for_home(&Setting::FIRST_RUN, home, &self.chosen)
    }

    fn next<'a>(&self, local: &'a Local, facts: Facts) -> Next<'a> {
        let here = local.here.as_ref();
        let rex = match (facts.rex, here) {
            (Rex::Connecting, Some(here)) => here.rex,
            (rex, _) => rex,
        };
        // These make the service run, and look at the computer again when they are done.
        let starts = matches!(local.running, Some(Act::Add(_) | Act::SignIn(_)));
        match here {
            _ if self.review.is_some() && facts.has_settings => Next::List,
            _ if rex_trouble(rex).is_some() => Next::Rex(rex),
            // Before the daemon answers, its empty state says that no login is set up.
            Some(here) if !facts.set_up && !here.login => Next::Login(here),
            Some(here) if here.startup == Startup::Install && !starts => Next::Service,
            _ if !facts.set_up => Next::Nothing,
            _ if facts.asks && !self.kept => Next::List,
            _ if local.lacks_key && !self.no_key => Next::Key,
            _ if local.added_key && (!local.lacks_remote_control || self.no_remote_control) => {
                Next::Added
            }
            _ if local.lacks_remote_control && !self.no_remote_control => Next::RemoteControl,
            _ if local.enabled_remote_control => Next::RemoteControlEnabled,
            _ => Next::Nothing,
        }
    }

    /// Runs `with` on the rows of the one thing that is next.
    fn page<T>(&self, home: &Home, cx: &Cx, with: impl FnOnce(Page<'_>) -> T) -> T {
        let local = lock(&self.local);
        let mut page = Page {
            cx,
            running: local.running.as_ref(),
            lines: Vec::new(),
            stops: Vec::new(),
            short: false,
        };
        let facts = Facts {
            asks: self.facts.asks,
            ..Facts::of(home)
        };
        let next = self.next(&local, facts);
        match next {
            Next::Rex(rex) => {
                if !facts.set_up && !local.here.as_ref().is_some_and(|here| here.login) {
                    page.lines.extend(crate::picker::add_hint(cx.width));
                    page.gap();
                }
                // Samples have a computer to show. Without one, keep the manual steps.
                page.rex(rex, self.setup.is_some() || local.here.is_some());
            }
            Next::Login(here) => page.first_login(here),
            Next::Service => {
                page.words(
                    Tone::Text,
                    "Vapor needs a small service that runs while you are logged in to this \
                     computer.",
                );
                page.gap();
                page.buttons(&[(Act::Service, "Install the service")]);
            }
            Next::List if self.closed => page.buttons(&[(Act::Review, "Review Vapor defaults…")]),
            Next::List => page.list(&self.list(home), self.sent),
            Next::Key => {
                page.words(
                    Tone::Text,
                    "Should Cmd+J bring you to Vapor from anywhere in Rex?",
                );
                page.words(
                    Tone::Dim,
                    "Vapor adds this key to your Rex settings so you can jump back from any \
                     session. Option+Cmd+[ takes you back, and Rex has that key already.",
                );
                page.gap();
                page.key_cue();
                page.gap();
                page.buttons(&[(Act::Key(true), "Add the key"), (Act::Key(false), "No")]);
            }
            Next::Added if cx.focused => page.words(Tone::Text, "Cmd+J opens Vapor."),
            Next::RemoteControl => {
                if local.added_key && cx.focused {
                    page.words(Tone::Dim, "Cmd+J opens Vapor.");
                    page.gap();
                }
                page.words(
                    Tone::Text,
                    "Turn on Remote Control in Rex so Vapor can switch to sessions you open.",
                );
                page.words(
                    Tone::Dim,
                    "Vapor opens sessions and missions in separate Rex groups. Without Remote \
                     Control, opening one cannot switch your Rex window to it.",
                );
                page.gap();
                page.remote_control_cue();
                page.gap();
                if local.can_guide {
                    page.buttons(&[
                        (Act::ShowGuide, "Show guide"),
                        (Act::RemoteControl(true), "Check again"),
                        (Act::RemoteControl(false), "Not now"),
                    ]);
                } else {
                    page.buttons(&[
                        (Act::RemoteControl(true), "Check again"),
                        (Act::RemoteControl(false), "Not now"),
                    ]);
                }
            }
            Next::RemoteControlEnabled if cx.focused => {
                page.words(Tone::Text, "Vapor can switch to sessions you open in Rex.");
            }
            Next::Added | Next::RemoteControlEnabled | Next::Nothing => {}
        }
        // The list has the page to itself. The first login said it before.
        let manual = |here: &Here| here.startup == Startup::Manual;
        if !self.saw_manual
            && local.here.as_ref().is_some_and(manual)
            && !matches!(next, Next::Rex(_) | Next::List)
            && (matches!(next, Next::Login(_)) || cx.focused)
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
        let on = |stop: &Stop| stop.row.is_some() && stop.row == self.on;
        let last = stops.len().saturating_sub(1);
        // One key keeps the list, also when an item goes away.
        let at = if is_list(stops) {
            last
        } else {
            self.at.min(last)
        };
        stops.iter().position(on).unwrap_or(at)
    }
}

/// Something to press: its line, and its piece when it is a button or else the name of its row.
struct Stop {
    act: Act,
    line: usize,
    button: Option<usize>,
    row: Option<String>,
}

fn is_list(stops: &[Stop]) -> bool {
    stops.last().is_some_and(|stop| stop.act == Act::Keep)
}

/// The button under the list, which is done when somebody presses it.
const KEEP: &str = "Keep these";

struct Page<'a> {
    cx: &'a Cx,
    running: Option<&'a Act>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
    short: bool,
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

    /// Inline visual keycap cue for the Rex `Cmd+J` and `Option+Cmd+[` shortcuts.
    fn key_cue(&mut self) {
        self.lines.push(Line::new(
            "cue",
            vec![
                Piece::keycap("⌘J"),
                Piece::new(Tone::Dim, " Vapor   "),
                Piece::keycap("⌥⌘["),
                Piece::new(Tone::Dim, " Back"),
            ],
        ));
    }

    /// Inline visual cue for Rex `Settings > General > Remote Control` with a Kitty switch graphic.
    fn remote_control_cue(&mut self) {
        if self.cx.width >= 48 {
            self.lines.push(Line::new(
                "cue",
                vec![
                    Piece::keycap("⌘,"),
                    Piece::new(Tone::Dim, "  Settings > General > "),
                    Piece::new(Tone::Text, "Remote Control  "),
                    Piece::switch(true, Tone::Good),
                ],
            ));
        } else {
            self.lines.push(Line::new(
                "cue",
                vec![
                    Piece::keycap("⌘,"),
                    Piece::new(Tone::Dim, "  Settings > General"),
                ],
            ));
            self.lines.push(Line::new(
                "cue",
                vec![
                    Piece::new(Tone::Text, "Remote Control  "),
                    Piece::switch(true, Tone::Good),
                ],
            ));
        }
    }

    /// Buttons next to each other. A phone gets one to a row, with space for the thumb.
    fn buttons(&mut self, buttons: &[(Act, &str)]) {
        for (n, (act, label)) in buttons.iter().enumerate() {
            let key = act.key();
            let mut words = act.words(label, self.running);
            if let Act::Add(clients) = act
                && clients.len() > 1
                && words.width() + 2 > usize::from(self.cx.width)
            {
                let count = clients.len();
                words = if self.running == Some(act) {
                    format!("Adding {count} logins…")
                } else {
                    format!("Add all {count} logins")
                };
            }
            let pill = Piece::tap(Tone::Text, format!(" {words} "), key.clone());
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
                row: None,
            });
        }
    }

    fn rex(&mut self, rex: Rex, can_open: bool) {
        let Some((says, then)) = rex_trouble(rex) else {
            return;
        };
        self.words(Tone::Text, says);
        self.words(Tone::Dim, then);
        if can_open {
            let label = match rex {
                Rex::NotInstalled => "Get Rex",
                Rex::TooOld => "Open Rex download page",
                _ => return,
            };
            self.gap();
            self.buttons(&[(Act::Install(Program::Rex), label)]);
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
        let name_of = format!("{:<13}", name(client));
        // The button says as much, so words without room stay away and aren't cut.
        let room = usize::from(self.cx.width).saturating_sub(name_of.len() + 2 + word.len());
        let state = if state.len() > room { "" } else { state };
        let left = vec![
            Piece::new(Tone::Text, name_of),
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
                row: Some(name(client).into()),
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
        // Keep both paths above the client list, even in a short pane.
        self.lines.extend(crate::picker::setup_help(self.cx.width));
        self.gap();
        self.words(Tone::Title, "Use a subscription login");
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

    /// What Vapor does by itself, and the button that keeps it. Essential notices
    /// (permissions and summary pricing) always stay visible above the button; in a
    /// compact 24-row pane, shorter descriptions move to the footer while highlighted.
    fn list(&mut self, list: &List, sent: bool) {
        let rows = list.rows(self.cx, usize::from(self.cx.rows).saturating_sub(2), true);
        self.short = rows.short;
        self.lines.extend(rows.lines);
        // The space above the button goes when that brings all of it into view.
        if self.lines.len() + 1 != usize::from(self.cx.rows) {
            self.gap();
        }
        let button = self.lines.len();
        let mut price = button;
        for (item, at) in list.items.iter().zip(rows.at) {
            if item.what == What::Switch(Setting::SummarizeSessions) {
                price = at;
            }
            self.stops.push(Stop {
                act: Act::Turn(item.clone()),
                line: at,
                button: None,
                row: Some(item.what.name().into()),
            });
        }
        self.buttons(&[(Act::Keep, if sent { "Saving…" } else { KEEP })]);
        // The button is a yes to the price above it. As one item, both are in view when it
        // counts.
        for (n, line) in self.lines.iter_mut().enumerate().skip(price) {
            line.key = "keep".into();
            line.asks = n < button && !is_blank(line);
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
    fn head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        self.page(home, cx, |page| {
            is_list(&page.stops).then(|| settings::head("Vapor defaults", "Esc later"))
        })
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        self.page(home, cx, |page| {
            let at = self.stand(&page.stops);
            let Some(stop) = page.stops.get(at) else {
                return Foot::default();
            };
            let mut foot = stop.act.foot(cx, page.short);
            if matches!(
                stop.act,
                Act::Add(_) | Act::SignIn(_) | Act::Install(_) | Act::Service
            ) {
                if page.stops.len() > 1 {
                    foot.left
                        .push(Token::new(Tone::Dim, "↑↓ choose").or(1, "↑↓").or(3, ""));
                }
                foot.left
                    .push(Token::new(Tone::Dim, "? keys").or(2, "").tap("help"));
            }
            foot
        })
    }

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
        let list = is_list(&stops);
        self.at = match key.code {
            _ if key.ctrl || key.alt => return Did::Pass,
            Code::Enter => return self.act(stops.swap_remove(at).act, home),
            // Space turns an item and never keeps the list. There is nothing to its sides.
            Code::Char(' ') if list && at < last => {
                return self.act(stops.swap_remove(at).act, home);
            }
            Code::Char(' ') | Code::Left | Code::Right if list => return Did::Done,
            // Tab goes around. A single button leaves it to the prompt.
            Code::Tab if last > 0 && key.shift => at.checked_sub(1).unwrap_or(last),
            Code::Tab if last > 0 => (at + 1) % (last + 1),
            Code::Up | Code::Left if at > 0 => at - 1,
            Code::Down | Code::Right if at < last => at + 1,
            Code::Home if list => 0,
            Code::End if list => last,
            // An arrow too many doesn't leave the list, because that closes it.
            Code::Up | Code::Down if list => at,
            Code::Left | Code::Right => at,
            _ => return Did::Pass,
        };
        self.on = stops.swap_remove(self.at).row;
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if tap.0 == settings::REVIEW && !self.sent && !home.settings.rows.is_empty() {
            self.facts = Facts::of(home);
            self.review = Some(home.settings.confirmed);
            self.closed = false;
            self.kept = false;
            self.at = 0;
            self.on = self
                .list(home)
                .items
                .first()
                .map(|item| item.what.name().into());
            return Did::Done;
        }
        if tap.0 == "help" {
            return Did::And(Then::Keys);
        }
        if tap.0 == "close" {
            // The same as Esc: the list waits as a single row.
            return Did::And(Then::Focus(Which::Prompt));
        }
        let (stops, _) = self.stops(home, cx);
        let tapped = |(_, stop): &(usize, Stop)| stop.act.key() == tap.0;
        match stops.into_iter().enumerate().find(tapped) {
            Some((at, stop)) => {
                (self.at, self.on) = (at, stop.row);
                self.act(stop.act, home)
            }
            None => Did::Done,
        }
    }

    fn enter(&mut self, from: From, _home: &Home, _cx: &Cx) {
        self.on = None;
        self.at = match from {
            From::Above | From::Tab => 0,
            From::Below => usize::MAX,
        };
        // Whoever comes back may have signed in or installed something meanwhile.
        let here = lock(&self.local).here.clone();
        if here.is_some_and(|here| !here.is_ready()) {
            self.start(None);
        }
    }

    /// The list covers what is below it, until somebody goes on without it.
    fn open(&self) -> bool {
        !self.closed && matches!(self.next(&lock(&self.local), self.facts), Next::List)
    }

    fn leave(&mut self) {
        if self.review.take().is_some() {
            self.chosen = Chosen::default();
        }
        self.closed |= self.open();
        let mut local = lock(&self.local);
        local.added_key = false;
        local.enabled_remote_control = false;
        local.said = None;
        if local
            .here
            .as_ref()
            .is_some_and(|here| here.startup == Startup::Manual)
        {
            self.saw_manual = true;
        }
    }

    fn focus(&mut self, here: bool, home: &Home, cx: &Cx) {
        if !here || self.setup.is_none() {
            return;
        }
        if self.last_focus_check.is_some_and(|last| {
            cx.now >= last && cx.now < last.saturating_add(FOCUS_RECHECK_COOLDOWN)
        }) {
            return;
        }
        let facts = Facts {
            asks: self.facts.asks,
            ..Facts::of(home)
        };
        let action = {
            let local = lock(&self.local);
            match self.next(&local, facts) {
                Next::RemoteControl => Some(true),
                Next::Rex(_) | Next::Login(_) | Next::Service => Some(false),
                _ => None,
            }
        };
        match action {
            Some(true) => {
                self.last_focus_check = Some(cx.now);
                self.check_remote_silently();
            }
            Some(false) => {
                self.last_focus_check = Some(cx.now);
                self.start(None);
            }
            None => {}
        }
    }

    fn changed(&mut self, home: &Home, _cx: &Cx) {
        let before = std::mem::replace(&mut self.facts, Facts::of(home));
        if before.set_up != self.facts.set_up {
            // The last words were about the first login.
            lock(&self.local).said = None;
            if !self.facts.set_up {
                // What the computer said about the login that is gone is out of date.
                self.start(None);
            }
        }
        if !self.facts.has_settings {
            self.review = None;
        } else if let Some(confirmed) = &mut self.review {
            *confirmed |= home.settings.confirmed;
        }
        if !self.facts.asks && self.review.is_none() {
            // Kept here, or on another screen.
            (self.closed, self.kept) = (false, false);
            self.chosen = Chosen::default();
        }
    }

    fn reply(&mut self, reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        self.sent = false;
        match reply {
            HomeReply::Refused { say, .. } => Did::And(Then::Say(say)),
            _ => {
                self.kept = self.facts.asks;
                if self.review.is_some() {
                    return Did::And(Then::Focus(Which::Prompt));
                }
                Did::Done
            }
        }
    }

    fn save(&self) -> serde_json::Value {
        // Nobody is asked twice.
        let mut saved = serde_json::Map::new();
        if self.no_key {
            saved.insert("no_key".into(), true.into());
        }
        if self.no_remote_control {
            saved.insert("no_remote_control".into(), true.into());
        }
        if saved.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(saved)
        }
    }

    fn restore(&mut self, saved: serde_json::Value) {
        self.no_key = saved["no_key"] == true;
        self.no_remote_control = saved["no_remote_control"] == true;
        lock(&self.local).no_remote_control = self.no_remote_control;
    }
}

#[cfg(test)]
mod tests;
