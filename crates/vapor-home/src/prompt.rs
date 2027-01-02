// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The prompt with its folder and keys, and the list of models that Tab opens.
//!
//! The heading above it always says what the next session runs. Enter starts it in the background
//! and leaves the person in the prompt, and a prompt that didn't start comes back. In an open list,
//! Enter only chooses.

use crate::chooser::Chooser;
use crate::cursor::{Cut, Field, Typed};
use crate::defaults::{self, Review, SavedIn};
use crate::dictation::{self, Dictation, End, Later, Taps};
use crate::ends::{self, Enter};
use crate::files::{Files, Found};
use crate::fit::Token;
use crate::history::History;
use crate::names::{self, Command, Word};
use crate::openrouter::launch::Check;
use crate::openrouter::{Reader, Search};
use crate::picker::{self, Folders, Hit, Pick, Route, around};
use crate::view::{
    Code, Cx, Did, Foot, Head, Join, Key, LIST, Line, Part, Piece, Tap, Then, Tone, Which, cut,
    flow,
};
use crate::voice::Voice;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::mem;
use std::ops::Range;
use vapor_core::choice;
use vapor_proto::home::{
    Choice, Cost, DefaultEdit, Family, Home, HomeReply, HomeRequest, OpenRouterModel,
    OpenRouterReview, Refusal, Secs, Target, TypedIn,
};

pub(crate) mod paid;

#[cfg(feature = "desktop")]
pub mod destinations;

const HINT: &str = "Describe the work";
/// This name opens a search and chooses nothing yet.
const SEARCH: Word = Word::Target(Target::Model(Family::OpenRouter));
const TOO_LONG: &str = "A prompt holds 1 MB. Save this as a file and name the file.";
const STEPPED_BACK: &str = "A prompt holds 1 MB, so it didn't start. Ctrl+Z brings it back.";
const CUT_OFF: &str = "Vapor closed before an answer came. Enter won't start this twice.";

#[derive(Debug, Clone)]
pub struct Prompt {
    field: Field,
    /// The prompts that were sent, which Up brings back.
    history: History,
    pub(crate) projects: crate::projects::Catalog,
    /// An override, restored draft, or retry keeps its folder until this prompt ends.
    keep_folder: bool,
    pick: Pick,
    under: Under,
    /// In the order they go out. The first is on its way, and the next one waits for its
    /// reply, so a reply always belongs to the first.
    asks: VecDeque<Ask>,
    /// What Enter opens while the prompt is empty.
    started: Option<Started>,
    /// Prompts that didn't start, each with the reason. They come back one by one.
    unsent: Vec<(Start, String)>,
    /// The prompt that came back. Sent again as it was, it keeps its key, so a start whose
    /// answer got lost never runs twice.
    again: Option<Start>,
    said: Option<Said>,
    /// The choices before each letter that may still be the start of a sentence.
    taken: Vec<Pick>,
    /// The prompt that Enter asked about, because nobody has the name after `/model` or
    /// `/effort`. The next Enter sends it anyway, but only on this choice.
    anyway: Option<(String, Choice)>,
    /// The person's own folder, which reads as `~`.
    me: Option<String>,
    /// Only a running terminal looks up paths on disk.
    pub(crate) reader: Option<crate::run::FolderReader>,
    pub(crate) openrouter: Reader,
    pub(crate) paid: paid::Paid,
    files: Option<Indexed>,
    /// Somebody may speak the prompt.
    voice: Dictation,
    /// A start that no key asks for, because the last words came after Enter.
    wish: Option<HomeRequest>,
    /// What [`Prompt::ultra`] was before the keys and taps since the last frame.
    before: Option<((Target, usize), bool)>,
    /// A default was saved, which is worth a short light behind the effort.
    flash: bool,
    review: Option<Box<Review>>,
    /// Words came that nobody may send unread. The screen asks for it once.
    unread: bool,
    /// When the last key came.
    now: Secs,
    /// The last shell in which they typed `vapor`, so that each time counts once.
    came_from: Option<TypedIn>,
}

/// The names of the files in the chosen folder, from the first `@` until the prompt is sent.
#[derive(Debug, Clone)]
struct Indexed {
    folder: String,
    files: Files,
    since: Secs,
    /// Nobody has looked at them since the last ones were read.
    fresh: bool,
}

/// Work goes on in the folder, so names that are older than this are read again.
const STALE: Secs = 60;
/// The most files that one word finds.
const FILES: usize = 12;

/// The list under the folder and the keys.
#[derive(Debug, Clone, Default)]
enum Under {
    #[default]
    Nothing,
    Models(Chooser),
    /// The names that fit the letters after an `@` or a `/`, and the highlighted one. `moved`
    /// says that an arrow chose it. The files stand after the names.
    Names {
        at: usize,
        moved: bool,
        files: Vec<Found>,
    },
    /// The folders, and the models to go back to.
    Folders(Box<Folders>, Option<Chooser>),
    OpenRouter(Box<Search>, Option<Chooser>),
}

impl Under {
    fn back_to(models: Option<Chooser>) -> Self {
        models.map_or(Self::Nothing, Self::Models)
    }

    /// The list of models, open or to go back to.
    fn models(&mut self) -> Option<&mut Chooser> {
        match self {
            Self::Models(models)
            | Self::Folders(_, Some(models))
            | Self::OpenRouter(_, Some(models)) => Some(models),
            _ => None,
        }
    }
}

/// Something that runs now.
#[derive(Debug, Clone)]
struct Started {
    /// A session or a mission.
    id: String,
    choice: Choice,
    /// It took the place of the default.
    stood_in: bool,
    /// Why it got less than usual.
    less: Option<String>,
}

/// Words in the place of the folder and the keys. The next key takes them away, but not before
/// `until`: what a reply brought may have come while the person was typing.
#[derive(Debug, Clone)]
struct Said {
    tone: Tone,
    words: String,
    until: Secs,
    microphone: bool,
}

/// Long enough to read a reply that comes between two keys.
const READ: Secs = 2;
/// The most rows of it. A provider's error may be a page long.
const ROWS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Start {
    #[serde(default)]
    from: Option<String>,
    key: String,
    prompt: String,
    choice: Choice,
    /// A restart can look up this key, never repeat the person's permission.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    paid: bool,
    #[serde(skip)]
    review: Option<OpenRouterReview>,
    /// A suggested folder, its identity, and where Esc goes back to on refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<Box<Route>>,
    /// The default, while another model stood in for it.
    #[serde(default)]
    instead_of: Option<Choice>,
    /// The text field as it was, with its folded pastes.
    field: Value,
    /// Why it gets less than usual.
    #[serde(default)]
    less: Option<String>,
}

impl Start {
    /// The changes that ask for the same again. Something else may stand in for the default by
    /// then, or nothing.
    fn pick(&self) -> Pick {
        let wanted = self.instead_of.as_ref().map(Pick::of_default);
        let mut pick = wanted.unwrap_or_else(|| Pick::of(&self.choice));
        if let Some(route) = &self.route {
            pick.use_route(route.clone());
        }
        pick
    }

    fn after(&self) -> Pick {
        if let Some(route) = &self.route {
            let mut pick = Pick::default();
            pick.use_route(Box::new(route.after()));
            pick
        } else {
            Pick::after(&self.choice)
        }
    }

    /// The daemon ends a missing-folder message with the path we sent. Shorten
    /// it only for display, keeping the absolute path for a retry.
    fn refusal(&self, say: String, me: Option<&str>) -> String {
        if let Some(folder) = self.choice.folder.as_deref()
            && let Some(words) = say.strip_suffix('.')
            && let Some(before) = words.strip_suffix(folder)
            && before.ends_with(' ')
        {
            return format!("{before}{}.", picker::short(folder, me));
        }
        say
    }
}

#[derive(Debug, Clone)]
enum Ask {
    Start(Box<Start>),
    Default(Choice),
    Change {
        revision: String,
        edit: Box<DefaultEdit>,
    },
    Open(String),
}

/// Only starts that the person already submitted can go out again after a restart.
fn pending(saved: &Value) -> impl Iterator<Item = Ask> + '_ {
    saved
        .get("openrouter_queue")
        .or_else(|| saved.get("project_queue"))
        .unwrap_or(&saved["pending"])
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let start = Start::deserialize(value).ok()?;
            let text = start.field["text"].as_str()?;
            if let Some(route) = &start.route {
                let project = route.project()?;
                if start.from.is_some()
                    || start.choice.target == Target::Mission
                    || start.choice.folder.as_ref() != Some(&project.folder)
                    || project.identity.is_empty()
                {
                    return None;
                }
            }
            (start.key.len() == 32
                && start.key.bytes().all(|b| b.is_ascii_hexdigit())
                && !start.prompt.is_empty()
                && text.trim_end().trim_start_matches('\n') == start.prompt)
                .then(|| Ask::Start(Box::new(start)))
        })
}

pub(crate) fn resume(saved: &Value) -> Option<HomeRequest> {
    pending(saved).next().map(|ask| ask.request())
}

impl Ask {
    fn request(&self) -> HomeRequest {
        match self {
            Self::Start(start) => {
                let project = start.route.as_deref().and_then(Route::project);
                if start.paid {
                    HomeRequest::StartOpenRouter {
                        key: start.key.clone(),
                        prompt: start.prompt.clone(),
                        choice: start.choice.clone(),
                        project: project.cloned().map(Box::new),
                        review: start.review.clone(),
                    }
                } else if let Some(project) = project {
                    HomeRequest::StartInProject {
                        project: Box::new(project.clone()),
                        key: start.key.clone(),
                        prompt: start.prompt.clone(),
                        choice: start.choice.clone(),
                        instead_of: start.instead_of.clone(),
                    }
                } else {
                    HomeRequest::Start {
                        from: start.from.clone(),
                        key: start.key.clone(),
                        prompt: start.prompt.clone(),
                        choice: start.choice.clone(),
                        instead_of: start.instead_of.clone(),
                    }
                }
            }
            Self::Change { revision, edit } => HomeRequest::ChangeDefault {
                revision: revision.clone(),
                edit: *edit.clone(),
            },
            Self::Default(choice) => HomeRequest::SetDefault {
                choice: choice.clone(),
            },
            Self::Open(session) => HomeRequest::Open {
                session: session.clone(),
                from: None,
                need: None,
            },
        }
    }
}

impl Default for Prompt {
    fn default() -> Self {
        let me = vapor_os::paths::local_client_home();
        Self {
            field: Field::default(),
            pick: Pick::default(),
            history: History::default(),
            projects: Default::default(),
            keep_folder: false,
            under: Under::Nothing,
            asks: VecDeque::new(),
            started: None,
            unsent: Vec::new(),
            again: None,
            said: None,
            taken: Vec::new(),
            anyway: None,
            me: me.and_then(|p| p.into_os_string().into_string().ok()),
            reader: None,
            openrouter: Reader::default(),
            paid: paid::Paid::default(),
            files: None,
            voice: Dictation::default(),
            wish: None,
            before: None,
            flash: false,
            review: None,
            unread: false,
            now: 0,
            came_from: None,
        }
    }
}

/// Two screens may start something in the same second, so the key is random.
pub(crate) fn new_key() -> String {
    let random = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

/// A connection can be the only way to start on this machine.
fn ready(home: &Home) -> bool {
    !home.models.is_empty() || picker::has_connections(home)
}

pub(crate) fn opens_folders(tap: &Tap) -> bool {
    Hit::read(tap) == Some(Hit::Folders)
}

pub(crate) fn acts_on_choice(tap: &Tap) -> bool {
    tap.0 == defaults::ACCEPT
        || matches!(
            Hit::read(tap),
            Some(
                Hit::Start
                    | Hit::Remember(_)
                    | Hit::StartPaid(_)
                    | Hit::RefreshPaid(_)
                    | Hit::Resolve(_)
            )
        )
}

/// `Codex Sol max`, or `Mission`.
fn named(choice: &Choice) -> String {
    match choice.target {
        Target::Mission | Target::Connection(_) => names::words(choice),
        Target::Model(family) => format!("{} {}", family.client().name(), names::words(choice)),
    }
}

/// `Opus max on alx`, from what the daemon says about the session as soon as it does.
fn runs(started: &Started, home: &Home) -> String {
    let wished = ends::said(&started.choice, home);
    let Some(session) = home.session(&started.id) else {
        return wished;
    };
    let mut words = match &session.launch {
        Some(ran) if ends::changed(ran, &started.choice, started.stood_in) => {
            let family = choice::release(&ran.model).map(|(family, _)| family.name());
            let level = ends::level_in_words(ran.effort, false);
            format!("{}{level}, not {wished},", family.unwrap_or(&ran.model))
        }
        _ => wished,
    };
    let logins = &home.usage.logins;
    let login = session.login.as_ref();
    if let Some(login) = login.and_then(|id| logins.iter().find(|login| login.id == *id)) {
        words += &format!(" on {}", ends::code(login));
    }
    words
}

impl Prompt {
    /// The same prompt with a voice. `motion` is off for somebody who wants a screen that keeps
    /// still.
    #[must_use]
    pub fn with_voice(self, voice: Voice, motion: bool) -> Self {
        Self {
            voice: Dictation::new(voice, motion),
            ..self
        }
    }

    /// The prompt of a screen that starts in this shell.
    pub(crate) fn opened_in(shell: TypedIn) -> Self {
        let mut new = Self::default();
        new.come_from(&shell);
        new
    }

    /// The person typed `vapor` in a shell. What they write next most likely belongs to its
    /// folder. What they have already written stays where it was meant to go.
    fn come_from(&mut self, shell: &TypedIn) {
        let last = self.came_from.as_ref();
        // What goes out after the last words takes the folder that stood there at Enter.
        if last.is_some_and(|last| last.at >= shell.at) || self.voice.sends() {
            return;
        }
        self.came_from = Some(shell.clone());
        if self.field.is_empty()
            && !matches!(self.under, Under::Folders(..) | Under::OpenRouter(..))
        {
            // The folder has to show, so nothing else may stand in its place.
            self.leave();
            self.pick.opened_in(shell.folder.clone());
        }
    }

    // ---- Words ----

    fn say(&mut self, tone: Tone, words: impl Into<String>, until: Secs) {
        self.say_with(tone, words, until, false);
    }

    fn say_with(&mut self, tone: Tone, words: impl Into<String>, until: Secs, microphone: bool) {
        let words = words.into();
        // [prompt.names] It covers the question, so the next Enter asks again.
        self.anyway = None;
        self.said = Some(Said {
            tone,
            words,
            until,
            microphone,
        });
    }

    fn unsay(&mut self, cx: &Cx) {
        // The search covers it, so nobody has read it yet.
        if matches!(self.under, Under::OpenRouter(..)) {
            return;
        }
        if self.said.take_if(|said| cx.now >= said.until).is_some() {
            self.voice.clear_microphone_denied();
        }
    }

    /// What the prompt says about a start or a choice, if anything.
    fn news(&self, home: &Home, cx: &Cx) -> Option<News> {
        if let Some(words) = self.voice.now().and_then(|now| now.note) {
            return Some(News {
                sign: None,
                tone: Tone::Text,
                words,
                opens: false,
                microphone: false,
            });
        }
        if let Some(said) = &self.said
            && let words = self.words_of(said)
            && !words.is_empty()
        {
            return Some(News {
                sign: None,
                tone: said.tone,
                words,
                opens: false,
                microphone: said.microphone,
            });
        }
        if let Some(words) = self.question(home, cx) {
            return Some(News {
                sign: None,
                tone: Tone::Low,
                words,
                opens: false,
                microphone: false,
            });
        }
        if let Some(start) = self.starting().filter(|start| self.quiet_since(start)) {
            return Some(News {
                sign: Some(Piece::new(Tone::Working, "●")),
                tone: Tone::Dim,
                words: format!("Starting {}", ends::said(&start.choice, home)),
                opens: false,
                microphone: false,
            });
        }
        // [screen.rows] In the lowest panes, it could take the only row of a request.
        let hides = !cx.foot && !home.needs.is_empty();
        // Enter opens it only here. Above an open list, it would read as part of the hint.
        let started = self.started.as_ref().filter(|_| cx.focused && !hides)?;
        let mut words = format!("Started {}", runs(started, home));
        if let Some(why) = &started.less {
            words = format!("{words}. {why}");
        }
        Some(News {
            sign: Some(Piece::new(Tone::Good, "✓")),
            tone: Tone::Dim,
            words,
            opens: true,
            microphone: false,
        })
    }

    /// What a message says while this list is open and this text stands in the box.
    fn words_of(&self, said: &Said) -> String {
        let open = !matches!(self.under, Under::Nothing);
        let mut words = ends::in_the_list(said.words.clone(), open);
        // [prompt.start] Whoever goes on writing knows that nothing is lost.
        if !self.field.is_empty() && self.unsent.iter().any(|(_, why)| *why == said.words) {
            words += " Your prompt comes back after this one.";
        }
        words
    }

    /// A low pane says it in its last row while the prompt has the cursor, so that nothing
    /// moves. Longer words, and words for somebody who went on to another part, stand under
    /// the text.
    fn news_in_foot(&self, home: &Home, cx: &Cx) -> Option<News> {
        // The keys of the voice need the last row.
        let free = cx.foot && !cx.tall && cx.focused && self.voice.now().is_none();
        self.news(home, cx)
            .filter(|news| free && !news.microphone && news.rows(cx).len() == 1)
    }

    /// Nothing is written, spoken, or open.
    fn free(&self) -> bool {
        self.field.is_empty() && matches!(self.under, Under::Nothing) && !self.voice.is_open()
    }

    /// Nothing is written, chosen, or open since this start.
    fn quiet_since(&self, start: &Start) -> bool {
        self.free() && self.pick == start.after()
    }

    /// The newest start that has no answer yet.
    fn starting(&self) -> Option<&Start> {
        self.asks.iter().rev().find_map(|ask| match ask {
            Ask::Start(start) => Some(start.as_ref()),
            _ => None,
        })
    }

    // ---- Names ----

    /// The name or the command at the cursor, with its sign.
    fn word(&self) -> &str {
        names::typing(&self.field).map_or("", |word| &self.field.text()[word])
    }

    /// The name at the cursor is ordinary text.
    fn keep_name(&mut self) {
        if let Some(word) = names::typing(&self.field) {
            names::keep(&mut self.field, word);
        }
    }

    /// The prompt came back as it was sent. A name at its end was text then, and so was a command
    /// at its start.
    fn keep_as_sent(&mut self) {
        self.keep_name();
        if let Some((at, _)) = names::asked(&self.field) {
            names::keep(&mut self.field, at);
        }
    }

    /// Takes a name out of the prompt.
    fn drop_name(&mut self, name: Range<usize>) {
        names::leave_out(&mut self.field, name);
        self.history.edited();
    }

    /// `/model` or `/effort` at the start of this text with a name that somebody has and that was
    /// never taken. The cursor went on, or the text came in one piece. It counts as if a list had
    /// its highlight on it.
    fn asked_in(field: &Field, home: &Home) -> Option<(Range<usize>, Word)> {
        let (at, command) = names::untaken(field)?;
        Some((at, names::taken(&command, home)?))
    }

    fn asked(&self, home: &Home) -> Option<(Range<usize>, Word)> {
        Self::asked_in(&self.field, home)
    }

    /// The same with a name that nobody has, and whether Enter asked about it. That counts for
    /// this text on this choice.
    fn unknown(&self, field: &Field, pick: &Pick, home: &Home) -> Option<(String, bool)> {
        let (_, command) = names::untaken(field)?;
        let this = |(text, choice): &(String, Choice)| {
            text == field.text() && choice::same(choice, &pick.wanted(home))
        };
        let asked = self.anyway.as_ref().is_some_and(this);
        let unknown = names::taken(&command, home).is_none();
        unknown.then_some((command, asked))
    }

    /// Enter asks about a name before anything starts.
    fn asks(&self, field: &Field, pick: &Pick, home: &Home) -> bool {
        self.unknown(field, pick, home)
            .is_some_and(|(_, asked)| !asked)
    }

    /// [prompt.names] The question that Enter asked. It stands here for as long as it counts, but
    /// a list has its own Enter.
    fn question(&self, home: &Home, cx: &Cx) -> Option<String> {
        if self.anyway.is_none() || !matches!(self.under, Under::Nothing) {
            return None;
        }
        let spoken = self.voice.shown(&self.field);
        let field = spoken.as_ref().unwrap_or(&self.field);
        let (command, true) = self.unknown(field, &self.pick, home)? else {
            return None;
        };
        let (verb, name) = command.split_once(' ')?;
        // A pasted word can be a whole page, and a folded one shows as a label.
        let name = match name.chars().count() {
            1..=24 => name,
            _ => "that name",
        };
        // The model can have run out of room since. A paid one says below what its price waits for.
        let starts = picker::refusal(&self.pick, home, cx).is_none()
            && self.paid_choice(&self.pick.choice(home), home).is_none();
        let again = match starts {
            true => " Press Enter again to send it anyway.",
            false => "",
        };
        Some(format!("{verb} doesn't know {name}.{again}"))
    }

    /// Takes the names after commands at the start, so that a later choice wins over them.
    fn take_asked(&mut self, home: &Home) {
        while let Some((at, name)) = self.asked(home) {
            self.drop_name(at);
            self.pick.take(&name, home);
        }
    }

    /// Esc makes the name after a command ordinary text, also one that nobody has.
    fn keep_asked(&mut self) -> bool {
        let asked = names::untaken(&self.field);
        asked
            .map(|(at, _)| names::keep(&mut self.field, at))
            .is_some()
    }

    /// Whether the next Esc undoes a folder that Vapor picked. A question about a name after
    /// `/model` or `/effort`, and the name itself, come first.
    pub(super) fn undoes_folder(&self) -> bool {
        names::untaken(&self.field).is_none()
    }

    /// Takes a name, and says at once if the draft can't start with it.
    fn only_choose(&mut self, name: &Word, home: &Home, cx: &Cx) -> Did {
        let did = self.choose(name, home);
        if matches!(self.under, Under::Nothing) && !self.blank() {
            self.refused(home, cx);
        }
        did
    }

    /// What fits the word that is being typed, and the highlighted one. Letters that only
    /// stand somewhere in a path highlight nothing, so that Enter sends them as they are.
    fn names(&self, home: &Home) -> (Vec<Word>, Option<usize>) {
        let Under::Names { at, moved, files } = &self.under else {
            return (Vec::new(), None);
        };
        let word = self.word();
        let mut names = self.matches(home);
        let file = at.checked_sub(names.len()).and_then(|at| files.get(at));
        let sure = file.is_none_or(|file| names::begin_a_part(names::letters(word), file));
        names.extend(files.iter().map(|file| Word::File(file.path.clone())));
        let at = names.len().checked_sub(1).map(|last| last.min(*at));
        (names, at.filter(|_| *moved || sure))
    }

    /// The names and commands that fit the word at the cursor.
    fn matches(&self, home: &Home) -> Vec<Word> {
        let typed = self.word();
        let mut names = names::matches(typed, home);
        // Where nobody is heard, only somebody who writes it out finds it, and it says why.
        let voice = self.voice.hears() || self.voice.answers() && typed == "/voice";
        names.retain(|name| voice || *name != Word::Command(Command::Voice));
        names
    }

    /// What the highlight is on.
    fn lit(&self, home: &Home) -> Option<Word> {
        let (mut names, at) = self.names(home);
        at.map(|at| names.swap_remove(at))
    }

    /// The choice with the highlighted name in it. The heading shows it before Enter takes it.
    fn shown(&self, home: &Home) -> Pick {
        self.after(home).1
    }

    /// The text and the choice as [`Self::choose`] leaves them when it takes what the heading
    /// shows.
    fn after(&self, home: &Home) -> (Field, Pick) {
        let (mut field, mut pick) = (self.field.light(), self.pick.clone());
        let lit = self.lit(home).filter(|name| !matches!(name, Word::File(_)));
        if let Some(typed) = names::typing(&field).filter(|_| lit.is_some()) {
            names::leave_out(&mut field, typed);
        }
        while let Some((at, name)) = Self::asked_in(&field, home) {
            names::leave_out(&mut field, at);
            pick.take(&name, home);
        }
        if let Some(name) = lit {
            pick.take(&name, home);
        }
        // The Enter that takes a name also leaves a picked folder, see `leave_picked`.
        while field.session().is_some() && pick.undo_project(home) {}
        (field, pick)
    }

    /// Takes the names that count, because the heading already shows them.
    fn accept(&mut self, home: &Home) {
        let choice =
            |name: &Word| !matches!(name, Word::File(_) | Word::Command(_) | Word::Folders);
        if let Some(name) = self.lit(home).filter(choice) {
            self.choose(&name, home);
        }
        self.take_asked(home);
    }

    /// F2 goes on with the sentence. Like Space, it takes only a whole name or one that an arrow
    /// chose, so "@me" stays text. So do "folder" and the commands that open something, because
    /// somebody speaks now.
    fn end_name(&mut self, home: &Home, cx: &Cx) {
        let stays = |name: &Word| match name {
            Word::Command(command) => *command != Command::Mission,
            name => *name == Word::Folders,
        };
        if self.lit(home).is_some_and(|name| !stays(&name)) {
            self.press_in_names(Key::plain(Code::Char(' ')), home, cx);
        }
        self.drop_command(Command::Voice, home);
    }

    /// Somebody did what a listed command does, with the key beside it or with a tap. The
    /// letters were typed for that.
    fn drop_command(&mut self, command: Command, home: &Home) {
        if self.names(home).0.contains(&Word::Command(command)) {
            self.drop_typed();
        }
    }

    /// Takes the word that is being typed out of the prompt.
    fn drop_typed(&mut self) {
        let Under::Names { .. } = self.under else {
            return;
        };
        self.under = Under::Nothing;
        if let Some(typed) = names::typing(&self.field) {
            self.drop_name(typed);
        }
    }

    /// Picks what a word stands for. A name that was being typed leaves the prompt, and a file
    /// stays in it.
    fn choose(&mut self, word: &Word, home: &Home) -> Did {
        if let Word::File(path) = word {
            self.mention(path, home);
            return Did::Done;
        }
        self.drop_typed();
        self.take_asked(home);
        match word {
            &SEARCH => return self.search_openrouter(),
            Word::Folders => {
                self.open_folders();
                return Did::Done;
            }
            Word::Command(command) => return self.run(*command, home),
            _ => {}
        }
        self.pick.take(word, home);
        match &mut self.under {
            Under::Models(models) => models.follow(&self.pick, home),
            Under::Folders(_, models) => self.under = Under::back_to(models.take()),
            _ => {}
        }
        Did::Done
    }

    /// The next session runs on this login, with the picked model if the login has it.
    fn start_on(&mut self, login: &str, home: &Home) -> Did {
        self.take_asked(home);
        if let Some(login) = home.usage.logins.iter().find(|other| other.id == login) {
            self.pick.login = Some(login.id.clone());
            if self.pick.unselected(home) || self.pick.named(home).is_none() {
                self.pick.subscription(login.client, home);
            }
        }
        Did::Done
    }

    /// Writes the whole path in the place of the letters. In a folder, the list goes on with
    /// what is in it.
    fn mention(&mut self, path: &str, home: &Home) {
        let Some(typed) = names::typing(&self.field) else {
            return;
        };
        // A relative path from the list belongs to the folder that supplied it.
        if let Some(files) = &self.files {
            if self
                .pick
                .project(home)
                .is_some_and(|p| p.folder == files.folder)
            {
                // The file confirms the folder, but cannot grant it trust.
                self.keep_folder = true;
            } else {
                self.pick.pin(files.folder.clone());
            }
        }
        let quoted = path.contains(char::is_whitespace);
        let open = path.ends_with('/') && !quoted;
        let apart = self.field.text()[typed.end..].starts_with(char::is_whitespace);
        let (quote, gap) = (
            if quoted { "\"" } else { "" },
            if open || apart { "" } else { " " },
        );
        self.field
            .replace(typed, &format!("@{quote}{path}{quote}{gap}"));
        self.history.edited();
        self.typed(home);
    }

    /// Does what a command says. Each of them has a key or a place to tap too.
    fn run(&mut self, command: Command, home: &Home) -> Did {
        match command {
            Command::Model => self.open_models(home),
            Command::Effort => {
                self.open_models(home);
                if let Under::Models(models) = &mut self.under {
                    models.go_to_levels(&self.pick, home);
                }
            }
            Command::Mission => self.pick.take(&Word::Target(Target::Mission), home),
            Command::Voice => self.voice.speak(&self.field),
            Command::Editor => return Did::And(Then::Edit(self.field.text().into())),
            Command::Default => return self.make_default(home),
            Command::Resume => {
                return Did::And(Then::Tap(Which::Sessions, Tap("head closed".into())));
            }
            Command::Clear => {
                // The folder is where the person is, and not a choice for one prompt.
                self.pick.keep_folder(Pick::default());
                self.clear();
            }
        }
        Did::Done
    }

    /// The files of the chosen folder whose paths have these letters. The first `@` starts to
    /// read them, so that they are there with the first letter after it.
    fn found(&mut self, home: &Home, now: Secs) -> Vec<Found> {
        let word = self.word();
        let Some(letters) = word.strip_prefix('@').map(str::to_owned) else {
            return Vec::new();
        };
        let Some(folder) = self.pick.choice(home).folder else {
            return Vec::new();
        };
        let old = |files: &Indexed| {
            files.folder != folder || letters.is_empty() && files.since + STALE <= now
        };
        if self.files.as_ref().is_none_or(old)
            && let Some(reader) = &self.reader
        {
            self.files = Some(Indexed {
                files: reader.files(&folder),
                folder,
                since: now,
                fresh: true,
            });
        }
        match &self.files {
            // The names come first, and there are more of them than rows.
            Some(all) if !letters.is_empty() => {
                let mut found = all.files.find(&letters, FILES);
                // Somebody who wrote a whole folder sees what is in it.
                found.retain(|file| !(letters.ends_with('/') && file.path == letters));
                found
            }
            _ => Vec::new(),
        }
    }

    fn open_folders(&mut self) {
        self.under = match mem::take(&mut self.under) {
            Under::Models(models) => Under::Folders(Box::new(Folders::open()), Some(models)),
            Under::Folders(folders, models) => Under::Folders(folders, models),
            _ => Under::Folders(Box::new(Folders::open()), None),
        };
    }

    fn open_models(&mut self, home: &Home) {
        self.taken.clear();
        self.field.let_go();
        self.take_asked(home);
        self.under = Under::Models(Chooser::open(&self.pick, home));
        // Only a list with Search OpenRouter can reopen that search.
        // A required connection picker leaves the draft intact.
        if !picker::connections_only(&self.pick.choice(home), home) {
            self.pick.openrouter_model = None;
        }
    }

    fn search_openrouter(&mut self) -> Did {
        let models = match mem::take(&mut self.under) {
            Under::Models(models) => {
                // Keep a folder picked in the list. Only Esc undoes that choice.
                self.pick.keep_folder(models.before.clone());
                Some(models)
            }
            _ => None,
        };
        self.started = None;
        self.under = Under::OpenRouter(Box::new(Search::new(self.openrouter.load())), models);
        Did::Done
    }

    fn choose_openrouter(&mut self, id: OpenRouterModel) {
        self.pick = self.pick.with(Target::Model(Family::OpenRouter));
        self.pick.openrouter_model = Some(id);
        self.under = Under::Nothing;
    }

    fn search_key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let Under::OpenRouter(search, models) = &mut self.under else {
            return Did::Pass;
        };
        if key.code == Code::Esc || (key.ctrl && key.code == Code::Char('c')) {
            if let Some(models) = models {
                self.pick = self.pick.with(Target::Model(Family::OpenRouter));
                models.follow(&self.pick, home);
            }
            self.under = Under::back_to(models.take());
        } else if key == Key::plain(Code::Enter) {
            if search.failed() {
                search.retry(self.openrouter.load());
            } else if let Some(id) = search.chosen().cloned() {
                self.choose_openrouter(id);
            }
        } else {
            search.key(key, cx);
        }
        Did::Done
    }

    fn blank(&self) -> bool {
        self.field.text().trim_start().is_empty()
    }

    /// The text changed. Letters close the list and keep the choice.
    fn typed(&mut self, home: &Home) {
        self.under = Under::Nothing;
        self.offer(home);
    }

    /// Lists what fits the word at the cursor, unless it is ordinary text.
    fn offer(&mut self, home: &Home) {
        let word = names::typing(&self.field).filter(|word| !names::is_text(&self.field, word));
        if word.is_none() || !ready(home) {
            return;
        }
        let files = self.found(home, self.now);
        if !files.is_empty() || !self.matches(home).is_empty() {
            self.under = Under::Names {
                at: 0,
                moved: false,
                files,
            };
        }
    }

    /// The last file was read, so the list may lack some. The highlight stays on its name.
    fn look_again(&mut self, home: &Home) {
        let done = |files: &mut Indexed| {
            files.fresh && !files.files.is_reading() && {
                files.fresh = false;
                true
            }
        };
        if !self.files.as_mut().is_some_and(done)
            || !matches!(self.under, Under::Nothing | Under::Names { .. })
        {
            return;
        }
        let moved = matches!(self.under, Under::Names { moved: true, .. });
        let before = self.lit(home).filter(|_| moved);
        self.offer(home);
        let (names, _) = self.names(home);
        let place = before.and_then(|name| names.iter().position(|n| *n == name));
        if let (Some(place), Under::Names { at, moved, .. }) = (place, &mut self.under) {
            (*at, *moved) = (place, true);
        }
    }

    fn insert_paste(&mut self, text: &str, home: &Home, cx: &Cx, whole: bool) -> Did {
        self.review = None;
        self.unsay(cx);
        if let Under::OpenRouter(search, _) = &mut self.under {
            search.paste(text);
            return Did::Done;
        }
        self.hear(home, cx);
        if self.voice.paste(text, whole) {
            return Did::Done;
        }
        self.let_voice(Dictation::stop);
        self.started = None;
        if let Under::Folders(folders, _) = &mut self.under {
            folders.paste(text);
            return Did::Done;
        }
        // A name at the edge of a fragment may be in the middle of the paste.
        if !whole {
            let fits = self.field.paste(text);
            self.history.edited();
            return self.pasted(&[], fits, home);
        }
        let (before, after) = self.field.sides();
        let (start, end) = (before.trim().is_empty(), after.trim().is_empty());
        let back = self.field.comes_back(text);
        let (names, rest) = if back {
            (Vec::new(), text)
        } else {
            names::split(text, home, start, end)
        };
        let fits = self.field.paste_rest(rest, back);
        self.history.edited();
        self.pasted(&names, fits, home)
    }

    /// Where typed and pasted text goes.
    fn typed_in(&mut self) -> &mut Field {
        match &mut self.under {
            Under::Folders(folders, _) => folders.field(),
            Under::OpenRouter(search, _) => &mut search.field,
            Under::Models(_) | Under::Names { .. } | Under::Nothing => &mut self.field,
        }
    }

    /// Text came in one piece, with these names at its ends.
    fn pasted(&mut self, names: &[Word], fits: bool, home: &Home) -> Did {
        self.under = Under::Nothing;
        if !names.is_empty() {
            self.take_asked(home);
        }
        for name in names {
            self.pick.take(name, home);
        }
        self.keep_choice(home, Check::Preview);
        if !fits {
            self.say(Tone::Low, TOO_LONG, 0);
        }
        Did::Done
    }

    // ---- Voice ----

    /// Lets the voice at the text, and keeps the history of the prompt right. Says whether the
    /// text changed.
    fn let_voice<T>(&mut self, act: impl FnOnce(&mut Dictation, &mut Field) -> T) -> (T, bool) {
        let before = self.field.changes();
        let result = act(&mut self.voice, &mut self.field);
        let changed = self.field.changes() != before;
        if changed {
            self.history.edited();
        }
        (result, changed)
    }

    /// Takes in what was said since the last look. After an Enter, the session starts with it, and
    /// what came after that Enter begins the next prompt. True when somebody has to read the words
    /// before they may go out.
    fn hear(&mut self, home: &Home, cx: &Cx) -> bool {
        match self.let_voice(Dictation::hear).0 {
            None | Some(End::Over) => return false,
            Some(End::Send(later)) => {
                if !self.blank()
                    && ready(home)
                    && let Did::And(Then::Ask(request)) = self.start(home, cx, None)
                {
                    self.wish = Some(request);
                }
                // A draft that is still there waits with a reason or a question.
                let waits = !self.blank();
                self.go_on(later, home, cx);
                if !waits {
                    return false;
                }
            }
            Some(End::Failed(why)) => {
                let microphone = self.voice.microphone_denied();
                self.say_with(Tone::Text, why, cx.now + READ, microphone);
            }
            Some(End::Full(later)) if later.is_empty() => self.say(Tone::Low, TOO_LONG, 0),
            Some(End::Full(later)) => {
                // Both have room only one after the other.
                self.let_voice(|_, field| field.take());
                self.go_on(later, home, cx);
                self.say(Tone::Low, STEPPED_BACK, 0);
            }
        }
        self.unread = true;
        true
    }

    /// Does what was pressed and pasted while an Enter waited for the last words.
    fn go_on(&mut self, later: Vec<Later>, home: &Home, cx: &Cx) {
        if !self.blank() {
            // The prompt before it didn't start, so only words go behind it.
            if self.let_voice(|_, field| dictation::write(field, later)).1 {
                self.typed(home);
            }
            return;
        }
        for input in later {
            let did = match input {
                Later::Key(key) => self.handle_key(key, home, cx, Check::Preview),
                Later::Paste(text) => self.paste(&text, home, cx),
            };
            if let Did::And(Then::Ask(request)) = did {
                self.wish = Some(request);
            }
        }
    }

    // ---- Requests ----

    fn ask(&mut self, ask: Ask) -> Did {
        self.asks.push_back(ask);
        if self.asks.len() > 1 {
            return Did::Done;
        }
        self.send()
    }

    fn send(&self) -> Did {
        let next = self.asks.front();
        next.map_or(Did::Done, |ask| Did::And(Then::Ask(ask.request())))
    }

    fn start(&mut self, home: &Home, cx: &Cx, review: Option<OpenRouterReview>) -> Did {
        if self.review.is_some() {
            return Did::Done;
        }
        // In a low pane, the words about a selection would hide what Enter says.
        self.field.let_go();
        // [prompt.names] The heading shows a name after a command, and Enter only takes it.
        if let Some((at, name)) = self.asked(home) {
            self.under = Under::Nothing;
            if name == SEARCH {
                self.drop_name(at);
                return self.search_openrouter();
            }
            self.take_asked(home);
            if !self.blank() {
                self.refused(home, cx);
            }
            return Did::Done;
        }
        // The same Enter can take a name first, and a recording without words gives back the
        // request that it stood on.
        self.leave_picked(home);
        let choice = self.pick.choice(home);
        if !(self.blank() && self.started.is_some())
            && (self.pick.unselected(home) || picker::needs_connection(&choice, home))
        {
            if !matches!(self.under, Under::Models(_)) {
                self.open_models(home);
            }
            return Did::Done;
        }
        if choice.searches_openrouter() {
            return self.search_openrouter();
        }
        let why = picker::refusal(&self.pick, home, cx);
        let paid = self.paid_choice(&choice, home).filter(|_| why.is_none());
        // [limit.other-client] A draft keeps its model. A withdrawn substitute
        // cannot fall through to a regular start or use an earlier quote.
        let fallback = self.pick.instead(home).is_some()
            && matches!(choice.target, Target::Model(f) if f.client() == vapor_proto::home::Client::OpenCode);
        if fallback && paid.is_none() || review.as_ref().is_some_and(|r| r.fallback != fallback) {
            self.say(
                Tone::Low,
                "Paid fallback changed. Press Tab to choose a model.",
                0,
            );
            return Did::Done;
        }
        // Another Enter answers the question about a name, so what the choice lacks comes first.
        let lacks = matches!(
            paid,
            Some(paid::Draft::NeedsModel | paid::Draft::NeedsFolder)
        );
        if why.is_none() && !lacks && self.asks(&self.field, &self.pick, home) {
            (self.under, self.said) = (Under::Nothing, None);
            self.anyway = Some((self.field.text().into(), self.pick.wanted(home)));
            return Did::Done;
        }
        let prompt = self.field.text().trim_end().trim_start_matches('\n');
        if review.is_none()
            && (!prompt.is_empty() || self.pick.explicit())
            && let Some(draft) = paid
        {
            self.wait_for_paid(draft, home);
            return Did::Done;
        }
        if prompt.is_empty() {
            return match mem::take(&mut self.under) {
                Under::Nothing => self.open_started(home),
                // There is nothing to start, so the choice waits for the next prompt.
                _ => Did::Done,
            };
        }
        if let Some(why) = why {
            self.say(Tone::Low, why, 0);
            return Did::Done;
        }
        let instead_of = self.pick.instead(home).map(|_| self.pick.wanted(home));
        let from = self.field.session().map(str::to_owned);
        let route = self
            .pick
            .route
            .as_ref()
            .filter(|_| self.pick.project(home).is_some());
        let same = |s: &Start| {
            s.route.as_ref() == route
                && (s.prompt == prompt && s.from == from)
                && (s.choice == choice && s.instead_of == instead_of)
        };
        let mut start = match self.again.take().filter(same) {
            Some(start) => start,
            None => Start {
                from,
                key: new_key(),
                paid: false,
                review: None,
                prompt: prompt.into(),
                less: picker::less(&self.pick, home),
                route: route.cloned(),
                choice,
                instead_of,
                field: self.field.save(),
            },
        };
        start.paid = review.is_some();
        start.review = review;
        self.paid.clear();
        self.field.take();
        self.history.edited();
        self.pick = start.after();
        self.keep_folder = false;
        self.under = Under::Nothing;
        (self.said, self.started) = (None, None);
        self.anyway = None;
        self.files = None;
        self.ask(Ask::Start(Box::new(start)))
    }

    fn open_started(&mut self, home: &Home) -> Did {
        let Some(Started { id, .. }) = self.started.clone() else {
            return Did::Done;
        };
        match home.missions.iter().find(|m| m.id == id) {
            // Its chat may take a moment to open.
            Some(mission) if mission.chat.is_none() => Did::And(Then::Focus(Which::Missions)),
            _ => self.ask(Ask::Open(id)),
        }
    }

    fn change_default(&mut self, home: &Home, edit: DefaultEdit) -> Did {
        if Review::needed(&edit) {
            self.review = Some(Box::new(Review::new(home, edit)));
            return Did::Done;
        }
        self.save_default(home, edit)
    }

    fn save_default(&mut self, home: &Home, edit: DefaultEdit) -> Did {
        self.ask(Ask::Change {
            revision: home.choices.personal.revision.clone(),
            edit: Box::new(edit),
        })
    }

    fn confirm_default(&mut self, home: &Home, code: Code) -> Did {
        if code == Code::Esc {
            self.review = None;
        } else if code == Code::Enter
            && let Some(review) = self.review.take()
        {
            match review.confirm(home) {
                Ok(edit) => return self.save_default(home, edit),
                Err(why) => self.say(Tone::Caution, why, 0),
            }
        }
        Did::Done
    }

    fn saving_in(&self) -> SavedIn {
        match self.under {
            Under::Models(_) => SavedIn::Models,
            _ => SavedIn::Prompt,
        }
    }

    fn make_default(&mut self, home: &Home) -> Did {
        self.take_asked(home);
        let choice = self.pick.choice(home);
        if let Target::Connection(client) = choice.target {
            // A default is deliberate and independent of starting the draft.
            // The daemon checks both the revision and the physical folder again.
            if picker::can_remember(&choice, home)
                && let Some(selection) = picker::selected(&choice, home)
            {
                return self.change_default(
                    home,
                    DefaultEdit::Connection {
                        selection: selection.clone(),
                        previous: defaults::paid(home, client).cloned(),
                        folder: choice.folder,
                    },
                );
            }
            let why = if picker::binding(&choice, home).is_some() {
                "This folder requires its connection. Choose a default in an unbound folder.".into()
            } else if let Some(c) = picker::selected(&choice, home) {
                if !home
                    .choices
                    .connection_policy
                    .can_remember(c.source.provider())
                {
                    format!("Your administrator controls {} defaults.", client.name())
                } else if picker::default_label(home, c).is_some() {
                    format!("This connection is your {} default.", client.name())
                } else {
                    "Choose a folder before saving a default.".into()
                }
            } else {
                "Choose a connection before saving a default.".into()
            };
            self.say(Tone::Dim, why, 0);
            return Did::Done;
        }
        // Tab opens the list or closes it, so these words name no key.
        if picker::connections_only(&choice, home) {
            self.say(Tone::Dim, "Choose a connection before saving a default.", 0);
            return Did::Done;
        }
        if self.pick.unselected(home) {
            let why = "Choose a model or connection before saving a default.";
            self.say(Tone::Dim, why, 0);
            return Did::Done;
        }
        if choice.searches_openrouter() {
            self.say(
                Tone::Dim,
                "Press Enter to search OpenRouter for a model.",
                0,
            );
            return Did::Done;
        }
        if !self.pick.differs(home) {
            let words = match self.pick.default_model(home) {
                Some(model) if home.choices.personal.models.contains(&model) => {
                    defaults::already(home, model, self.saving_in())
                }
                _ => format!("{} is the default.", named(&self.pick.wanted(home))),
            };
            self.say(Tone::Done, words, 0);
            return Did::Done;
        }
        let choice = Choice {
            folder: None,
            ..self.pick.wanted(home)
        };
        if let Some(family) = self.pick.default_model(home) {
            let client = family.client();
            let previous = defaults::paid(home, client).cloned();
            if previous.as_ref().is_some_and(|d| d.admin) {
                self.say(Tone::Dim, "The team sets this default.", 0);
                return Did::Done;
            }
            return self.change_default(
                home,
                DefaultEdit::Model {
                    client,
                    model: Some(family),
                    effort: self.pick.explicit_effort(&choice),
                    ultra: choice.ultra,
                    previous,
                },
            );
        }
        self.ask(Ask::Default(choice))
    }

    /// The choice of a prompt that comes back. A model picked meanwhile in the open list stays,
    /// and Esc there leads to the prompt's own.
    fn give_back(&mut self, own: Pick, home: &Home) {
        let models = self.under.models();
        let before = models.map(|models| mem::replace(&mut models.before, own.clone()));
        let picked = before.is_some_and(|before| !self.pick.same_model(&before, home));
        let theirs = mem::replace(&mut self.pick, own);
        if picked {
            self.pick.keep_folder(theirs);
        }
    }

    // ---- Keys ----

    /// A start in a folder that Vapor picked can't carry the limits of a closed session.
    fn leave_picked(&mut self, home: &Home) {
        while self.field.session().is_some() && self.pick.undo_project(home) {}
    }

    fn keep_choice(&mut self, home: &Home, check: Check) {
        self.pick
            .drafting(home, !self.field.is_empty() || self.voice.is_open());
        self.leave_picked(home);
        // [prompt.choice] Once Enter is waiting for the last spoken words, the
        // folder that was visible must survive both those words and a refresh.
        if self.voice.sends() {
            if self.pick.can_route(home) {
                self.pick.remember(home);
            }
            return;
        }
        if self.field.is_empty() {
            self.keep_folder = false;
            self.pick.suggest(None, home);
        } else if !self.keep_folder
            && self.field.session().is_none()
            && self.pick.can_route(home)
            && matches!(self.under, Under::Nothing | Under::Models(_))
        {
            let project = if home.choices.projects.is_empty() || !self.history.allows_project() {
                None
            } else {
                self.projects.names(&home.choices.projects);
                self.projects.resolve(self.field.text())
            };
            self.pick.suggest(project, home);
        }
        self.update_paid(home, check);
    }

    /// The model of the next session, how many wait to start, and whether it gets Ultra.
    fn ultra(&self, home: &Home) -> ((Target, usize), bool) {
        let choice = self.pick.choice(home);
        ((choice.target, self.asks.len()), choice.ultra)
    }

    /// A key or a tap comes, and it may switch Ultra.
    fn note_ultra(&mut self, home: &Home) {
        if self.before.is_none() {
            self.before = Some(self.ultra(home));
        }
    }

    fn handle_key(&mut self, key: Key, home: &Home, cx: &Cx, check: Check) -> Did {
        self.unsay(cx);
        self.now = cx.now;
        self.note_ultra(home);
        let did = self.press(key, home, cx);
        self.keep_choice(home, check);
        // What was started makes way for the choice once the person does anything else.
        if did != Did::Pass && key != Key::plain(Code::Enter) {
            self.started = None;
        }
        did
    }

    fn press(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if matches!(self.under, Under::OpenRouter(..)) {
            return self.search_key(key, home, cx);
        }
        let enter = key == Key::plain(Code::Enter);
        // The words came with this key, so nobody has read them yet.
        if self.hear(home, cx) && enter {
            return Did::Done;
        }
        // Whoever goes on while the last words come has the keys back. An open list keeps its
        // Enter then, and only a start waits for the words.
        let back = self.voice.is_open() && self.voice.now().is_none();
        if (ready(home) || self.voice.is_open()) && !(enter && back) {
            if key == Key::plain(Code::F2) && self.voice.hears() && self.voice.now().is_none() {
                self.end_name(home, cx);
            }
            let (taken, changed) = self.let_voice(|voice, field| voice.key(key, field));
            if taken {
                self.under = Under::Nothing;
                if key.code == Code::F2 {
                    self.said = None;
                }
                if changed && matches!(key.code, Code::Esc | Code::Char('c')) {
                    self.say(Tone::Dim, "Ctrl+Z brings your words back.", 0);
                }
                return Did::Done;
            }
        }
        let plain = key == Key::plain(key.code);
        let ctrl = |c| key.ctrl && key.code == Code::Char(c);
        if ctrl('c') {
            return self.clear();
        }
        if let Under::Folders(..) = self.under {
            return self.press_in_folders(key, home, cx);
        }
        let list = !matches!(self.under, Under::Nothing);
        if let Some(did) = self.press_in_names(key, home, cx) {
            return did;
        }
        match key.code {
            Code::Tab | Code::Enter if plain && !ready(home) => {
                return Did::And(Then::Focus(Which::Setup));
            }
            Code::Enter | Code::Tab
                if plain
                    && matches!(self.under, Under::Models(_))
                    && !self.pick.unselected(home)
                    && self.pick.choice(home).searches_openrouter()
                    && !picker::connections_only(&self.pick.choice(home), home) =>
            {
                return self.search_openrouter();
            }
            // [prompt.models] Enter in the list only chooses, and the next one sends the draft.
            Code::Enter if plain && matches!(self.under, Under::Models(_)) => {
                self.keep_listed(home, cx);
            }
            Code::Enter if plain && self.new_row() => self.typed(home),
            // A name that was chosen waits for the next prompt when nothing is written yet.
            Code::Enter if plain && !(list && self.blank()) && self.voice.wait() => {
                self.under = Under::Nothing;
            }
            Code::Enter if plain => return self.start(home, cx, None),
            Code::Tab if plain => match &self.under {
                Under::Models(_) => self.under = Under::Nothing,
                _ => self.open_models(home),
            },
            Code::Tab => {
                self.take_asked(home);
                self.pick.raise(home);
            }
            Code::Esc => match mem::take(&mut self.under) {
                Under::Models(models) => self.pick = models.before,
                // [prompt.names] It takes the question back first, so that Enter asks again.
                Under::Nothing if self.question(home, cx).is_some() => self.anyway = None,
                Under::Nothing if self.keep_asked() => {}
                Under::Nothing if self.pick.undo_project(home) => self.keep_folder = true,
                _ if self.field.is_empty()
                    && matches!(self.pick.choice(home).target, Target::Connection(_)) =>
                {
                    self.pick.keep_folder(Pick::default())
                }
                _ if self.field.is_empty() && self.pick.login.is_some() => self.pick.login = None,
                _ => return Did::Pass,
            },
            // Nothing stands to the right of an empty prompt but the tiles.
            Code::Right if plain && cx.tiles && self.free() => return Did::Pass,
            _ if ctrl('s') => return self.make_default(home),
            _ if ctrl('g') => {
                self.drop_command(Command::Editor, home);
                return Did::And(Then::Edit(self.field.text().into()));
            }
            _ => {
                if let Some(did) = self.press_in_models(key, home, cx) {
                    return did;
                }
                let at = self.field.at();
                // An arrow that ends a selection does nothing else.
                if (at == 0 || at == self.field.text().len())
                    && self.field.selected().is_none()
                    && let Some(did) = self.recall(key)
                {
                    return did;
                }
                match self.field.key(key, cx) {
                    Typed::Pass => return self.recall(key).unwrap_or(Did::Pass),
                    Typed::Changed => {
                        self.history.edited();
                        self.typed(home);
                    }
                    // The text cursor stands where the keys go. The choice stays, as it does when
                    // somebody types on.
                    Typed::Moved => {
                        if let Under::Names { .. } | Under::Models(_) = self.under {
                            self.under = Under::Nothing;
                        }
                    }
                }
            }
        }
        Did::Done
    }

    /// Closes the list of models with its choice. The list stays open while nothing is chosen
    /// that could start.
    fn keep_listed(&mut self, home: &Home, cx: &Cx) {
        let choice = self.pick.choice(home);
        let missing = self.pick.unselected(home) || picker::needs_connection(&choice, home);
        if !missing && (self.blank() || !self.refused(home, cx)) {
            self.under = Under::Nothing;
        }
    }

    /// Whether the choice can't start. Then the prompt says why.
    fn refused(&mut self, home: &Home, cx: &Cx) -> bool {
        let Some(why) = picker::refusal(&self.pick, home, cx) else {
            return false;
        };
        let why = ends::in_the_list(why, matches!(self.under, Under::Models(_)));
        if !why.is_empty() {
            self.say(Tone::Low, why, 0);
        }
        true
    }

    /// A `\` before Enter begins a new row, as in the clients.
    fn new_row(&mut self) -> bool {
        let at = self.field.at();
        let escaped = self.field.text()[..at].ends_with('\\') && !self.field.folded(at - 1);
        escaped && {
            self.history.edited();
            self.field.replace(at - 1..at, "\n")
        }
    }

    /// Up on an empty prompt brings back the prompts that were sent, the newest first. Down
    /// leads to the newer ones and to the empty prompt again. With the cursor inside of a
    /// prompt, both move it there first.
    fn recall(&mut self, key: Key) -> Option<Did> {
        if key != Key::plain(key.code) {
            return None;
        }
        let browsing = self.history.browsing();
        let text = self.field.text();
        let found = match key.code {
            Code::Up if browsing || text.trim().is_empty() => self.history.older(text),
            Code::Down if browsing => self.history.newer(),
            _ => return None,
        };
        let Some(found) = found.map(str::to_owned) else {
            // Nothing is older than the oldest one, and it stays.
            return browsing.then_some(Did::Done);
        };
        self.field.recall(&found);
        self.keep_as_sent();
        Some(Did::Done)
    }

    /// Nothing when the list has no use for the key. A digit takes an earlier choice and `U`
    /// switches Ultra, unless more letters follow and it was a sentence.
    fn press_in_models(&mut self, key: Key, home: &Home, cx: &Cx) -> Option<Did> {
        let Under::Models(models) = &mut self.under else {
            return None;
        };
        if key == Key::plain(key.code) && models.step(key.code, &mut self.pick, home, cx) {
            return Some(Did::Done);
        }
        if picker::connections_only(&self.pick.choice(home), home) {
            return None;
        }
        let before = self.pick.clone();
        match key.letter()? {
            'u' | 'U' => {
                self.pick.switch_ultra(home);
                if self.pick.choice(home).ultra == before.choice(home).ultra {
                    self.pick = before;
                    return None;
                }
            }
            digit @ '1'..='9' => {
                let at = digit as usize - '1' as usize;
                let choice = picker::recent(home).into_iter().nth(at)?;
                self.pick.take(&Word::Again(choice), home);
            }
            _ => return None,
        }
        models.follow(&self.pick, home);
        self.taken.push(before);
        Some(Did::Letter(None))
    }

    /// Nothing when the names have no use for the key, or when they took it as a yes to the
    /// highlighted one and it does its own work too.
    fn press_in_names(&mut self, key: Key, home: &Home, cx: &Cx) -> Option<Did> {
        let (mut names, lit) = self.names(home);
        let Under::Names { at, moved, .. } = &mut self.under else {
            return None;
        };
        let plain = key == Key::plain(key.code);
        let down = key.code == Code::Down;
        match key.code {
            Code::Up | Code::Down if plain => {
                let last = names.len().saturating_sub(1);
                let first = if down { 0 } else { last };
                *at = lit.map_or(first, |at| around(at, names.len(), down));
                *moved = true;
                return Some(Did::Done);
            }
            Code::Esc => {
                self.keep_name();
                self.under = Under::Nothing;
                return Some(Did::Done);
            }
            // Nothing else has to be highlighted for it.
            Code::Tab if plain && !names.is_empty() => {
                let name = names.swap_remove(lit.unwrap_or(0));
                return Some(self.choose(&name, home));
            }
            _ => {}
        }
        let (name, moved) = (names.swap_remove(lit?), *moved);
        let command = self.word().starts_with('/');
        let letters = names::letters(self.word());
        let whole = match &name {
            Word::File(path) => path == letters,
            name => name.is(letters),
        };
        match (&name, key.code) {
            // `/model opus` goes on with the name.
            (Word::Command(command), Code::Char(' '))
                if plain && (moved || whole) && command.takes_a_name() =>
            {
                let typed = names::typing(&self.field)?;
                self.field.replace(typed, &format!("{} ", name.typed()));
                self.history.edited();
                self.typed(home);
                return Some(Did::Done);
            }
            // Space takes only a whole name, so "@me " in a sentence stays text.
            (Word::File(_), Code::Char(' ')) if plain && !moved => return None,
            (_, Code::Char(' ')) if plain && (moved || whole) => {
                return Some(self.choose(&name, home));
            }
            // The prompt already says which file.
            (Word::File(_), Code::Enter) if whole && !moved => return None,
            (Word::File(_) | Word::Command(_), Code::Enter) if plain => {
                return Some(self.choose(&name, home));
            }
            (Word::File(_) | Word::Command(_), _) => return None,
            // [prompt.names] Only an `@` name that is written out leaves Enter for the start.
            (_, Code::Enter) if plain && (moved || !whole || command) => {
                return Some(self.only_choose(&name, home, cx));
            }
            (_, Code::Enter) if plain => self.choose(&name, home),
            (_, Code::Tab) => self.choose(&name, home),
            (_, Code::Char('s')) if key.ctrl => self.choose(&name, home),
            _ => return None,
        };
        // A name that opened a list has already used Enter.
        matches!(self.under, Under::Folders(..) | Under::OpenRouter(..)).then_some(Did::Done)
    }

    fn press_in_folders(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let Under::Folders(folders, models) = &mut self.under else {
            return Did::Pass;
        };
        let me = self.me.as_deref();
        match key.code {
            Code::Esc => self.under = Under::back_to(models.take()),
            Code::Tab
                if key == Key::plain(Code::Tab) && folders.complete(me, self.reader.as_mut()) => {}
            Code::Enter | Code::Tab => {
                if ready(home)
                    && let Some(path) = folders.chosen(home, me)
                {
                    self.choose(&Word::Folder(path), home);
                }
            }
            _ => folders.key(key, home, cx, me),
        }
        Did::Done
    }

    /// [prompt.models] Ctrl+C closes an open list first. Without one it clears the text, and
    /// then it quits.
    fn clear(&mut self) -> Did {
        match mem::take(&mut self.under) {
            Under::Folders(_, models) => self.under = Under::back_to(models),
            Under::Models(_) => {}
            // The word stays as text, as after Esc.
            Under::Names { .. } => self.keep_name(),
            _ if !self.field.is_empty() => {
                self.field.take();
                self.history.edited();
                self.anyway = None;
            }
            Under::Nothing => return Did::Pass,
            _ => {}
        }
        Did::Done
    }
}

/// What stands in the place of the folder and the keys until the next key.
struct News {
    sign: Option<Piece>,
    tone: Tone,
    words: String,
    /// Enter opens the session that was started.
    opens: bool,
    /// Show the inline Rex Server toggle cue and Microphone Settings button.
    microphone: bool,
}

impl News {
    fn keys(&self) -> Vec<Piece> {
        let keys: &[_] = if self.opens {
            &[("↵ open", Hit::Open)]
        } else {
            &[]
        };
        ends::keys(keys)
    }

    /// The words, broken where the pane ends.
    fn rows(&self, cx: &Cx) -> Vec<(String, Join)> {
        let keys = picker::width(&self.keys());
        let sign = usize::from(self.sign.is_some()) * 2;
        let gap = if keys > 0 { 2 } else { 0 };
        let room = usize::from(cx.width).saturating_sub(sign + gap + keys);
        let mut rows = flow(&self.words, room, 0);
        if rows.len() > ROWS {
            rows.truncate(ROWS);
            let (last, _) = &mut rows[ROWS - 1];
            *last = cut(&format!("{last}…"), room);
        }
        rows
    }

    fn lines(&self, cx: &Cx) -> Vec<Line> {
        let line = |(i, (row, join)): (usize, (String, Join))| {
            let sign = self.sign.iter().flat_map(|sign| match i {
                0 => [sign.clone(), Piece::new(Tone::Dim, " ")],
                _ => [Piece::new(Tone::Dim, " "), Piece::new(Tone::Dim, " ")],
            });
            let left = sign.chain([Piece::new(self.tone, row)]).collect();
            Line {
                tap: self.opens.then(|| Tap(Hit::Open.tap())),
                right: if i == 0 { self.keys() } else { Vec::new() },
                join,
                ..Line::new("said", left)
            }
        };
        let mut lines: Vec<Line> = self.rows(cx).into_iter().enumerate().map(line).collect();
        if self.microphone {
            let why = crate::voice::MICROPHONE_WHY;
            lines.extend(Line::flow("said", Tone::Dim, why, cx.width.into()));
            let cue = if cx.width >= 30 {
                vec![
                    Piece::new(Tone::Dim, "Microphone  "),
                    Piece::new(Tone::Text, "Rex Server  "),
                    Piece::switch(true, Tone::Good),
                ]
            } else {
                vec![
                    Piece::new(Tone::Text, "Rex Server  "),
                    Piece::switch(true, Tone::Good),
                ]
            };
            lines.push(Line::new("said", cue));
            if crate::guide::can_open_microphone_settings() {
                let tap = Hit::Microphone.tap();
                lines.push(Line {
                    tap: Some(Tap(tap.clone())),
                    ..Line::new(
                        "said",
                        vec![Piece::tap(Tone::Changed, "Open Microphone settings ↗", tap)],
                    )
                });
            }
        }
        lines
    }

    fn foot(self) -> Foot {
        let right = self.keys().into_iter().map(Token::of).collect();
        let words = Token::new(self.tone, self.words);
        let left = match self.sign {
            Some(sign) => vec![Token::of(sign), words.gap(" ")],
            None => vec![words],
        };
        Foot { left, right }
    }
}

impl Part for Prompt {
    #[cfg(feature = "desktop")]
    fn desktop_return(&mut self, key: &str, home: &Home, cx: &Cx) {
        // A native prompt is independent of which rows fit in the hidden grid.
        // Restore only this start, through the same history and key as the TUI.
        if self.free()
            && self.asks.is_empty()
            && self.again.is_none()
            && self
                .unsent
                .first()
                .is_some_and(|(start, _)| start.key == key && !start.paid)
        {
            self.put_back(home, cx);
        }
    }

    #[cfg(feature = "desktop")]
    fn desktop_prompt(&self) -> Option<&Field> {
        (self.review.is_none()
            && matches!(self.under, Under::Nothing)
            && !self.voice.is_open()
            && self.asks.is_empty()
            && self.unsent.is_empty()
            && self.again.as_ref().is_none_or(|start| {
                !start.paid
                    && !start.key.is_empty()
                    && start.route.is_none()
                    && start.from.is_none()
                    && start.instead_of.is_none()
                    && matches!(start.choice.target, Target::Model(_))
                    && start.choice.openrouter_model.is_none()
            })
            && self.anyway.is_none()
            && self.wish.is_none())
        .then_some(&self.field)
    }

    #[cfg(feature = "desktop")]
    fn desktop_choice(&self, home: &Home) -> (String, String) {
        let choice = self.shown(home).choice(home);
        let mut label = named(&choice);
        if matches!(choice.target, Target::Model(_))
            && let Some(login) = self.pick.named(home)
        {
            label.push_str(" · ");
            label.push_str(&login.name);
        }
        (label, choice.folder.unwrap_or_default())
    }

    #[cfg(feature = "desktop")]
    fn desktop_destinations(&self, home: &Home, cx: &Cx) -> Vec<destinations::Destination> {
        self.destinations(home, cx)
    }

    #[cfg(feature = "desktop")]
    fn desktop_pick(&mut self, item: &destinations::Destination, home: &Home, cx: &Cx) -> bool {
        self.apply_destination(item, home, cx)
    }

    #[cfg(feature = "desktop")]
    fn desktop_start(&self, home: &Home, cx: &Cx) -> Option<Choice> {
        let field = self.desktop_prompt()?;
        // Keep project verification, substitutions, commands, and billing
        // reviews on their existing screens. Never reinterpret a name as text.
        if field.text().trim().is_empty()
            || field.text().len() > 8192
            || self.asked(home).is_some()
            || self.unknown(field, &self.pick, home).is_some()
            || self.lit(home).is_some()
            || self.pick.instead(home).is_some()
            || self.pick.project(home).is_some()
            || self.pick.unselected(home)
            || field.session().is_some()
            || picker::refusal(&self.pick, home, cx).is_some()
        {
            return None;
        }
        let choice = self.pick.choice(home);
        let Target::Model(family) = choice.target else {
            return None;
        };
        let model = home
            .models
            .iter()
            .flat_map(|row| &row.models)
            .find(|m| m.family == family)?;
        (Cost::for_family(family) == Cost::Included
            && model.cost == Some(Cost::Included)
            && choice.openrouter_model.is_none()
            && self.paid_choice(&choice, home).is_none()
            && !picker::needs_connection(&choice, home)
            && choice
                .folder
                .as_deref()
                .is_some_and(|s| std::path::Path::new(s).is_absolute()))
        .then_some(choice)
    }

    #[cfg(feature = "desktop")]
    fn desktop_launch(&mut self, home: &Home, cx: &Cx, choice: &Choice) -> Option<Did> {
        if &self.desktop_start(home, cx)? != choice {
            return None;
        }
        // The existing prompt owns operation identity and recovery. Commit only
        // if it produces precisely the subscription start the person reviewed.
        let mut next = self.clone();
        let did = next.start(home, cx, None);
        let Did::And(Then::Ask(HomeRequest::Start {
            key,
            choice: actual,
            prompt,
            from: None,
            instead_of: None,
        })) = &did
        else {
            return None;
        };
        if key.is_empty()
            || actual != choice
            || prompt != self.field.text().trim_end().trim_start_matches('\n')
        {
            return None;
        }
        *self = next;
        Some(did)
    }

    #[cfg(feature = "desktop")]
    fn desktop_edit(&mut self, edit: &mut dyn FnMut(&mut Field) -> bool, home: &Home) -> bool {
        if self.desktop_prompt().is_none() || !edit(&mut self.field) {
            return false;
        }
        self.started = None;
        self.said = None;
        self.history.edited();
        self.pasted(&[], true, home);
        true
    }

    fn head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        if self.review.is_some() {
            return Some(
                Head::of(Which::Prompt).left(vec![Token::new(Tone::Title, "Save default")]),
            );
        }
        if matches!(self.under, Under::OpenRouter(..)) {
            return Some(
                Head::of(Which::Prompt)
                    .left(vec![Token::new(Tone::Changed, "Search OpenRouter")])
                    .right(vec![
                        Token::new(Tone::Dim, "ZDR · pay per use").or(10, "ZDR · $"),
                    ])
                    .tap(Hit::Undo.tap()),
            );
        }
        if let Some(head) = self.paid_head(home, cx) {
            return Some(head);
        }
        ready(home).then(|| match self.voice.now() {
            Some(now) => ends::head_of_voice(self.voice.head(&now), &self.pick, home, cx),
            None => ends::head(&self.shown(home), home, cx),
        })
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        if let Some(review) = &self.review {
            return review.foot(cx);
        }
        if let Under::OpenRouter(search, _) = &self.under {
            return search.foot(cx);
        }
        if !ready(home) {
            return Foot::default();
        }
        if let Some(now) = self.voice.now() {
            let taps = Taps {
                speak: Hit::Speak.tap(),
                cancel: Hit::Undo.tap(),
                enter: Hit::Start.tap(),
            };
            let enter = ends::key(cx, "Enter", "↵");
            let choice = self.pick.choice(home);
            let missing = self.pick.unselected(home) || picker::needs_connection(&choice, home);
            let paid = || self.paid_choice(&choice, home).is_some();
            // A name can be in what somebody says right now.
            let spoken = self.voice.shown(&self.field);
            let field = spoken.as_ref().unwrap_or(&self.field);
            let unknown = || self.asks(field, &self.pick, home);
            let action = match Self::asked_in(field, home) {
                Some((_, SEARCH)) => "search",
                Some(_) => "choose",
                None if missing => "review",
                None if choice.searches_openrouter() => "search",
                None if paid() || unknown() => "finish",
                None => "start",
            };
            let keys = self.voice.keys(&now, enter, action, taps);
            return ends::foot_of_voice(keys, &self.pick, home, cx);
        }
        if let Some(foot) = self.paid_foot(home, cx) {
            return foot;
        }
        let text = self.field.text();
        let (typing, moved) = match self.under {
            Under::Names { moved, .. } => (true, moved),
            _ => (false, false),
        };
        let open = !matches!(self.under, Under::Nothing);
        let typed = names::typing(&self.field).filter(|_| typing);
        let typed = typed.unwrap_or(0..0);
        let command = text[typed.clone()].starts_with('/');
        let letters = names::letters(&text[typed.clone()]);
        let lit = self.lit(home);
        // [prompt.names] What `press_in_names` only takes. OpenRouter opens its search instead.
        let takes = match &lit {
            Some(Word::File(path)) => moved || path != letters,
            Some(SEARCH) => false,
            Some(name) => *name == Word::Folders || moved || command || !name.is(letters),
            None => matches!(self.under, Under::Folders(..)),
        };
        // A name goes away, so it is no prompt yet. A file and any other word stay in it.
        let goes = lit
            .as_ref()
            .is_some_and(|name| !matches!(name, Word::File(_)));
        let asked = self.asked(home).filter(|_| !goes).map(|(_, name)| name);
        let (field, pick) = self.after(home);
        let blank = field.text().trim().is_empty();
        let choice = pick.choice(home);
        let models = matches!(self.under, Under::Models(_));
        let missing = pick.unselected(home) || picker::needs_connection(&choice, home);
        let nowhere = matches!(&self.under, Under::Folders(folders, _)
            if folders.finds_none(home, self.me.as_deref()));
        let enter = match &lit {
            Some(Word::Command(_)) => Enter::Run,
            _ if nowhere => Enter::Nothing,
            _ if takes => Enter::Choose,
            // [prompt.names] The start takes a name after `/model` or `/effort` first.
            _ if asked == Some(SEARCH) => Enter::Search,
            _ if asked.is_some() || missing => Enter::Choose,
            _ if !pick.unselected(home)
                && choice.searches_openrouter()
                && !picker::connections_only(&choice, home) =>
            {
                Enter::Search
            }
            _ if models => Enter::Choose,
            // A reason why the model can't start comes before the question.
            _ if picker::refusal(&pick, home, cx).is_none() && self.asks(&field, &pick, home) => {
                match goes {
                    true => Enter::Choose,
                    false => Enter::Check,
                }
            }
            _ if open && (blank || self.paid_choice(&choice, home).is_some()) => Enter::Choose,
            _ => Enter::Start,
        };
        // The heading of the names says what Esc does.
        let open = open && !typing;
        if let Some(news) = self.news_in_foot(home, cx) {
            // A sign stands before the news about a session that started.
            let about_this = news.sign.is_none();
            let mut foot = news.foot();
            if about_this {
                // The list of models stays open until something is chosen in it.
                let enter = if models && missing {
                    Enter::Nothing
                } else {
                    enter
                };
                foot.right = ends::keys_of(cx, enter, open);
            }
            return foot;
        }
        if let Some(started) = self.started.as_ref()
            && self.news(home, cx).is_some_and(|news| news.opens)
        {
            let Started {
                id,
                choice,
                stood_in,
                ..
            } = started;
            return ends::foot_of_started(choice, *stood_in, id, home, cx);
        }
        if matches!(self.under, Under::Models(_))
            && let Some(c) = picker::selected(&choice, home)
        {
            return ends::on_connection(c, cx, enter);
        }
        let mut foot = match &self.under {
            Under::Models(models) if models.on_ultra() => ends::about_ultra(cx, enter),
            // The keys belong to these lists, also while no model is chosen.
            Under::Folders(..) | Under::Names { .. } if missing => Foot {
                left: Vec::new(),
                right: ends::keys_of(cx, enter, open),
            },
            Under::Nothing
                if !cx.tall
                    && enter == Enter::Start
                    && !pick.unselected(home)
                    && !picker::connections_only(&choice, home)
                    && !matches!(choice.target, Target::Connection(_)) =>
            {
                let keys = ends::of_pick(&pick, home, cx, self.voice.hears());
                let undoes = self.undoes_folder();
                ends::low_foot(&pick, home, cx, &keys, undoes, self.me.as_deref())
            }
            _ => ends::foot(&pick, home, cx, enter, open),
        };
        // No list stands above this name, whose heading would say so.
        if matches!(self.under, Under::Nothing)
            && names::untaken(&self.field).is_some()
            && self.question(home, cx).is_none()
        {
            foot.right.insert(0, ends::esc_text());
        }
        // A `?` is a letter everywhere else in the prompt.
        if self.free() {
            if cx.tiles && (crate::sessions::has_open(home) || home.recently_closed > 0) {
                let grid = Token::new(Tone::Dim, "→ sessions").tap(Hit::Sessions.tap());
                foot.right.insert(0, grid.or(1, ""));
            }
            foot.right.insert(0, ends::all_keys());
        }
        foot
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let me = self.me.as_deref();
        // The text cursor stands where the keys go, and in the list of models they move the
        // highlight.
        let typing = matches!(self.under, Under::Nothing | Under::Names { .. });
        let typing = typing && self.review.is_none();
        let field = Cx {
            focused: cx.focused && typing,
            ..*cx
        };
        let spoken = self.voice.shown(&self.field);
        let shown = spoken.as_ref().unwrap_or(&self.field);
        let mut lines = shown.lines("prompt", HINT, &field);
        let instead = match (&self.review, &self.under) {
            (Some(review), _) => Some(review.lines(cx)),
            (None, Under::OpenRouter(search, _)) => Some(search.lines(cx)),
            _ => None,
        };
        if let Some(rows) = instead {
            // [prompt.models] The draft stays in view above them, and so does the place for a
            // prompt that is about to come back.
            if shown.is_empty() && self.unsent.is_empty() {
                lines.clear();
            }
            lines.extend(rows);
            return lines;
        }
        let news = self.news(home, cx).map(|news| news.lines(cx));
        if !ready(home) {
            // Setup says everything else.
            if let Under::Folders(folders, _) = &self.under {
                lines.extend(news.unwrap_or_default());
                lines.push(Line::heading(LIST, "Folder"));
                lines.extend(folders.field_lines(cx));
            } else if self.said.is_some() {
                lines.extend(news.unwrap_or_default());
            }
            return lines;
        }
        if let Some(terms) = self.paid_lines(home, cx) {
            lines.extend(news.unwrap_or_default());
            lines.extend(terms);
            return lines;
        }
        let pick = self.shown(home);
        let keys = matches!(self.under, Under::Nothing) && self.voice.now().is_none();
        // A refusal or a list can occupy the row that normally shows the
        // project, and the lowest panes have none. Keep the folder visible
        // before Enter can start a session.
        let in_foot = self.news_in_foot(home, cx).is_some();
        let beside = cx.tall || !cx.foot || !keys || in_foot;
        let show_project = pick.project(home).is_some() && !self.field.is_empty() && beside;
        let show_place = (cx.tall && news.is_none())
            || show_project
            || picker::selected(&pick.choice(home), home).is_some()
            || picker::has_connections(home) && matches!(self.under, Under::Models(_));
        if keys
            && news.is_none()
            && !show_project
            && lines.len() + usize::from(show_place) < usize::from(cx.rows)
        {
            lines.extend(picker::team_hint(&pick, home, cx));
        }
        if keys
            && news.is_none()
            && let Some(reason) = defaults::notice(&pick, home)
        {
            for (row, join) in flow(&reason, cx.width.into(), 0) {
                let row = Piece::tap(Tone::Caution, row, Hit::Models.tap());
                lines.push(Line::new("default", vec![row]).joined(join));
            }
        }
        if !in_foot && let Some(news) = news {
            lines.extend(news);
        }
        if show_place {
            // Keep the save action with the folder when the list heading scrolls away.
            let choice = pick.choice(home);
            let save;
            let keys = if keys {
                ends::of_pick(&pick, home, cx, self.voice.hears())
            } else if matches!(self.under, Under::Models(_))
                && let Target::Connection(client) = choice.target
                && picker::can_remember(&choice, home)
            {
                let client = if cx.width < 40 {
                    crate::tiles::brief(client)
                } else {
                    client.name()
                };
                save = format!("Ctrl+S set {client} default");
                vec![(save.as_str(), Hit::Remember(choice))]
            } else {
                Vec::new()
            };
            lines.push(ends::place(
                &pick,
                home,
                cx,
                &keys,
                self.undoes_folder(),
                me,
            ));
        }
        match &self.under {
            Under::Nothing | Under::OpenRouter(..) => {}
            Under::Models(models) => lines.extend(models.lines(&pick, home, cx)),
            Under::Names { files, .. } => {
                let names = self.names(home);
                let commands = matches!(names.0.first(), Some(Word::Command(_)));
                lines.push(ends::picks(commands, cx));
                lines.extend(picker::list(&names, files, &self.pick, home, cx, me));
            }
            Under::Folders(folders, _) => {
                lines.push(Line::heading(LIST, "Folder"));
                lines.extend(folders.lines(home, cx, me));
            }
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if self.review.is_some() {
            if key != Key::plain(key.code) {
                return Did::Done;
            }
            return self.confirm_default(home, key.code);
        }
        let commits = key == Key::plain(Code::Enter)
            && !self.voice.is_open()
            && (matches!(self.under, Under::Models(_) | Under::OpenRouter(..))
                || matches!(self.lit(home), Some(Word::Target(_) | Word::Again(_)))
                || matches!(self.asked(home), Some((_, Word::Target(_)))));
        let check = if commits {
            Check::Refresh
        } else {
            Check::Preview
        };
        self.handle_key(key, home, cx, check)
    }

    fn awaits_text(&self) -> bool {
        let types = matches!(self.under, Under::Folders(..) | Under::OpenRouter(..))
            || self.voice.is_open();
        self.field.is_empty() && !types
    }

    /// The letters were the start of a sentence, so the last one never chose anything.
    fn take_back(&mut self, _asked: Option<&HomeRequest>, _home: &Home, _cx: &Cx) {
        if let Some(before) = self.taken.pop() {
            self.pick = before;
            self.under = Under::Nothing;
        }
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        self.tap_at(tap, 0, home, cx)
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        if self.review.is_some() {
            return match tap.0.as_str() {
                defaults::ACCEPT => self.confirm_default(home, Code::Enter),
                defaults::CANCEL => self.confirm_default(home, Code::Esc),
                _ => Did::Done,
            };
        }
        self.note_ultra(home);
        let hit = Hit::read(tap);
        if hit != Some(Hit::Microphone) {
            self.unsay(cx);
        }
        self.now = cx.now;
        if let Some(action @ (Hit::StartPaid(_) | Hit::RefreshPaid(_) | Hit::Resolve(_))) = &hit {
            return self.paid_action(action, home, cx);
        }
        if let Under::OpenRouter(search, _) = &mut self.under {
            match hit {
                Some(Hit::OpenRouter(id)) if search.contains(&id) => {
                    self.choose_openrouter(id);
                    self.keep_choice(home, Check::Refresh);
                }
                Some(Hit::Filters) => {
                    return self.search_key(Key::plain(Code::Char('*')), home, cx);
                }
                Some(Hit::Undo) => return self.search_key(Key::plain(Code::Esc), home, cx),
                Some(Hit::Start) => return self.key(Key::plain(Code::Enter), home, cx),
                _ if search.tap(tap, cell, cx) => {}
                // A tap on the draft goes back to it.
                _ if self.field.tap(tap, cell, cx) => {
                    self.under = Under::Nothing;
                    self.update_paid(home, Check::Preview);
                }
                _ => {}
            }
            return Did::Done;
        }
        // These three stand for their keys, whatever those do at the moment.
        let key = match hit {
            Some(Hit::Speak) => Some(Code::F2),
            Some(Hit::Undo) => Some(Code::Esc),
            Some(Hit::Start) => Some(Code::Enter),
            _ => None,
        };
        if let Some(code) = key.filter(|_| ready(home)) {
            self.started = None;
            return self.key(Key::plain(code), home, cx);
        }
        self.hear(home, cx);
        if self.voice.sends() {
            return Did::Done;
        }
        self.let_voice(Dictation::stop);
        if let Under::Folders(folders, _) = &mut self.under
            && folders.tap(tap, cell, cx)
        {
            self.started = None;
            return Did::Done;
        }
        if self.field.tap(tap, cell, cx) {
            self.started = None;
            self.under = Under::Nothing;
            self.update_paid(home, Check::Preview);
            return Did::Done;
        }
        // Without a login, the row that was tapped is gone.
        let Some(hit) = hit.filter(|_| ready(home)) else {
            return Did::Pass;
        };
        if hit == Hit::Open {
            return self.open_started(home);
        }
        if hit == Hit::Microphone {
            self.voice.open_microphone_settings();
            return Did::Done;
        }
        self.started = None;
        if let Hit::Remember(shown) = &hit {
            return if matches!(self.under, Under::Models(_))
                && *shown == self.pick.choice(home)
                && picker::can_remember(shown, home)
            {
                self.make_default(home)
            } else {
                Did::Done
            };
        }
        if picker::restricted(home)
            && matches!(
                &hit,
                Hit::Login(_)
                    | Hit::Raise
                    | Hit::Ultra
                    | Hit::MakeDefault
                    | Hit::Pick(Word::Again(Choice {
                        target: Target::Model(_) | Target::Mission,
                        ..
                    }))
                    | Hit::Pick(
                        Word::Client(_)
                            | Word::Target(_)
                            | Word::Effort(_)
                            | Word::Command(Command::Mission | Command::Effort | Command::Default)
                    )
            )
        {
            return Did::Done;
        }
        match &hit {
            Hit::Pick(word) => {
                // A delayed tap names the revision it saw, even after rows move.
                if let Word::Again(choice) = word
                    && matches!(choice.target, Target::Connection(_))
                    && picker::selected(
                        &Choice {
                            folder: self.pick.choice(home).folder,
                            ..choice.clone()
                        },
                        home,
                    )
                    .is_none()
                {
                    return Did::Done;
                }
                let did = self.choose(word, home);
                let check = if matches!(word, Word::Target(_) | Word::Again(_))
                    // The search that opened belongs to no model yet.
                    && !matches!(self.under, Under::OpenRouter(..))
                    && self.paid_choice(&self.pick.choice(home), home).is_some()
                {
                    self.under = Under::Nothing;
                    Check::Refresh
                } else {
                    Check::Preview
                };
                self.keep_choice(home, check);
                return did;
            }
            Hit::Login(login) => {
                let did = self.start_on(login, home);
                self.keep_choice(home, Check::Preview);
                return did;
            }
            // The letters of "folder" were on their way to a list, and this opens one.
            Hit::Models | Hit::Folders if self.lit(home) == Some(Word::Folders) => {
                self.drop_typed();
            }
            Hit::Models => self.drop_command(Command::Model, home),
            _ => {}
        }
        self.accept(home);
        match hit {
            Hit::Models => match mem::take(&mut self.under) {
                Under::Models(_) => {}
                Under::Folders(_, models) => self.under = Under::back_to(models),
                _ => self.open_models(home),
            },
            Hit::Raise => self.pick.raise(home),
            Hit::Ultra => self.pick.switch_ultra(home),
            Hit::Folders => self.open_folders(),
            Hit::MakeDefault if !matches!(self.pick.choice(home).target, Target::Connection(_)) => {
                return self.make_default(home);
            }
            Hit::MakeDefault | Hit::Remember(_) => {}
            Hit::Sessions => return Did::And(Then::Focus(Which::Sessions)),
            Hit::Keys => return Did::And(Then::Keys),
            Hit::OpenRouter(_)
            | Hit::Filters
            | Hit::Open
            | Hit::Undo
            | Hit::Speak
            | Hit::Microphone
            | Hit::Start
            | Hit::StartPaid(_)
            | Hit::RefreshPaid(_)
            | Hit::Resolve(_)
            | Hit::Pick(_)
            | Hit::Login(_) => {}
        }
        self.update_paid(home, Check::Preview);
        Did::Done
    }

    fn has_input(&self, _home: &Home, _cx: &Cx) -> bool {
        true
    }

    fn focus_input(&mut self, home: &Home, cx: &Cx) -> bool {
        if self.voice.is_open() {
            return true;
        }
        match &mut self.under {
            Under::Folders(folders, _) => folders.focus_input(cx),
            Under::OpenRouter(search, _) => search.field.tap_beside(cx),
            Under::Models(_) | Under::Names { .. } | Under::Nothing => {
                self.under = Under::Nothing;
                self.started = None;
                self.field.tap_beside(cx);
                self.update_paid(home, Check::Preview);
            }
        }
        true
    }

    fn field(&mut self) -> Option<&mut Field> {
        // The question about a default takes the keys.
        self.review.is_none().then(|| self.typed_in())
    }

    fn lend(&mut self, cut: &Cut, clip: &Cut) {
        // A paste ends that question.
        self.typed_in().lend(cut, clip);
    }

    fn flashes(&mut self, home: &Home) -> Option<Tap> {
        let (chosen, ultra) = self.ultra(home);
        // Only for the model that was chosen already, and not when a session took it away.
        let before = self.before.take();
        let switched = before.is_some_and(|before| before == (chosen, !ultra));
        (mem::take(&mut self.flash) || switched).then(|| Tap(Hit::Raise.tap()))
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        self.insert_paste(text, home, cx, true)
    }

    fn paste_fragment(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        self.insert_paste(text, home, cx, false)
    }

    fn edited(&mut self, text: String, home: &Home, _cx: &Cx) -> Did {
        // Editors end a file with a line end.
        let text = text.strip_suffix('\n').unwrap_or(&text);
        if text == self.field.text() {
            return Did::Done;
        }
        let (names, rest) = names::split(text, home, true, true);
        let before = names::asked(&self.field);
        let fits = self.field.set(rest);
        // Nobody knows what became of each letter. What Esc said counts only for the same command.
        if names::asked(&self.field) != before {
            self.field.keep_none();
        }
        self.history.edited();
        self.pasted(&names, fits, home)
    }

    fn leave(&mut self) {
        self.review = None;
        self.let_voice(Dictation::stop);
        self.under = Under::Nothing;
        // What went well has been read. A problem stays until the person types.
        self.started = None;
        self.said.take_if(|said| said.tone == Tone::Done);
    }

    fn focus(&mut self, here: bool, home: &Home, _cx: &Cx) {
        if here {
            self.voice.close_guide();
            self.update_paid(home, Check::Preview);
        }
    }

    fn set_motion(&mut self, enabled: bool) {
        self.voice.set_motion(enabled);
    }

    fn hush(&mut self) -> bool {
        self.let_voice(Dictation::hush).0
    }

    fn misheard(&mut self) -> bool {
        mem::take(&mut self.unread)
    }

    fn waits(&self) -> bool {
        !self.unsent.is_empty() && self.field.is_empty() && !self.voice.is_open()
    }

    /// The oldest prompt that didn't start comes back into the empty box, also above an open list.
    fn put_back(&mut self, home: &Home, cx: &Cx) {
        if !self.waits() {
            return;
        }
        let (start, why) = self.unsent.remove(0);
        // Undo still leads to what was cleared before it.
        self.field.bring(start.field.clone());
        self.keep_as_sent();
        self.history.edited();
        self.give_back(start.pick(), home);
        self.keep_folder = true;
        self.field.belongs_to(start.from.clone());
        self.again = Some(start);
        self.started = None;
        self.say(Tone::Low, why, cx.now + READ);
        self.keep_choice(home, Check::Preview);
        if let Some(models) = self.under.models() {
            models.follow(&self.pick, home);
        }
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        self.paid.completed();
        self.projects.refresh(&self.history, &home.choices.projects);
        if picker::restricted(home) && matches!(self.under, Under::OpenRouter(..)) {
            self.under = Under::Nothing;
        }
        if let Under::OpenRouter(search, _) = &mut self.under {
            search.completed();
        }
        if let Under::Folders(folders, _) = &mut self.under {
            folders.completed();
        }
        self.hear(home, cx);
        // macOS can take its time to ask, and the highlight may have gone on meanwhile.
        if !cx.focused {
            self.hush();
        }
        self.look_again(home);
        // Keep typing in the active search if the list of logins disappears.
        if !ready(home) {
            match &mut self.under {
                Under::Folders(_, models) | Under::OpenRouter(_, models) => *models = None,
                _ => self.under = Under::Nothing,
            }
        }
        if let Some(shell) = &home.choices.typed {
            self.come_from(shell);
        }
        // A withdrawn checkout must not redirect Enter to the previous folder
        // or a different checkout that took its place. Send the identity the
        // person saw for revalidation, unless they undo or choose a folder.
        if self
            .pick
            .project(home)
            .is_some_and(|p| !home.choices.projects.contains(p))
        {
            self.keep_folder = true;
        }
        self.keep_choice(home, Check::Preview);
        // A folder can become bound while the highlight is on effort or Ultra.
        if let Under::Models(models) = &mut self.under
            && picker::connections_only(&self.pick.choice(home), home)
        {
            models.follow(&self.pick, home);
        }
    }

    fn wants(&mut self, _home: &Home, _cx: &Cx) -> Option<HomeRequest> {
        self.wish.take()
    }

    fn hears(&self) -> bool {
        self.voice.hears()
    }

    fn has_draft(&self) -> bool {
        !self.free() || !self.unsent.is_empty()
    }

    fn is_busy(&self) -> bool {
        self.voice.is_open()
    }

    fn inspected(&self) -> Option<&str> {
        matches!(self.under, Under::Models(_)).then_some("models")
    }

    /// All rows of the list are about one choice, so they share what stands beside them.
    fn preview(&self, _key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        match self.under {
            Under::Models(_) => picker::preview(&self.shown(home), home, cx),
            _ => Vec::new(),
        }
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        // A draft from the list must leave requests from the prompt in order.
        if matches!(reply, HomeReply::Draft { .. })
            && let HomeRequest::Open { session, .. } = to
            && matches!(self.asks.front(), Some(Ask::Open(id)) if id == session)
        {
            self.asks.pop_front();
            if !self.asks.is_empty() {
                return self.send();
            }
        }
        let draft = matches!(reply, HomeReply::Draft { .. });
        let did = self.reply(reply, home, cx);
        if draft
            && matches!(did, Did::And(Then::Focus(Which::Prompt)))
            && let HomeRequest::Open { session, .. } = to
        {
            self.field.belongs_to(Some(session.clone()));
        }
        did
    }

    fn reply(&mut self, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        let until = cx.now + READ;
        if let HomeReply::Draft { prompt, choice } = reply {
            if !self.free() || self.starting().is_some() {
                return Did::And(Then::Say(
                    "Finish or clear the current prompt before opening this request.".into(),
                ));
            }
            if !self.field.paste(&prompt) {
                return Did::And(Then::Say(TOO_LONG.into()));
            }
            self.history.edited();
            self.pick = Pick::of(&choice);
            self.keep_folder = true;
            (self.again, self.started) = (None, None);
            self.keep_as_sent();
            let notice = match choice.target {
                Target::Model(family) if Cost::for_family(family) == Cost::PerRequest => {
                    "No saved conversation. Press Enter to review the cost in the pane."
                }
                _ => "This session has no conversation to open. Enter starts it again.",
            };
            self.say(Tone::Low, notice, 0);
            return Did::And(Then::Focus(Which::Prompt));
        }
        match (self.asks.pop_front(), reply) {
            (Some(Ask::Start(start)), HomeReply::Started { id }) => {
                // The request of a closed session has that session's limits, which Up wouldn't
                // bring back with it.
                if start.from.is_none() && !matches!(start.choice.target, Target::Connection(_)) {
                    self.history.started(&start.prompt);
                    self.projects.names(&home.choices.projects);
                    if start.choice.target == Target::Mission
                        || !self
                            .projects
                            .named_destination(&start.prompt, start.choice.folder.as_deref())
                    {
                        self.history.exclude_from_projects(&start.prompt);
                    }
                    self.projects.refresh(&self.history, &home.choices.projects);
                }
                if self.starting().is_none() && self.quiet_since(&start) {
                    self.started = Some(Started {
                        id,
                        choice: start.choice,
                        stood_in: start.instead_of.is_some(),
                        less: start.less,
                    });
                }
            }
            (Some(Ask::Start(mut start)), reply) => {
                if start.paid {
                    self.paid.clear();
                    start.review = None;
                    if matches!(
                        reply,
                        HomeReply::Refused {
                            why: Refusal::Changed,
                            ..
                        }
                    ) {
                        start.key = new_key();
                    }
                }
                let why = match reply {
                    HomeReply::Refused { say, .. } => start.refusal(say, self.me.as_deref()),
                    _ => CUT_OFF.into(),
                };
                self.unsent.push((*start, why.clone()));
                self.say(Tone::Low, why, until);
            }
            // A start that came after it has the newer words.
            (Some(Ask::Change { edit, .. }), HomeReply::Done) if self.starting().is_none() => {
                let words = defaults::result(home, &edit, self.saving_in());
                self.say(Tone::Done, words, until);
                self.flash = true;
            }
            (Some(Ask::Default(choice)), HomeReply::Done) if self.starting().is_none() => {
                let words = match (choice.target, choice.connection_id()) {
                    (Target::Connection(client), Some(id)) => {
                        format!("{id} is your {} default.", client.name())
                    }
                    _ => format!("{} is the default.", named(&choice)),
                };
                self.say(Tone::Done, words, until);
                self.flash = true;
            }
            (Some(Ask::Open(_)), HomeReply::Done) => self.started = None,
            (_, HomeReply::Refused { say, .. }) => self.say(Tone::Low, say, until),
            _ => {}
        }
        self.update_paid(home, Check::Preview);
        self.send()
    }

    fn save(&self) -> Value {
        let pending: Vec<_> = self
            .asks
            .iter()
            .filter_map(|ask| match ask {
                Ask::Start(start) => Some(start.as_ref()),
                _ => None,
            })
            .collect();
        // [prompt.start] A rollback must never turn an inferred start into
        // an ordinary one. Keep the whole queue together to preserve order.
        let key = if pending.iter().any(|start| start.paid) {
            "openrouter_queue"
        } else if pending.iter().any(|start| start.route.is_some()) {
            "project_queue"
        } else {
            "pending"
        };
        let kept = self.voice.kept(&self.field);
        let field = kept.as_ref().unwrap_or(&self.field);
        json!({
            "from": field.session(),
            "field": field.save(),
            "history": self.history,
            "project_exclusions": self.history.exclusions(),
            "pick": self.pick,
            "unsent": self.unsent,
            (key): pending,
            "again": self.again,
            "came_from": self.came_from,
        })
    }

    fn restore(&mut self, saved: Value) {
        /// One damaged value loses none of the others.
        fn read<T: DeserializeOwned + Default>(saved: &Value) -> T {
            T::deserialize(saved).unwrap_or_default()
        }
        let shell = self.came_from.take();
        self.field.restore(saved["field"].clone());
        self.history = read(&saved["history"]);
        self.history
            .restore_exclusions(&saved["project_exclusions"]);
        self.pick = read(&saved["pick"]);
        self.keep_folder = !self.field.is_empty();
        self.field.belongs_to(read(&saved["from"]));
        self.asks = pending(&saved).collect();
        self.unsent = read(&saved["unsent"]);
        self.again = read(&saved["again"]);
        self.came_from = read(&saved["came_from"]);
        if let Some(shell) = shell {
            self.come_from(&shell);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fit;
    use crate::layout::{Margins, Scroll, Stack, What};
    use crate::picker::tests::sample;
    use crate::sample::{NOW, first_run};
    use crate::view::{CHOICE, CellWidth, Mark};
    use proptest::prelude::*;
    use std::collections::{BTreeMap, HashSet};
    use vapor_proto::home::{Client, Effort, Family, LoginState, Refusal, Room};

    mod asked;
    mod connections;
    mod draft;
    mod flash;
    mod instead;
    mod limits;
    mod openrouter;
    mod paid;
    mod projects;
    mod refused;
    mod spoken;

    const TEXT: &str = "Fix the flaky upload test ";

    /// A prompt, the daemon's state, and what the prompt asked for.
    struct Try {
        prompt: Prompt,
        home: Home,
        cx: Cx,
        sent: Vec<HomeRequest>,
    }

    /// Keys such as `tab` and `shift+tab`. Any other word is typed letter by letter.
    fn keys(words: &str) -> Vec<Key> {
        let word = |word: &str| -> Vec<Key> {
            let name = word
                .trim_start_matches("shift+")
                .trim_start_matches("ctrl+");
            let codes = match name {
                "enter" => vec![Code::Enter],
                "tab" => vec![Code::Tab],
                "esc" => vec![Code::Esc],
                "back" => vec![Code::Backspace],
                "up" => vec![Code::Up],
                "down" => vec![Code::Down],
                "left" => vec![Code::Left],
                "right" => vec![Code::Right],
                "home" => vec![Code::Home],
                "space" => vec![Code::Char(' ')],
                "f2" => vec![Code::F2],
                letters => letters.chars().map(Code::Char).collect(),
            };
            let key = |code| Key {
                shift: word.starts_with("shift+"),
                ctrl: word.starts_with("ctrl+"),
                ..Key::plain(code)
            };
            codes.into_iter().map(key).collect()
        };
        words.split_whitespace().flat_map(word).collect()
    }

    impl Try {
        fn empty() -> Self {
            Self {
                prompt: Prompt {
                    me: Some("/Users/me".into()),
                    ..Prompt::default()
                },
                home: sample(),
                cx: Cx {
                    width: 75,
                    rows: 10,
                    focused: true,
                    now: NOW,
                    utc_offset: 0,
                    pictures: false,
                    room: None,
                    tall: false,
                    foot: true,
                    tiles: false,
                    beside: None,
                },
                sent: Vec::new(),
            }
        }

        fn new() -> Self {
            let mut t = Self::empty();
            t.paste(TEXT);
            t
        }

        fn note(&mut self, did: Did) -> Did {
            if let Did::And(Then::Ask(request)) = &did {
                self.sent.push(request.clone());
            }
            did
        }

        fn press(&mut self, words: &str) -> Did {
            let mut did = Did::Done;
            for key in keys(words) {
                did = self.prompt.key(key, &self.home, &self.cx);
                did = self.note(did);
            }
            did
        }

        fn paste(&mut self, text: &str) {
            assert_eq!(self.prompt.paste(text, &self.home, &self.cx), Did::Done);
        }

        /// An answer comes while nobody presses a key.
        fn reply(&mut self, reply: HomeReply) {
            let did = self.prompt.reply(reply, &self.home, &self.cx);
            self.note(did);
            self.still();
        }

        /// The keys have been still for a moment.
        fn still(&mut self) {
            if self.prompt.waits() {
                self.prompt.put_back(&self.home, &self.cx);
            }
        }

        fn refuse(&mut self, say: &str) {
            self.reply(HomeReply::Refused {
                why: Refusal::Rex,
                say: say.into(),
            });
        }

        /// The daemon says that the person typed `vapor` in this folder at this time.
        fn typed_in(&mut self, folder: &str, at: Secs) {
            let folder = folder.into();
            self.home.choices.typed = Some(TypedIn { folder, at });
            self.prompt.changed(&self.home, &self.cx);
        }

        /// The screen starts again in this shell, or not from a shell.
        fn restart(&mut self, shell: Option<TypedIn>) {
            let saved = self.prompt.save();
            self.prompt = shell.map_or_else(Prompt::default, Prompt::opened_in);
            self.prompt.restore(saved);
            self.note(self.prompt.send());
        }

        /// The heading, the rows, and the last row of the screen.
        fn lines(&self) -> Vec<Line> {
            let cx = &self.cx;
            let head = self.prompt.head(&self.home, cx);
            let head = head.map_or_else(Vec::new, |head| head.rows(cx.width, false, true));
            let rows = self.prompt.lines(&self.home, cx);
            let foot = self.prompt.foot(&self.home, cx);
            let foot = Line {
                key: "foot".into(),
                ..fit::line(foot.left, foot.right, cx.width)
            };
            head.into_iter().chain(rows).chain([foot]).collect()
        }

        /// The last row of the screen.
        fn foot(&self) -> String {
            self.lines().pop().unwrap().text()
        }

        /// Taps the word that reads `text`.
        fn tap(&mut self, text: &str) {
            let lines = self.lines();
            let pieces = lines.iter().flat_map(|l| l.left.iter().chain(&l.right));
            let tap = pieces.into_iter().find_map(|p| match p {
                Piece::Text { text: t, tap, .. } if t.trim() == text => tap.clone(),
                _ => None,
            });
            let tap = tap.unwrap_or_else(|| panic!("nothing to tap reads {text}"));
            let did = self.prompt.tap(&tap, &self.home, &self.cx);
            self.note(did);
        }

        fn text(&self) -> &str {
            self.prompt.field.text()
        }

        /// What the heading says that Enter starts, and where.
        fn head(&self) -> String {
            let head = self.prompt.head(&self.home, &self.cx).unwrap();
            let words = head.rows(self.cx.width, false, true).remove(0).text();
            words.trim_start_matches("♨︎ ").to_owned()
        }

        /// The news of the prompt, or else its heading.
        fn line(&self) -> String {
            match self.prompt.news(&self.home, &self.cx) {
                Some(news) => {
                    let lines = news.lines(&self.cx);
                    lines.iter().map(Line::text).collect::<Vec<_>>().join(" ")
                }
                None => self.head(),
            }
        }

        /// The folder that stands under the prompt of a tall pane.
        fn place(&self) -> String {
            let cx = Cx {
                tall: true,
                ..self.cx
            };
            let lines = self.prompt.lines(&self.home, &cx);
            let row = lines.iter().find(|line| line.key == CHOICE).unwrap();
            Line::new("", row.left.clone()).text()
        }

        /// The key, the prompt, and the choice of every start.
        fn starts(&self) -> Vec<(String, String, String)> {
            let start = |request: &HomeRequest| match request {
                HomeRequest::Start {
                    key,
                    prompt,
                    choice,
                    ..
                }
                | HomeRequest::StartInProject {
                    key,
                    prompt,
                    choice,
                    ..
                } => Some((key.clone(), prompt.clone(), names::words(choice))),
                _ => None,
            };
            self.sent.iter().filter_map(start).collect()
        }

        /// The rows as a pane this wide shows them, from one cell before the words, with
        /// `[ ]` around what is highlighted.
        fn drawn(&self, cols: u16) -> String {
            let margins = Margins::of(cols);
            let mut wide = Self {
                prompt: self.prompt.clone(),
                home: self.home.clone(),
                cx: self.cx,
                sent: Vec::new(),
            };
            wide.cx.width = margins.width;
            let stack = Stack {
                head: wide.lines(),
                ..Stack::default()
            };
            let frame = stack.place(cols, 60, &mut Scroll::default());
            let mut out = String::new();
            for row in frame.rows.iter().skip_while(|row| row.spots.is_empty()) {
                let mut cells = vec![" "; usize::from(cols)];
                for spot in &row.spots {
                    if spot.what == What::Mark(Mark::Vapor) {
                        cells[usize::from(spot.x)] = Mark::SIGN;
                    }
                    let What::Words(text, tone) = &spot.what else {
                        continue;
                    };
                    let (first, last) = (spot.x, spot.x + spot.width - 1);
                    let mut x = usize::from(first);
                    for (letter, width) in crate::view::letters(text.as_str()) {
                        cells[x] = letter;
                        if width > 1 {
                            cells[x + 1..x + width].fill("");
                        }
                        x += width;
                    }
                    if *tone == Tone::On {
                        cells[usize::from(first)] = "[";
                        cells[usize::from(last)] = "]";
                    }
                }
                let edge = usize::from(margins.left) - 1;
                if row.key.starts_with("name ") && row.marked {
                    cells[edge] = "▸";
                }
                let row = cells[edge..].concat();
                out.push_str(row.trim_end());
                out.push('\n');
            }
            out
        }

        /// The column beside the prompt, this many cells wide.
        fn beside(&self, width: u16) -> String {
            let cx = Cx { width, ..self.cx };
            let row = |line: Line| {
                let [left, right] = [line.left, line.right].map(|p| Line::new("", p).text());
                let free = usize::from(width) - left.width();
                format!("{left}{right:>free$}").trim_end().to_owned() + "\n"
            };
            let lines = self.prompt.preview("prompt", &self.home, &cx);
            lines.into_iter().map(row).collect()
        }
    }

    // ---- The drawings ----

    /// Astra in the list, with Antigravity away.
    fn drawing() -> Try {
        let mut t = Try::new();
        crate::sample::name_models(&mut t.home);
        for model in &mut t.home.models[2].models {
            // It is 3:20pm.
            model.room = Room::UsedUp {
                until: Some(NOW + 9_600),
            };
        }
        t.press("tab down");
        t
    }

    // [prompt.default] Saving Astra from the picker changes the Codex model alone.
    #[test]
    fn saving_astra_names_the_client_and_points_to_home_settings() {
        for cols in [40, 60, 80] {
            let mut t = drawing();
            t.cx.width = Margins::of(cols).width;
            let shown = t.drawn(cols);
            assert!(
                shown
                    .lines()
                    .any(|l| l.contains("Models") && l.contains("Codex default")),
                "{shown}"
            );
            t.tap(if cols == 80 {
                "Ctrl+S Codex default"
            } else {
                "⌃S Codex default"
            });
            assert!(matches!(
                &t.sent[..],
                [HomeRequest::ChangeDefault {
                    edit: DefaultEdit::Model {
                        client: Client::Codex,
                        model: Some(Family::Astra),
                        ..
                    },
                    ..
                }]
            ));
            t.reply(HomeReply::Done);
            let said = t.line();
            assert!(
                said.contains("Esc") && said.contains("F4") && said.contains("Home"),
                "{said}"
            );
            assert_eq!(t.text(), TEXT);
        }
    }

    // [prompt.default] Saving the same model twice shouldn't claim that Home changed.
    #[test]
    fn saving_astra_names_home_even_when_codex_already_uses_it() {
        for keys in ["@astra space ctrl+s", "@astra space /default enter"] {
            let mut t = Try::empty();
            t.home.choices.personal.models = vec![Family::Astra];
            t.press(keys);
            assert!(t.sent.is_empty());
            let said = t.line();
            assert!(
                said.contains("Codex")
                    && said.contains("Home starts with Claude")
                    && said.contains("F4")
                    && !said.contains("Esc"),
                "{keys}: {said}"
            );
        }
    }

    // [prompt.models]
    #[test]
    fn astra_offers_persistent_by_key_and_tap() {
        for cols in [40, 60, 80] {
            let mut t = drawing();
            t.cx.width = cols;
            let shown = t.drawn(cols);
            assert!(
                shown.lines().any(|line| line.contains("persistent")
                    && !line.contains("Astra")
                    && !line.contains("astra")),
                "{shown}"
            );
            t.tap("max");
            t.tap("persistent");
            assert_eq!(
                names::words(&t.prompt.pick.choice(&t.home)),
                "Astra persistent"
            );
            t.press("shift+tab");
            assert_eq!(
                names::words(&t.prompt.pick.choice(&t.home)),
                "Astra max Ultra"
            );
            t.press("shift+tab");
            assert_eq!(names::words(&t.prompt.pick.choice(&t.home)), "Astra low");
            t.press("esc");
            assert_eq!(names::words(&t.prompt.pick.choice(&t.home)), "Opus max");
        }
    }

    // [prompt.models]
    #[test]
    fn the_models_look_like_the_drawing_on_a_wide_pane() {
        let want = " ♨︎ Codex · Astra 6.3 · persistent                              coa 18% ~25h
 Fix the flaky upload test
 Models                        arrows · Enter choose · Ctrl+S Codex default
 API or cloud · vapor connections add
 Claude       Opus 5.6   Sonnet  Fable                       cla 62% to reset
 Codex       [Astra 6.3] Sol     Terra                       coa 18% ~25h
 Antigravity  Neon  Carbon  Helium  Claude Opus  Claude Sonnet    back at 6pm
 OpenCode     Kimi K3.1 Pro $  GLM 5.4 $  Mistral 5 Flash $
              Search OpenRouter $  Qwen4 35B local
 Mission      a manager picks the models
 Effort                                                     Shift+Tab cycle
 low  medium  high  xhigh  max  persistent                       U  Ultra off
 Recent       1 Sol xhigh  2 Fable max  3 Terra low
 gpt-6.3-astra persistent · coa                       Esc undo · Enter choose
";
        assert_eq!(drawing().drawn(80), want);
    }

    // [screen.rows] [prompt.models]
    #[test]
    fn wrapped_choices_in_the_model_list_visit_each_visible_row() {
        let mut t = drawing();
        t.cx.width = Margins::of(54).width;
        for (key, word) in [
            ("down", "[Neon]"),
            ("down", "[Claude Opus]"),
            ("down", "[Kimi K3.1 Pro]"),
            ("right", "[GLM 5.4]"),
            ("left", "[Kimi K3.1 Pro]"),
            ("down", "[Mistral 5 Flash]"),
            ("right", "[Search OpenRouter]"),
            ("left", "[Mistral 5 Flash]"),
            ("down", "[Qwen4 35B]"),
            ("up", "[Mistral 5 Flash]"),
            ("up", "[Kimi K3.1 Pro]"),
        ] {
            t.press(key);
            let rows = t.drawn(54);
            assert!(rows.contains(word), "{key} expected {word}\n{rows}");
        }
        t.press("esc");
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
    }

    // [screen.rows] [prompt.models]
    #[test]
    fn wrapped_choices_skip_connection_notes_and_come_back_to_the_model() {
        for cols in [40, 60, 80, 120] {
            let mut t = Try::new();
            t.cx.width = Margins::of(cols).width;
            t.home.choices.connections = crate::sample::connections().choices.connections;
            let before = t.prompt.pick.choice(&t.home);
            t.press("tab up");
            assert_eq!(t.prompt.pick.choice(&t.home).target, Target::Mission);
            for i in (0..t.home.choices.connections.len()).rev() {
                t.press("up");
                assert_eq!(
                    t.prompt.pick.choice(&t.home).login,
                    Some(t.home.choices.connections[i].token())
                );
            }
            t.press("up");
            assert!(matches!(
                t.prompt.pick.choice(&t.home).target,
                Target::Model(_)
            ));
            t.press("down");
            assert_eq!(
                t.prompt.pick.choice(&t.home).connection_id(),
                Some("payments")
            );
            t.press("esc");
            assert_eq!(t.prompt.pick.choice(&t.home), before);
            assert!(t.sent.is_empty());
        }
    }

    // [screen.rows] [prompt.models]
    #[test]
    fn wrapped_choices_in_effort_include_persistent_and_ultra() {
        let mut t = Try::empty();
        t.cx.width = Margins::of(40).width;
        t.press("@astra space @low space /effort enter");
        assert!(t.drawn(40).contains("[low]"));
        t.press("down");
        assert!(t.drawn(40).contains("[persistent]"));
        t.press("right");
        assert!(t.drawn(40).contains("[Ultra off]"));
        t.press("up");
        assert!(t.drawn(40).contains("[xhigh]"));
        assert!(t.sent.is_empty());
    }

    #[test]
    fn the_models_look_like_the_drawing_on_a_split_pane() {
        let want = " ♨︎ Codex · Astra 6.3 · persistent    coa 18% ~25h
 Fix the flaky upload test
 Models      arrows · ↵ choose · ⌃S Codex default
 API or cloud · vapor connections add
 Claude  Opus 5.6  Sonnet  Fable   cla 62% to reset
 Codex  [Astra 6.3] Sol  Terra     coa 18% ~25h
 Antgrv  Neon  Carbon  Helium           back at 6pm
         Claude Opus  Claude Sonnet
 OpnCde  Kimi K3.1 Pro $  GLM 5.4 $
         Mistral 5 Flash $  Search OpenRouter $
         Qwen4 35B local
 Mission  a manager picks the models
 Effort                                  ⇧⇥ cycle
 low  med  high  xhigh  max
 persistent  Ultra off
 Recent  1 Sol xhigh  2 Fable max  3 Terra low
 gpt-6.3-astra persistent · coa      Esc · ↵ choose
";
        assert_eq!(drawing().drawn(54), want);
    }

    #[test]
    fn the_models_leave_room_for_a_thumb_on_a_phone() {
        let want = " ♨︎ Astra · persistent     coa 18%
 Fix the flaky upload test
 Models     ↵ choose · ⌃S default
 API or cloud
 vapor connections add
 Claude  Opus   Sonnet  Fable

 Codex  [Astra] Sol     Terra

 Antgrv  Neon  Carbon  Helium

         Claude Opus

         Claude Sonnet

 OpnCde  Kimi K3.1 Pro $

         GLM 5.4 $

         Mistral 5 Flash $

         Search OpenRouter $

         Qwen4 35B local

 Mission  a manager picks

 Effort                  ⇧⇥ cycle
 low  med  high  xhigh  max

 persistent  Ultra off

 Recent  1 Sol xhigh  2 Fable max

 Set Codex default
 coa                      ↵ choose
";
        assert_eq!(drawing().drawn(36), want);
    }

    #[test]
    fn no_width_from_a_small_phone_on_cuts_a_word_of_the_list() {
        for cols in 30..=170 {
            let drawn = drawing().drawn(cols);
            assert!(!drawn.contains('…'), "at {cols}\n{drawn}");
        }
    }

    #[test]
    fn nothing_moves_in_the_list_while_the_choice_changes() {
        for cols in [36, 54, 80, 156] {
            let mut t = drawing();
            let rows = t.drawn(cols).lines().count();
            // Astra has six levels, Opus five, Carbon three, Kimi none, and a mission needs no
            // model. Past the last model come the levels, and then Ultra.
            for keys in [
                "up",
                "right",
                "right right right right right",
                "space",
                "up down down",
                "down left",
                "down",
                "down",
            ] {
                t.press(keys);
                let drawn = t.drawn(cols);
                assert_eq!(drawn.lines().count(), rows, "{keys} at {cols}\n{drawn}");
            }
        }
    }

    // [prompt.models]
    #[test]
    fn preview_follows_the_highlight_without_saving_a_default() {
        let mut t = Try::new();
        picker::tests::all_logins(&mut t.home);
        t.home.models[0].models[1].by_effort =
            vec![(Effort::Low, vec!["claude-a".into(), "claude-b".into()])];
        t.press("tab");
        assert!(t.beside(60).contains("Uses Claude B first, then Claude A."));
        t.press("shift+tab shift+tab");
        let preview = t.beside(60);
        assert!(
            preview.contains("Uses Claude A first, then Claude B."),
            "{preview}"
        );
        assert!(t.sent.is_empty());
    }

    // [prompt.models]
    #[test]
    fn beside_the_list_stands_what_the_chosen_model_has_left() {
        let mut t = Try::new();
        picker::tests::all_logins(&mut t.home);
        assert_eq!(t.beside(60), "", "the list is closed");
        t.press("tab");
        let want = "Opus max                                     claude-opus-5-6
Uses Claude B first, then Claude A.

Claude B   5 sessions                   resets Mon 1pm   43%
5 hours                                     resets 5pm   62%

Claude A   1 session                    resets Mon 7pm   71%
5 hours                                     resets 6pm   88%
";
        assert_eq!(t.beside(60), want);
        let narrow = t.beside(40);
        assert!(!narrow.contains("sessions"), "{narrow}");

        // Claude B has nothing left for Fable, whatever it has for the others.
        t.press("left");
        let fable = t.beside(60);
        assert!(fable.contains("\nUses Claude A.\n"), "{fable}");
        assert!(!fable.contains("Claude B"), "{fable}");

        // The only login of Antigravity waits for another one.
        for model in &mut t.home.models[2].models {
            model.room = Room::NoLogin;
        }
        // Fable stands over Claude Opus, one place to the right of Helium.
        t.press("down down left");
        let helium = "Helium xhigh\nNo signed-in login offers Helium.\n";
        assert_eq!(t.beside(60), helium);
        t.press("down");
        let mistral = "Mistral\nOpenRouter bills per request. Check prices before starting.\n";
        assert_eq!(t.beside(60), mistral);
        t.press("down");
        let mission = "Mission\nA manager picks the models and keeps the work going.\n";
        assert_eq!(t.beside(60), mission);
    }

    // [prompt.models]
    #[test]
    fn each_login_beside_the_list_has_the_curve_of_its_week_when_there_are_rows() {
        let mut t = Try::new();
        picker::tests::all_logins(&mut t.home);
        t.press("tab");
        t.cx.rows = 20;
        let want = "Opus max                                     claude-opus-5-6
Uses Claude B first, then Claude A.

Claude B   5 sessions                   resets Mon 1pm   43%
[~43%]


    Sun   Mon    Tue   Wed    Thu   Fri    Sat   Sun   Mon

5 hours                                     resets 5pm   62%


Claude A   1 session                    resets Mon 7pm   71%
[~71%]


    Sun   Mon    Tue   Wed    Thu   Fri    Sat   Sun   Mon

5 hours                                     resets 6pm   88%

";
        assert_eq!(t.beside(60), want);

        let curves = |rows: u16| {
            t.cx.rows = rows;
            let lines = t.prompt.preview("prompt", &t.home, &t.cx);
            assert!(lines.len() <= usize::from(rows), "{rows}");
            let curve = |line: &&Line| matches!(line.left[..], [Piece::Curve(_)]);
            lines.iter().filter(curve).count()
        };
        assert_eq!([8, 19, 20, 25, 30, 90].map(curves), [0, 0, 6, 10, 16, 16]);
    }

    #[test]
    fn typed_names_look_like_the_drawing() {
        let mut t = Try::new();
        t.home.choices.folders.truncate(1);
        t.press("@s");
        let want = " ♨︎ Codex · Sol · max                                           coa 18% ~25h
 Fix the flaky upload test @s
 @ Pick                                 arrows · Tab/Space apply · Esc text
▸@sol     Codex · Sol                                        coa 18% ~25h
 @sonnet  Claude · Sonnet                                    cla 62% to reset
 Sol max · coa                                                   Enter choose
";
        assert_eq!(t.drawn(80), want);
    }

    #[test]
    fn the_commands_look_like_the_names() {
        let mut t = Try::empty();
        t.press("/");
        let want = " ♨︎ Claude · Opus 5.6 · max                                 cla 62% to reset
 /
 / Commands                                   arrows · Enter run · Esc text
▸/model    choose a model                                                 Tab
 /effort   choose the effort                                        Shift+Tab
 /mission  start a mission with this prompt
 /editor   write the prompt in your editor                             Ctrl+G
 /default  make this choice the default                                Ctrl+S
 /resume   reopen a closed session
 /clear    clear the prompt and the choice                             Ctrl+C
 claude-opus-5-6 max · cla                                          Enter run
";
        assert_eq!(t.drawn(80), want);
    }

    // ---- The number of presses ----

    // [prompt.names]
    #[test]
    fn the_keys_of_the_report_start_what_it_says() {
        for (words, wanted) in [
            ("enter", "Opus max"),
            ("shift+tab enter", "Opus max Ultra"),
            ("shift+tab shift+tab enter", "Opus low"),
            ("@me enter enter", "Opus medium"),
            ("@l enter enter", "Opus low"),
            ("@hi enter enter", "Opus high"),
            ("@u enter enter", "Opus max Ultra"),
            ("@ultracode enter", "Opus max Ultra"),
            ("@low space @u enter enter", "Opus max Ultra"),
            ("@ultra space @x enter enter", "Opus xhigh Ultra"),
            ("@ultra space @l enter enter", "Opus low"),
            (
                "@astra space @persistent space @u enter enter",
                "Astra max Ultra",
            ),
            (
                "@astra space @ultra space @p enter enter",
                "Astra persistent",
            ),
            ("tab left enter enter", "Fable max"),
            ("tab right enter enter", "Sonnet max"),
            ("tab down enter enter", "Astra persistent"),
            ("tab down shift+tab enter enter", "Astra max Ultra"),
            ("@ultra space @astra enter", "Astra max Ultra"),
            (
                "@astra space @max space shift+tab enter",
                "Astra persistent",
            ),
            ("@astra space @max enter", "Astra max"),
            ("tab down right enter enter", "Sol max"),
            ("tab right right right enter enter", "Fable max"),
            ("tab right right right left enter enter", "Fable xhigh"),
            (
                "tab right right right right space enter enter",
                "Fable max Ultra",
            ),
            ("tab u enter enter", "Opus max Ultra"),
            ("@s enter enter", "Sol max"),
            ("@n enter enter", "Neon xhigh"),
            ("@a enter enter", "Astra persistent"),
            ("@c enter enter", "Carbon high"),
            ("@opencode enter", "Mistral"),
            ("@f enter enter", "Fable max"),
            ("@h enter enter", "Helium xhigh"),
            ("@k enter enter", "Kimi"),
            ("@t enter enter", "Terra max"),
            ("@ enter enter", "Sol xhigh"),
            ("tab 1 enter enter", "Sol xhigh"),
            ("tab 2 enter enter", "Fable max"),
            ("tab 3 enter enter", "Terra low"),
            ("tab tab enter", "Opus max"),
            ("tab down tab enter", "Astra persistent"),
            ("tab down esc enter", "Opus max"),
            ("tab up enter enter", "Mission"),
            ("@m enter enter", "Mission"),
            ("@m down enter enter", "Mistral"),
            ("@sol space @high space enter", "Sol high"),
            ("@codex enter", "Astra persistent"),
        ] {
            let mut t = Try::new();
            let last = words.len() - "enter".len();
            t.press(&words[..last]);
            assert!(t.sent.is_empty(), "{words} starts too early");
            t.press(&words[last..]);
            let starts = t.starts();
            let [(_, prompt, choice)] = &starts[..] else {
                panic!("{words} started {starts:?}");
            };
            assert_eq!((&**prompt, &**choice), (TEXT.trim(), wanted), "{words}");
        }
    }

    /// Tries every key in every state, the shortest ways first.
    #[test]
    fn no_other_keys_are_shorter_than_the_ones_of_the_report() {
        let Try {
            prompt, home, cx, ..
        } = Try::new();
        let open = keys("tab shift+tab @ up down left right space enter 1 2 3 u");
        let closed = keys("tab shift+tab @");
        let letters: Vec<_> = ('a'..='z').map(|c| Key::plain(Code::Char(c))).collect();
        let mut fewest = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut ways = vec![prompt];
        for presses in 1..=5 {
            for prompt in std::mem::take(&mut ways) {
                let mut enter = prompt.clone();
                if let Did::And(Then::Ask(HomeRequest::Start { prompt, choice, .. })) =
                    enter.key(Key::plain(Code::Enter), &home, &cx)
                    && prompt == TEXT.trim()
                {
                    fewest.entry(names::words(&choice)).or_insert(presses);
                }
                if presses == 5 {
                    continue;
                }
                let more = match prompt.under {
                    Under::Nothing => closed.iter().chain(&[]),
                    Under::Names { .. } => open.iter().chain(&letters[..]),
                    _ => open.iter().chain(&[]),
                };
                for key in more {
                    let mut next = prompt.clone();
                    next.key(*key, &home, &cx);
                    let state = (next.field.text(), &next.pick, &next.under);
                    if seen.insert(format!("{state:?}")) {
                        ways.push(next);
                    }
                }
            }
        }
        for (presses, wanted) in [
            (1, "Opus max"),
            (2, "Opus max Ultra"),
            (3, "Opus low, Sol max, Sol xhigh"),
            (
                4,
                "Opus medium, Fable max, Sonnet max, Astra persistent, Terra max, Carbon high, \
                 Neon xhigh, Helium xhigh, Kimi, Mission, Terra low",
            ),
            (5, "Opus high, Mistral"),
        ] {
            for wanted in wanted.split(", ") {
                assert_eq!(fewest.get(wanted), Some(&presses), "{wanted}");
            }
        }
    }

    // ---- What Enter does ----

    // [sessions.reopen]
    #[test]
    fn a_closed_request_waits_in_the_prompt_for_another_enter() {
        let choice = Choice {
            openrouter_model: None,
            target: Target::Model(Family::Sol),
            effort: Some(Effort::Max),
            ultra: false,
            folder: Some("/work".into()),
            login: None,
        };
        let draft = || HomeReply::Draft {
            prompt: "Check @opus".into(),
            choice: choice.clone(),
        };
        let mut t = Try::empty();
        let open = HomeRequest::Open {
            session: "old".into(),
            from: None,
            need: None,
        };
        t.prompt.reply_to(&open, draft(), &t.home, &t.cx);
        assert_eq!(t.text(), "Check @opus");
        assert_eq!(t.prompt.pick.choice(&t.home), choice);
        assert!(t.line().contains("Enter starts it again."));
        t.restart(None);
        assert!(t.sent.is_empty());
        t.press("enter");
        assert!(
            matches!(t.sent.as_slice(), [HomeRequest::Start {prompt, choice: used, from: Some(id), ..}]
            if prompt == "Check @opus" && used == &choice && id == "old")
        );
        let mut busy = Try::new();
        busy.reply(draft());
        assert_eq!(busy.text(), TEXT);
        assert!(busy.sent.is_empty());
    }

    fn closed_request() -> Try {
        let mut t = Try::empty();
        t.give_back("Fix", "old");
        t
    }

    impl Try {
        fn give_back(&mut self, prompt: &str, session: &str) {
            let open = HomeRequest::Open {
                session: session.into(),
                from: None,
                need: None,
            };
            let draft = HomeReply::Draft {
                prompt: prompt.into(),
                choice: Choice {
                    openrouter_model: None,
                    target: Target::Model(Family::Sol),
                    effort: Some(Effort::High),
                    ultra: false,
                    folder: Some("/work".into()),
                    login: None,
                },
            };
            self.prompt.reply_to(&open, draft, &self.home, &self.cx);
        }

        /// Enter starts this text with the limits of this session, also after a restart.
        fn owns(mut self, text: &str, of: Option<&str>, name: &str) {
            assert_eq!(self.text(), text, "{name}");
            assert_eq!(self.prompt.field.session(), of, "{name}");
            self.restart(None);
            self.press("enter");
            assert!(
                matches!(self.sent.as_slice(), [HomeRequest::Start { prompt, from, .. }]
                    if prompt == text && from.as_deref() == of),
                "{name}: {:?}",
                self.sent
            );
        }
    }

    // [sessions.options] [screen.select]
    #[test]
    fn the_limits_of_a_closed_session_go_with_its_own_request() {
        // The keys, the text after them, and the session whose limits it has. "Fix" comes from the
        // session `old`.
        for (keys, text, of) in [
            // Another request in its place has none of them.
            ("ctrl+a ctrl+a Look", "Look", None),
            ("shift+home Look", "Look", None),
            ("ctrl+a ctrl+a Fix", "Fix", None),
            // Whoever corrects a part of it goes on with the same one.
            ("shift+left Look", "FiLook", Some("old")),
            ("ctrl+a Look", "LookFix", Some("old")),
            // Undo and redo go back and forth between the two.
            ("ctrl+a ctrl+a Look ctrl+z", "Fix", Some("old")),
            ("ctrl+a ctrl+a Look ctrl+z ctrl+y", "Look", None),
            // It keeps them when it goes back, also behind another word.
            ("ctrl+a ctrl+a ctrl+x ctrl+y", "Fix", Some("old")),
            ("ctrl+a ctrl+k Do ctrl+y", "DoFix", Some("old")),
            // A piece of it brings nothing along, not even to an empty prompt. Two cuts in a row
            // that took all of it are the whole request.
            ("shift+left ctrl+x ctrl+c Do ctrl+y", "Dox", None),
            ("shift+left ctrl+x ctrl+a ctrl+a back ctrl+y", "x", None),
            ("shift+left ctrl+x ctrl+c ctrl+y Do", "xDo", None),
            ("left ctrl+k ctrl+u Do ctrl+y", "DoFix", Some("old")),
            // What somebody writes beside it has none of them once it is gone again.
            ("ctrl+a ctrl+k Look ctrl+y back back back", "Look", None),
            (
                "ctrl+a ctrl+k Look ctrl+a ctrl+y back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y es back back back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y ctrl+a ctrl+a ctrl+x ctrl+y back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y shift+left shift+left shift+left Do",
                "LookDo",
                None,
            ),
            // Nor has it when it is cut and comes back alone.
            (
                "ctrl+a ctrl+k Look ctrl+y ctrl+a shift+right shift+right shift+right \
                 shift+right ctrl+k ctrl+e back back back ctrl+y",
                "Look",
                None,
            ),
            // As long as a word of it is there, they stay, also one that left and came back.
            (
                "ctrl+a ctrl+k Look ctrl+y back back back ctrl+z",
                "LookFix",
                Some("old"),
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y shift+left Do",
                "LookFiDo",
                Some("old"),
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y left left left ctrl+u",
                "Fix",
                Some("old"),
            ),
            (
                "ctrl+a ctrl+k Look ctrl+y left shift+left shift+left ctrl+x ctrl+y right back",
                "LookFi",
                Some("old"),
            ),
            (
                "ctrl+a ctrl+k ctrl+y Do ctrl+y left left left back back back back back",
                "Fix",
                Some("old"),
            ),
            // Cuts in a row are one, also when the last of them takes another word.
            (
                "ctrl+a ctrl+k Look space Do space ctrl+y ctrl+w ctrl+w ctrl+y",
                "Look Do Fix",
                Some("old"),
            ),
            // What somebody writes beside it or inside of it never belongs to it, wherever a cut
            // takes either of them.
            ("ctrl+a Look ctrl+e back back back", "Look", None),
            (
                "space Look ctrl+a shift+right shift+right shift+right shift+right back",
                "Look",
                None,
            ),
            (
                "ctrl+a ctrl+k Lo ctrl+y left left left back back Look right right right \
                 back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a Look ctrl+a shift+right shift+right shift+right shift+right ctrl+x \
                 ctrl+y ctrl+e back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a Look ctrl+a shift+right shift+right shift+right shift+right ctrl+x \
                 ctrl+e ctrl+y ctrl+a right right right back back back",
                "Look",
                None,
            ),
            (
                "ctrl+a ctrl+k ctrl+y Look ctrl+y back back back ctrl+a right right right \
                 back back back",
                "Look",
                None,
            ),
            // All of its words are back, and only they were cut.
            (
                "space now ctrl+a shift+right shift+right shift+right ctrl+x ctrl+a ctrl+a back \
                 Look space ctrl+y",
                "Look Fix",
                Some("old"),
            ),
        ] {
            let mut t = closed_request();
            t.press(keys);
            t.owns(text, of, keys);
        }

        // An ordinary request takes the place of one from a closed session, and so does one from
        // another closed session.
        for of in [None, Some("other")] {
            let mut t = Try::empty();
            match of {
                Some(session) => t.give_back("Look", session),
                None => t.paste("Look"),
            }
            t.press("ctrl+a ctrl+k");
            t.give_back("Fix", "old");
            t.press("ctrl+a ctrl+a ctrl+y");
            t.owns("Look", of, "cut before");
        }
        // A restart and a start that failed don't mix up what came from where.
        for failed in [false, true] {
            let mut t = closed_request();
            t.press("ctrl+a ctrl+k Look ctrl+y");
            if failed {
                t.press("enter");
                t.refuse("No.");
                t.sent.clear();
            } else {
                t.restart(None);
            }
            assert_eq!(t.text(), "LookFix");
            t.press("back back back");
            t.owns("Look", None, "later");
        }
        // A blank isn't a word of it.
        let mut t = Try::empty();
        t.give_back("Fix it", "old");
        t.press("back back ctrl+a shift+right shift+right shift+right back Look");
        assert_eq!((t.text(), t.prompt.field.session()), ("Look ", None));
        // Here the last cuts in a row find only blanks.
        let mut t = Try::empty();
        t.give_back("Fix\n  ", "old");
        t.press("up home ctrl+k ctrl+k ctrl+k");
        assert_eq!(t.text(), "");
        t.press("ctrl+y");
        assert_eq!(t.prompt.field.session(), Some("old"), "{:?}", t.text());
        // Behind words from a closed session it goes on as a part of them.
        let mut t = closed_request();
        t.press("ctrl+a ctrl+k");
        t.give_back("Look", "other");
        t.press("ctrl+y");
        t.owns("LookFix", Some("other"), "put behind");
    }

    // [sessions.options] [screen.select]
    #[test]
    fn each_of_two_closed_requests_keeps_its_own_limits() {
        // "Mend" from the session `other` was cut, and "Fix" from `old` is in the prompt.
        for (keys, text, of) in [
            // A request has the limits of one session, which is the first in the text.
            ("ctrl+y", "FixMend", Some("old")),
            ("ctrl+a ctrl+y", "MendFix", Some("other")),
            ("ctrl+a ctrl+y back back back back", "Fix", Some("old")),
            (
                "ctrl+y ctrl+a right right right back back back",
                "Mend",
                Some("other"),
            ),
            (
                "ctrl+y ctrl+a right right right back back back ctrl+z",
                "FixMend",
                Some("old"),
            ),
            ("ctrl+y Look left left left left ctrl+u", "Look", None),
        ] {
            let mut t = Try::empty();
            t.give_back("Mend", "other");
            t.press("ctrl+a ctrl+k");
            t.give_back("Fix", "old");
            t.press(keys);
            t.owns(text, of, keys);
        }
    }

    // [sessions.options] [screen.select]
    #[test]
    fn a_closed_request_keeps_its_limits_through_the_clipboard() {
        // The keys, what the terminal pastes after them, the text then, and whose limits it has.
        for (keys, pasted, text, of) in [
            ("ctrl+a ctrl+a ctrl+x", "Fix", "Fix", Some("old")),
            ("ctrl+a ctrl+k Do", "Fix", "DoFix", Some("old")),
            // Other text brings nothing along, and neither does a piece.
            ("ctrl+a ctrl+a ctrl+x", "Fix it", "Fix it", None),
            ("shift+left ctrl+x ctrl+c Do", "x", "Dox", None),
            ("shift+left ctrl+x ctrl+c", "x", "x", None),
            ("left ctrl+k ctrl+u", "x", "x", None),
            // These keys leave the clipboard alone, so the same words come from elsewhere.
            ("ctrl+u", "Fix", "Fix", None),
            ("ctrl+w Do", "Fix", "DoFix", None),
            ("ctrl+a ctrl+k ctrl+y ctrl+u", "Fix", "Fix", Some("old")),
            ("ctrl+a ctrl+k Do ctrl+w", "Fix", "Fix", Some("old")),
            ("ctrl+a ctrl+k Do ctrl+a ctrl+k", "Fix", "Fix", None),
        ] {
            let mut t = closed_request();
            t.press(keys);
            t.paste(pasted);
            t.owns(text, of, keys);
        }
        // Terminals send a line end as a return.
        let mut t = Try::empty();
        t.give_back("Fix\nit", "old");
        t.press("ctrl+a ctrl+a ctrl+x");
        t.paste("Fix\rit");
        t.owns("Fix\nit", Some("old"), "two lines");
        // It keeps its names, as with Ctrl+Y.
        for request in ["Check @opus", "@opus check", "Check the @build step"] {
            for paste in [false, true] {
                let mut t = Try::empty();
                t.give_back(request, "old");
                t.press("ctrl+a ctrl+a ctrl+x");
                if paste {
                    t.paste(request);
                } else {
                    t.press("ctrl+y");
                }
                assert_eq!(t.text(), request, "{paste}");
                assert_eq!(t.prompt.field.session(), Some("old"), "{request} {paste}");
            }
        }
        // Other words with a name are another request, also when the rest is the same. So is a
        // piece in an empty prompt.
        for (request, keys, pasted, text) in [
            ("Fix it", "ctrl+a ctrl+a ctrl+x", "@opus Fix it", "Fix it"),
            ("Fix it", "ctrl+a ctrl+a ctrl+x", "Fix it @opus", "Fix it"),
            (
                "Fix it @opus",
                "ctrl+a right right right right ctrl+k ctrl+u",
                "it @opus",
                "it",
            ),
        ] {
            let mut t = Try::empty();
            t.give_back(request, "old");
            t.press(keys);
            assert_eq!(t.text(), "", "{pasted}");
            t.paste(pasted);
            assert_eq!(t.text().trim(), text, "{pasted}");
            assert_eq!(t.prompt.field.session(), None, "{pasted}");
            let target = t.prompt.pick.choice(&t.home).target;
            assert_eq!(target, Target::Model(Family::Opus), "{pasted}");
        }
        // In any other text, a name at the end still chooses, also when it was cut here.
        let mut t = Try::empty();
        t.press("Check space @opus ctrl+a ctrl+a ctrl+x");
        assert_eq!(t.text(), "");
        t.paste("Check @opus");
        assert_eq!(t.text().trim(), "Check");
    }

    // [sessions.options]
    #[test]
    fn a_closed_request_stays_the_same_in_an_editor() {
        // The request, what the editor makes of it, the keys after that, and the text then.
        for (request, written, keys, text) in [
            (
                "Fix the upload",
                "Look at logs",
                "ctrl+e back",
                "Look at log",
            ),
            (
                "Fix the upload.",
                "Look at the logs.",
                "ctrl+e back",
                "Look at the logs",
            ),
            (
                "Fix the upload",
                "Find the login",
                "ctrl+a ctrl+d ctrl+d ctrl+d ctrl+d Read",
                "Read the login",
            ),
            (
                "Fix the upload",
                "Open the thread",
                "ctrl+e ctrl+w page",
                "Open the page",
            ),
        ] {
            let mut t = Try::empty();
            t.give_back(request, "old");
            t.prompt.edited(format!("{written}\n"), &t.home, &t.cx);
            assert_eq!(t.text(), written);
            t.press(keys);
            t.owns(text, Some("old"), written);
        }
    }

    // [screen.restart] [sessions.options]
    #[test]
    fn a_damaged_mark_costs_neither_the_words_nor_their_limits() {
        for of in [
            json!("old"),
            json!(true),
            json!(7),
            json!({ "session": "old" }),
            json!({ "session": "old", "part": { "start": 0, "end": 3 } }),
            json!([{}]),
            json!([{ "session": "old", "part": { "start": -1, "end": 3 } }]),
            json!([{ "session": "old", "part": { "start": 2, "end": 1 } }]),
            json!([{ "session": "old", "part": { "start": 0, "end": 30 } }]),
        ] {
            for failed in [false, true] {
                let mut t = closed_request();
                if failed {
                    t.press("enter");
                }
                let mut saved = t.prompt.save();
                if failed {
                    saved["pending"][0]["field"]["of"] = of.clone();
                } else {
                    saved["field"]["of"] = of.clone();
                }
                let mut t = Try::empty();
                t.prompt.restore(saved);
                if failed {
                    t.refuse("No.");
                }
                t.owns("Fix", Some("old"), &format!("{failed} {of}"));
            }
        }
    }

    // [sessions.options]
    #[test]
    fn second_look_another_request_leaves_the_limits_of_the_closed_session_behind() {
        for (clear, keys) in [
            ("back back back", "Look"),
            ("ctrl+c", "Fix"),
            ("ctrl+c", "Fix ctrl+c ctrl+z"),
        ] {
            let mut t = closed_request();
            t.press(clear);
            assert_eq!(t.text(), "");
            t.press(keys);
            t.press("enter");
            assert!(
                matches!(t.sent.as_slice(), [HomeRequest::Start { from: None, .. }]),
                "after {clear} {keys}: {:?}",
                t.sent
            );
        }
    }

    proptest! {
        /// Second look at start-fixes. Whatever the person types, deletes, undoes, pastes, or
        /// sends, a request keeps the limits of the closed session that it came from, and no other
        /// request gets them.
        #[test]
        fn second_look_any_keys_keep_a_request_with_its_session(
            actions in proptest::collection::vec(0_usize..43, 1..90),
        ) {
            const KEYS: [&str; 19] = [
                "up", "up", "down", "down",
                "ctrl+z", "ctrl+z", "ctrl+z", "ctrl+z", "ctrl+y", "ctrl+y", "ctrl+c", "ctrl+c",
                "back", "back back back", "ctrl+w", "ctrl+u", "space", "left", "@opus tab",
            ];
            let mut t = closed_request();
            // No letter comes twice, so each one tells which closed session it came from.
            let of_old = |c| (c, "old".to_owned());
            let mut owners: BTreeMap<char, String> = "Fix".chars().map(of_old).collect();
            let mut letters = '一'..='龥';
            for action in actions {
                let letter = letters.next().unwrap();
                let word = letter.to_string();
                let before = t.text().trim();
                let owner = match action {
                    0 | 1 => Some(word.clone()),
                    // An editor doesn't tell what became of each word.
                    12 => before.chars().find_map(|c| owners.get(&c).cloned()),
                    _ => None,
                };
                owners.extend(owner.map(|owner| (letter, owner)));
                match action {
                    0 | 1 => {
                        let open = HomeRequest::Open { session: word.clone(), from: None, need: None };
                        let choice = Choice {
                            openrouter_model: None,
                            target: Target::Model(Family::Sol),
                            effort: None,
                            ultra: false,
                            folder: None,
                            login: None,
                        };
                        let draft = HomeReply::Draft { prompt: word, choice };
                        t.prompt.reply_to(&open, draft, &t.home, &t.cx);
                    }
                    2..=7 => { t.press(&word); }
                    8 | 9 => t.paste(&word),
                    10 => t.paste(" "),
                    11 => { t.prompt.paste_fragment(&word, &t.home, &t.cx); }
                    12 => { t.prompt.edited(word, &t.home, &t.cx); }
                    13 => { t.prompt.edited(String::new(), &t.home, &t.cx); }
                    14 => t.restart(None),
                    15 | 16 => { t.press("enter"); }
                    17 | 18 => match t.prompt.asks.front() {
                        Some(Ask::Start(_)) if action == 17 => t.refuse("No."),
                        Some(Ask::Start(_)) => t.reply(HomeReply::Started { id: "new".into() }),
                        Some(_) => t.reply(HomeReply::Done),
                        None => {}
                    },
                    19 => {
                        let key = Key { ctrl: true, shift: true, ..Key::plain(Code::Char('Z')) };
                        t.prompt.key(key, &t.home, &t.cx);
                    }
                    20 => { t.prompt.key(Key::plain(Code::Delete), &t.home, &t.cx); }
                    // A piece of a request that doesn't go back to it brings nothing along, and
                    // then its letters don't tell.
                    29 | 30 | 41 if t.prompt.field.unmarks() => {}
                    40 => {
                        t.press("ctrl+a ctrl+a");
                        t.press(&word);
                    }
                    41 => {
                        t.press("ctrl+a ctrl+a ctrl+y");
                        t.prompt.field.let_go();
                    }
                    42 => {
                        let text = t.text().to_owned();
                        t.press("ctrl+a ctrl+a ctrl+x");
                        t.paste(&text);
                    }
                    n => { t.press(KEYS[n - 21]); }
                }
                let owner = |text: &str| text.chars().find_map(|c| owners.get(&c).cloned());
                for request in t.sent.drain(..) {
                    if let HomeRequest::Start { prompt, from, .. } = request {
                        prop_assert_eq!(from, owner(&prompt), "sent {}", prompt);
                    }
                }
                let of = t.prompt.field.session().map(str::to_owned);
                prop_assert_eq!(of, owner(t.text()), "{}", t.text());
            }
        }
    }

    // [sessions.options]
    #[test]
    fn second_look_an_undone_clearing_keeps_the_limits_of_the_closed_session() {
        for (clear, keys) in [
            ("ctrl+c", "ctrl+z"),
            ("back back back", "ctrl+z"),
            ("ctrl+c", "ctrl+z ctrl+y ctrl+z"),
            ("ctrl+z", "ctrl+y"),
            ("ctrl+c", "Look ctrl+z ctrl+z"),
            // Cut and put back, also after something else.
            ("ctrl+w", "ctrl+y"),
            ("ctrl+a ctrl+k", "ctrl+y ctrl+z ctrl+y"),
            ("ctrl+u", "Look ctrl+c ctrl+u ctrl+y"),
        ] {
            let mut t = closed_request();
            t.press(clear);
            assert_eq!(t.text(), "");
            t.press(keys);
            assert_eq!(t.text(), "Fix", "{clear} {keys}");
            t.restart(None);
            t.press("enter");
            assert!(
                matches!(t.sent.as_slice(), [HomeRequest::Start { from: Some(id), .. }] if id == "old"),
                "after {clear} {keys}: {:?}",
                t.sent
            );
        }
    }

    // [prompt.default]
    #[test]
    fn enter_starts_local_when_it_is_the_only_choice() {
        let mut t = Try::empty();
        t.home.models.retain(|row| row.client == Client::OpenCode);
        let row = &mut t.home.models[0];
        row.models.truncate(1);
        row.models[0].family = Family::Local;
        t.home.choices.default.target = Target::Model(Family::Local);
        t.home.choices.default.effort = None;
        t.paste(TEXT);
        t.press("enter");
        assert!(
            matches!(t.sent.as_slice(), [HomeRequest::Start {choice, ..}]
            if choice.target == Target::Model(Family::Local) && choice.effort.is_none())
        );
    }

    // [prompt.start]
    #[test]
    fn enter_starts_in_the_background_and_then_opens_what_it_started() {
        let mut t = Try::new();
        t.press("shift+tab enter");
        assert_eq!(t.text(), "");
        assert_eq!(t.line(), "● Starting Opus max with Ultra");
        t.press("enter");
        assert_eq!(t.sent.len(), 1, "there is nothing to open yet");
        t.reply(HomeReply::Started { id: "s1".into() });
        for width in [37, 75] {
            t.cx.width = width;
            assert_eq!(t.line(), "✓ Started Opus max with Ultra  ↵ open");
        }
        t.press("enter");
        assert_eq!(
            t.sent.last(),
            Some(&HomeRequest::Open {
                session: "s1".into(),
                from: None,
                need: None,
            })
        );
        // The choice is the default again.
        t.reply(HomeReply::Done);
        assert!(
            t.line().starts_with("Claude · Opus 5.6 · max"),
            "{}",
            t.line()
        );
    }

    // [prompt.newest]
    #[test]
    fn the_first_registration_corrects_the_start_line() {
        let mut t = Try::new();
        t.press("shift+tab enter");
        t.reply(HomeReply::Started { id: "s0".into() });
        assert_eq!(t.line(), "✓ Started Opus max with Ultra  ↵ open");
        t.home.sessions = crate::sample::busy().sessions;
        t.home.sessions[0].login = Some("claude-a".into());
        assert_eq!(t.line(), "✓ Started Opus max with Ultra on cla  ↵ open");
        t.home.sessions[0].launch = Some(vapor_proto::dispatch::Launched {
            client: vapor_proto::home::Client::Claude,
            model: "claude-opus-5-6".into(),
            effort: Some(Effort::High),
            changed: true,
        });
        assert_eq!(
            t.line(),
            "✓ Started Opus high, not Opus max with Ultra, on cla  ↵ open"
        );
    }

    // [prompt.newest]
    #[test]
    fn a_start_that_gets_less_than_usual_says_what_and_why() {
        let started = |mut t: Try, keys: &str| {
            t.press(keys);
            t.reply(HomeReply::Started { id: "s1".into() });
            t.line()
        };
        let mut t = Try::new();
        let opus = &mut t.home.models[0].models[1];
        opus.release = Some("claude-opus-5-5".into());
        opus.newest = Some("claude-opus-5-6".into());
        assert!(t.line().starts_with("Claude · Opus 5.5 · max "));
        t.press("tab");
        let beside = t.beside(60);
        assert!(beside.contains("\nUses Claude A.\nNo login with 5.6 has room.\n"));
        let want = "✓ Started Opus 5.5 max. No login with 5.6 has room.  ↵ open";
        assert_eq!(started(t, "enter enter"), want);

        // They saved max for Sol, and the logins with room end at high.
        let sol = |t: &mut Try, efforts: &[Effort]| {
            let codex = &mut t.home.models[1].models;
            let sol = codex.iter_mut().find(|m| m.family == Family::Sol);
            sol.unwrap().efforts = efforts.to_vec();
        };
        let mut t = Try::new();
        t.home.choices.efforts = vec![(Family::Sol, Effort::Max)];
        sol(&mut t, &[Effort::Low, Effort::High]);
        let want = "✓ Started Sol high. No login with room offers max.  ↵ open";
        assert_eq!(started(t, "@sol space enter"), want);
        // Nobody knows whether Sol has the level that they typed.
        let mut t = Try::new();
        sol(&mut t, &[Effort::Low, Effort::High]);
        let want = "✓ Started Sol high  ↵ open";
        assert_eq!(started(t, "@sol space @max space enter"), want);

        let mut t = Try::new();
        let want = "✓ Started Sol max with Ultra  ↵ open";
        assert_eq!(started(t, "@sol space @ultra space enter"), want);
        t = Try::new();
        sol(&mut t, &[Effort::High, Effort::Max]);
        let want = "✓ Started Sol max. No login with room offers Ultra.  ↵ open";
        assert_eq!(started(t, "@sol space @ultra space enter"), want);
        let want = "✓ Started Neon xhigh. Neon has no Ultra.  ↵ open";
        assert_eq!(started(Try::new(), "@neon space @ultra space enter"), want);
    }

    #[test]
    fn what_was_started_makes_way_for_the_choice() {
        let started = || {
            let mut t = Try::new();
            t.press("enter");
            t.reply(HomeReply::Started { id: "s1".into() });
            assert_eq!(t.line(), "✓ Started Opus max  ↵ open");
            t
        };
        let mut typed = started();
        typed.press("a");
        let mut elsewhere = started();
        elsewhere.prompt.leave();
        for t in [typed, elsewhere] {
            assert!(
                t.line().starts_with("Claude · Opus 5.6 · max"),
                "{}",
                t.line()
            );
        }
        // An answer that comes while the person is elsewhere waits for them.
        let mut t = Try::new();
        t.press("enter");
        t.cx.focused = false;
        t.reply(HomeReply::Started { id: "s1".into() });
        assert!(
            t.line().starts_with("Claude · Opus 5.6 · max"),
            "{}",
            t.line()
        );
        t.cx.focused = true;
        assert_eq!(t.line(), "✓ Started Opus max  ↵ open");
    }

    #[test]
    fn a_mission_opens_its_chat_or_its_row() {
        let mut t = Try::new();
        t.home.missions = crate::sample::busy().missions;
        t.press("@m enter enter");
        t.reply(HomeReply::Started { id: "m0".into() });
        assert_eq!(t.line(), "✓ Started a mission  ↵ open");
        t.home.missions[0].chat = None;
        assert_eq!(t.press("enter"), Did::And(Then::Focus(Which::Missions)));
        t.home.missions[0].chat = Some("m0-chat".into());
        t.press("enter");
        assert!(matches!(
            t.sent.last(),
            Some(HomeRequest::Open { session, .. }) if session == "m0"
        ));
    }

    // [prompt.models]
    #[test]
    fn a_used_up_model_says_when_it_returns_and_starts_nothing() {
        let mut t = drawing();
        t.press("@h");
        assert!(t.line().starts_with("Antigravity · Helium · xhigh"));
        assert!(t.line().contains("back at 6pm"));
        t.press("enter");
        assert_eq!(t.line(), "No login has room for Helium. It's back at 6pm.");
        assert_eq!((t.text(), t.sent.len()), (TEXT, 0));
        // The next key brings the choice line back, and another model starts.
        t.press("tab up");
        assert!(t.line().starts_with("Codex · Terra"), "{}", t.line());
        t.press("enter enter");
        assert_eq!(t.starts()[0].2, "Terra max");

        let opus = &mut t.home.models[0].models[1];
        (opus.room, opus.order) = (Room::NoLogin, Vec::new());
        t.press("x enter");
        assert_eq!(t.line(), "No signed-in login offers Opus.");
    }

    // [prompt.models]
    #[test]
    fn the_choice_and_enter_explain_a_hold_and_keep_the_prompt() {
        for cols in [40, 60, 80] {
            let mut t = Try::new();
            t.cx.width = Margins::of(cols).width;
            picker::tests::hold_claude(&mut t.home, None);
            assert!(t.drawn(cols).contains("paused"));
            t.press("enter");
            assert_eq!(
                t.line(),
                "Every login for Opus is paused. Open a login in Usage and choose Resume."
            );
            assert_eq!((t.text(), t.sent.len()), (TEXT, 0));

            // A hold on Claude doesn't explain a limit on Codex.
            for model in &mut t.home.models[1].models {
                model.room = Room::UsedUp { until: None };
            }
            t.press("@sol space");
            assert!(t.line().contains("no room"));
            t.press("enter");
            assert_eq!(t.line(), "No login has room for Sol.");
            assert!(t.sent.is_empty());
        }
    }

    #[test]
    fn a_prompt_that_did_not_start_comes_back_with_its_choice() {
        let mut t = Try::new();
        t.press("@sol space @max space enter");
        t.refuse("Rex isn't running. Open Rex and try again.");
        assert_eq!(t.text(), TEXT);
        assert_eq!(t.line(), "Rex isn't running. Open Rex and try again.");
        // The words stay for a moment, because the person may be typing or elsewhere.
        t.press("home");
        t.prompt.leave();
        assert!(t.line().starts_with("Rex isn't"));
        t.cx.now += READ;
        t.press("home");
        assert!(t.line().starts_with("Codex · Sol · max"), "{}", t.line());
        // Sent again as it was, it is the same start.
        t.press("enter");
        t.refuse("Rex isn't running. Open Rex and try again.");
        t.press("x enter");
        let starts = t.starts();
        assert_eq!(starts[0], starts[1]);
        assert_ne!(starts[1].0, starts[2].0);
    }

    #[test]
    fn a_prompt_that_did_not_start_waits_for_the_one_being_written() {
        let mut t = Try::new();
        t.press("enter next");
        t.refuse("Rex isn't running.");
        assert_eq!(
            t.line(),
            "Rex isn't running. Your prompt comes back after this one."
        );
        assert_eq!(t.text(), "next");
        t.press("enter");
        t.still();
        assert_eq!(t.text(), TEXT);
        assert_eq!(t.line(), "Rex isn't running.");
        t.reply(HomeReply::Started { id: "s1".into() });
        assert_eq!((t.text(), t.starts().len()), (TEXT, 2));
    }

    #[test]
    fn a_long_refusal_leaves_the_rest_of_the_screen() {
        let mut t = Try::new();
        t.press("enter");
        t.refuse(&"The provider answered with a page of text. ".repeat(40));
        let lines = t.prompt.lines(&t.home, &t.cx);
        let said = lines.iter().filter(|l| l.key == "said").map(Line::text);
        let said: Vec<_> = said.collect();
        assert_eq!(said.len(), ROWS);
        assert!(said[ROWS - 1].ends_with('…'), "{said:?}");
        assert_eq!(t.text(), TEXT, "the prompt is back");
    }

    #[test]
    fn the_next_start_waits_for_the_answer_to_the_one_before() {
        let mut t = Try::new();
        t.press("enter b enter c enter");
        assert_eq!(t.starts().len(), 1);
        t.reply(HomeReply::Started { id: "a".into() });
        assert_eq!(t.line(), "● Starting Opus max");
        t.refuse("No.");
        t.reply(HomeReply::Started { id: "c".into() });
        let prompts: Vec<_> = t.starts().iter().map(|s| s.1.to_owned()).collect();
        assert_eq!(prompts, [TEXT.trim(), "b", "c"]);
        assert_eq!(t.text(), "b", "the one that was refused");
    }

    // [prompt.start]
    #[test]
    fn a_restart_loses_no_prompt_and_starts_none_twice() {
        let mut t = Try::new();
        t.press("@sol space enter");
        t.press("second enter next space @max space");
        t.restart(None);
        assert_eq!(t.sent.len(), 2);
        assert_eq!(t.sent[1], t.sent[0]);
        assert_eq!(t.text(), "next ");
        assert!(
            t.line().starts_with("Claude · Opus 5.6 · max"),
            "{}",
            t.line()
        );
        t.reply(HomeReply::Started { id: "s2".into() });
        assert_eq!(t.starts()[2].1, "second");
        t.restart(None);
        assert_eq!(t.sent[3], t.sent[2]);
        t.refuse("Rex isn't running.");
        t.restart(None);
        assert_eq!(t.sent.len(), 4, "a refusal waits for Enter");
        assert_eq!(t.text(), "next ");
        t.press("enter");
        t.still();
        assert_eq!(t.text(), "second");
        t.reply(HomeReply::Started { id: "s3".into() });
        t.press("enter");
        assert_eq!(t.sent[5], t.sent[2]);

        // A damaged key can't start work, and a damaged choice doesn't cost the draft.
        let mut saved = t.prompt.save();
        saved["pending"][0]["key"] = json!("");
        saved["field"] = json!({"text": "kept"});
        saved["pick"] = json!(7);
        assert!(resume(&saved).is_none());
        t.prompt = Prompt::default();
        t.prompt.restore(saved);
        assert_eq!(t.prompt.send(), Did::Done);
        assert_eq!(t.text(), "kept");
        t.prompt.restore(Value::Null);
    }

    // ---- The last row ----

    // [screen.foot]
    #[test]
    fn the_last_row_of_a_low_pane_has_the_folder_and_the_keys() {
        let mut t = Try::new();
        for (cols, foot) in [
            (80, "~/src/api · Tab models · Shift+Tab effort  Enter start"),
            (54, "~/src/api · ⇥ models · ⇧⇥ effort  ↵ start"),
            (36, "~/src/api · ⇥ models  ↵ start"),
        ] {
            t.cx.width = Margins::of(cols).width;
            assert_eq!(t.foot(), foot);
            // Only the text is above it.
            assert_eq!(t.prompt.lines(&t.home, &t.cx).len(), 1);
        }
        // A tall pane has a row for them. The model picker shows the full release.
        let mut t = Try::new();
        t.cx.tall = true;
        let lines = t.prompt.lines(&t.home, &t.cx);
        assert_eq!(lines[1].text(), "~/src/api  Tab models · Shift+Tab effort");
        assert_eq!(t.foot().trim(), "Enter start");
        t.cx.tall = false;
        t.press("tab");
        let whole = "claude-opus-5-6 max · cla";
        assert_eq!(t.foot(), format!("{whole}  Esc undo · Enter choose"));
    }

    #[test]
    fn in_a_low_pane_nothing_moves_when_something_starts() {
        let mut t = Try::new();
        t.cx.width = Margins::of(54).width;
        t.press("enter");
        let rows = |t: &Try| t.prompt.lines(&t.home, &t.cx).len();
        assert_eq!((rows(&t), &*t.foot()), (1, "● Starting Opus max"));
        t.reply(HomeReply::Started { id: "s0".into() });
        let started = "✓ Started Opus max  ↵ open";
        assert_eq!((rows(&t), &*t.foot()), (1, started));
        // A tall pane has its row for that, and the last one spells it out.
        t.cx.tall = true;
        assert_eq!(rows(&t), 2);
        assert_eq!(t.foot(), "claude-opus-5-6 max · cla  ↵ open");
        t.cx.tall = false;
        t.press("x");
        assert_eq!((rows(&t), &t.foot()[..9]), (1, "~/src/api"));
        // Words that need more room, and words for somebody in another part, stand under the
        // text.
        t.press("enter");
        t.refuse("Rex isn't running. Open Rex, and press Enter again to start this session.");
        assert_eq!((rows(&t), &t.foot()[..9]), (3, "~/src/api"));
        t.press("enter");
        t.refuse("Rex isn't running.");
        assert_eq!((rows(&t), &*t.foot()), (1, "Rex isn't running.  ↵ start"));
        t.cx.focused = false;
        assert_eq!(rows(&t), 2);
    }

    #[test]
    fn a_chosen_login_stands_in_the_heading_until_esc() {
        let mut t = Try::empty();
        t.prompt.pick.login = Some("claude-a".into());
        assert!(t.head().contains("cla 62%"), "{}", t.head());
        assert!(t.foot().contains("~/src/api"));
        t.press("tab");
        assert!(t.foot().contains(" · cla"), "{}", t.foot());
        // The login goes with the models that it runs, and the list stays.
        t.press("down");
        assert!(!t.head().contains("cla"), "{}", t.head());
        t.press("esc esc");
        assert_eq!(t.prompt.pick.login, None);
        assert_eq!(t.press("esc"), Did::Pass);

        t.press("fix space it");
        t.prompt.pick.login = Some("claude-a".into());
        assert_eq!(t.press("esc"), Did::Pass, "the text is for this login");
        let login = t.home.usage.logins.iter_mut().find(|l| l.id == "claude-a");
        login.unwrap().state = LoginState::Empty;
        assert!(t.head().ends_with("cla no room"), "{}", t.head());
        t.press("enter");
        assert!(t.sent.is_empty());
        assert_eq!(t.line(), "Claude A has no room for Opus.");
    }

    #[test]
    fn a_login_chosen_on_its_page_goes_with_what_is_typed_there() {
        let mut t = Try::empty();
        t.press("fix space it");
        let codex = t
            .home
            .usage
            .logins
            .iter()
            .find(|l| l.client == Client::Codex);
        let codex = codex.unwrap().id.clone();
        let choose = |t: &mut Try, login: &str| {
            let tap = Tap(Hit::Login(login.into()).tap());
            assert_eq!(t.prompt.tap(&tap, &t.home, &t.cx), Did::Done);
        };
        for login in [&*codex, "claude-a"] {
            choose(&mut t, login);
            let choice = t.prompt.pick.choice(&t.home);
            assert_eq!(choice.login.as_deref(), Some(login));
            assert_eq!(t.text(), "fix it");
        }
        // It keeps a model that the login runs.
        t.prompt.pick = t.prompt.pick.with(Target::Model(Family::Sonnet));
        choose(&mut t, "claude-a");
        let choice = t.prompt.pick.choice(&t.home);
        assert_eq!(choice.target, Target::Model(Family::Sonnet));
        assert_eq!(choice.login.as_deref(), Some("claude-a"));
        choose(&mut t, "gone");
        assert_eq!(t.prompt.pick.choice(&t.home), choice);
    }

    // ---- Earlier prompts ----

    #[test]
    fn up_brings_earlier_prompts_back_and_down_leads_to_the_empty_one() {
        let mut t = Try::empty();
        assert_eq!(t.press("up"), Did::Pass, "nothing was sent yet");
        for text in ["one", "two"] {
            t.press(&format!("{text} enter"));
            t.reply(HomeReply::Started { id: text.into() });
        }
        t.press("three enter");
        t.refuse("Rex isn't running.");
        assert_eq!(
            t.press("up"),
            Did::Pass,
            "what didn't start is a draft again"
        );
        t.press("ctrl+c");
        // A new screen knows them too.
        t.restart(None);
        let go = |t: &mut Try, key: &str| (t.press(key), t.text().to_owned());
        let done = |text: &str| (Did::Done, text.to_owned());
        for (key, text) in [
            ("up", "two"),
            ("up", "one"),
            ("up", "one"),
            ("down", "two"),
            ("down", ""),
        ] {
            assert_eq!(go(&mut t, key), done(text), "{key}");
        }
        assert_eq!(go(&mut t, "down"), (Did::Pass, String::new()));
        // It starts as if it had been typed, and is the newest one then.
        t.press("up up enter");
        assert_eq!(t.starts().last().unwrap().1, "one");
        t.reply(HomeReply::Started { id: "s3".into() });
        assert_eq!(go(&mut t, "up"), done("one"));
        assert_eq!(go(&mut t, "up"), done("two"));
    }

    #[test]
    fn an_earlier_prompt_that_was_changed_is_a_draft() {
        let mut t = Try::empty();
        t.press("one enter");
        t.reply(HomeReply::Started { id: "s1".into() });
        t.press("two shift+enter rows enter");
        t.reply(HomeReply::Started { id: "s2".into() });
        // With the cursor inside of it, the arrows move the cursor first.
        t.press("up left up");
        assert_eq!((t.text(), t.prompt.field.at()), ("two\nrows", 3));
        t.press("up");
        assert_eq!(t.text(), "one");
        t.press("s");
        for key in ["up", "down"] {
            assert_eq!(t.press(key), Did::Pass);
            assert_eq!(t.text(), "ones");
        }
        // Ctrl+Z takes back the letter and then what Up did.
        t.press("ctrl+z");
        assert_eq!(t.text(), "one");
        t.press("ctrl+z");
        assert_eq!(t.text(), "two\nrows");
    }

    /// A name in an earlier prompt was text when it was sent.
    #[test]
    fn a_name_at_the_end_of_an_earlier_prompt_stays_text() {
        let mut t = Try::empty();
        t.press("ask space @s esc enter");
        t.reply(HomeReply::Started { id: "s1".into() });
        t.press("up enter");
        let starts = t.starts();
        assert_eq!((&*starts[1].1, &*starts[1].2), ("ask @s", "Opus max"));
    }

    #[test]
    fn a_backslash_before_enter_begins_a_new_row() {
        let mut t = Try::empty();
        t.press("a\\ enter b");
        assert_eq!(t.text(), "a\nb");
        assert!(t.sent.is_empty());
        t.press("enter");
        assert_eq!(t.starts()[0].1, "a\nb");
    }

    // ---- The folder ----

    const API: &str = "/Users/me/src/api";
    const SITE: &str = "/Users/me/src/site";

    /// Where the next start goes.
    fn folder(t: &Try) -> String {
        t.prompt.pick.choice(&t.home).folder.unwrap()
    }

    // [prompt.choice] [prompt.names]
    #[test]
    fn a_missing_folder_reads_as_it_was_chosen_and_keeps_its_path_for_retry() {
        for (kind, typed, path) in [
            ("", "~/code/sh", "/Users/u/code/sh"),
            ("@mission space", "~/my work", "/Users/u/my work"),
            ("", "/Users/user/code", "/Users/user/code"),
        ] {
            let mut t = Try::new();
            t.prompt.me = Some("/Users/u".into());
            t.press(kind);
            t.press("@folder enter");
            t.paste(typed);
            t.press("enter enter");
            let [HomeRequest::Start { choice, .. }] = t.sent.as_slice() else {
                panic!("expected one start");
            };
            assert_eq!(choice.folder.as_deref(), Some(path));
            assert_eq!(choice.target == Target::Mission, !kind.is_empty());
            t.reply(HomeReply::Refused {
                why: Refusal::Failed,
                say: format!("There is no folder {path}."),
            });
            assert_eq!(t.line(), format!("There is no folder {typed}."));
            assert_eq!((t.text(), folder(&t).as_str()), (TEXT, path));
            t.press("enter");
            assert_eq!(t.sent.len(), 2);
            assert_eq!(t.sent[0], t.sent[1]);
        }
    }

    // [prompt.choice]
    #[test]
    fn the_next_prompt_goes_to_the_folder_where_vapor_was_typed() {
        let mut t = Try::empty();
        t.press("a enter");
        t.reply(HomeReply::Started { id: "s1".into() });
        assert_eq!(
            (&*t.line(), &*folder(&t)),
            ("✓ Started Opus max  ↵ open", API)
        );
        t.typed_in(SITE, 1);
        t.prompt.leave();
        assert_eq!(t.place(), "~/src/site");

        // Each time counts once, so another folder stays until the person comes again.
        t.press("@api space tab");
        t.typed_in(SITE, 1);
        assert!(matches!(t.prompt.under, Under::Models(_)));
        assert_eq!(folder(&t), API);
        t.typed_in(SITE, 2);
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert_eq!(folder(&t), SITE);
    }

    #[test]
    fn a_draft_keeps_its_folder_when_vapor_is_typed_in_another() {
        let mut t = Try::new();
        t.typed_in(SITE, 1);
        assert_eq!(folder(&t), API);
        // Also in a screen that starts there, and once the draft is gone.
        let shell = |at| TypedIn {
            folder: SITE.into(),
            at,
        };
        t.restart(Some(shell(2)));
        assert_eq!((t.text(), &*folder(&t)), (TEXT, API));
        t.press("enter");
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(folder(&t), API);
        t.reply(HomeReply::Started { id: "s1".into() });

        t.restart(Some(shell(3)));
        assert_eq!(folder(&t), SITE);
        // An update of Vapor starts the screen again, and nobody typed anything.
        t.press("@api space");
        t.restart(None);
        t.typed_in(SITE, 3);
        assert_eq!(folder(&t), API);
    }

    // [prompt.start]
    #[test]
    fn the_next_start_goes_to_the_same_folder_before_the_daemon_says_so() {
        let mut t = Try::empty();
        t.press("a space @site space enter");
        assert_eq!(t.line(), "● Starting Opus max");
        t.press("b enter");
        t.reply(HomeReply::Started { id: "s1".into() });
        let folders = t.sent.iter().map(|request| match request {
            HomeRequest::Start { choice, .. } => choice.folder.as_deref(),
            _ => None,
        });
        assert_eq!(folders.collect::<Vec<_>>(), [Some(SITE), Some(SITE)]);
    }

    #[test]
    fn a_choice_becomes_the_default() {
        let mut t = Try::new();
        t.press("ctrl+s");
        assert!(t.sent.is_empty(), "it is the default already");
        t.press("@sol shift+tab ctrl+s");
        assert_eq!(
            t.sent,
            [HomeRequest::ChangeDefault {
                revision: t.home.choices.personal.revision.clone(),
                edit: DefaultEdit::Model {
                    client: Client::Codex,
                    model: Some(Family::Sol),
                    effort: Some(Effort::Max),
                    ultra: true,
                    previous: None
                }
            }]
        );
        t.reply(HomeReply::Done);
        assert_eq!(
            t.line(),
            "Sol saved for Codex. Home starts with Claude Code. Press F4 then N to change Home."
        );
        t.prompt.leave();
        assert!(
            t.line().starts_with("Codex · Sol · max  Ultra"),
            "{}",
            t.line()
        );
        assert_eq!(t.text(), TEXT);
    }

    #[test]
    fn a_start_takes_the_place_of_older_words() {
        // The daemon may confirm the default before Enter, or while the start waits.
        for confirmed_first in [true, false] {
            let mut t = Try::new();
            t.home.choices.folders = vec!["/Users/me".into()];
            t.press("@fable space @max space ctrl+s");
            if confirmed_first {
                t.reply(HomeReply::Done);
                assert_eq!(
                    t.line(),
                    "Fable saved for Claude Code. Home starts with Claude Code."
                );
            }
            t.press("enter");
            if !confirmed_first {
                t.reply(HomeReply::Done);
            }
            assert_eq!(t.line(), "● Starting Fable max");
            t.reply(HomeReply::Started { id: "s1".into() });
            assert_eq!(t.line(), "✓ Started Fable max  ↵ open");
        }
    }

    // ---- Text and names ----

    // [prompt.names]
    #[test]
    fn text_with_an_at_sign_stays_text() {
        for (words, text) in [
            ("@src/main.rs enter", "@src/main.rs"),
            ("--author space @me space x enter", "--author @me x"),
            ("@me esc enter", "@me"),
            ("@me esc space @s esc enter", "@me @s"),
            ("@ space enter", "@"),
            ("@s shift+enter x enter", "@s\nx"),
        ] {
            let mut t = Try::empty();
            t.press(words);
            let starts = t.starts();
            assert_eq!((&*starts[0].1, &*starts[0].2), (text, "Opus max"));
        }
    }

    #[test]
    fn names_at_the_ends_of_pasted_and_edited_text_are_choices() {
        let mut t = Try::empty();
        t.paste("@sol @max ask @opus about it");
        assert_eq!(t.text(), "ask @opus about it");
        assert!(t.line().starts_with("Codex · Sol · max"), "{}", t.line());

        assert_eq!(
            t.press("ctrl+g"),
            Did::And(Then::Edit("ask @opus about it".into()))
        );
        let edited = "ask @opus about it\nand @site too\n\n@site @low\n".to_owned();
        t.prompt.edited(edited, &t.home, &t.cx);
        assert_eq!(t.text(), "ask @opus about it\nand @site too");
        assert!(t.line().starts_with("Codex · Sol · low"), "{}", t.line());
        assert_eq!(t.place(), "~/src/site");

        t.paste(&"x".repeat(1 << 20));
        assert_eq!(t.line(), TOO_LONG);
    }

    #[test]
    fn letters_close_the_list_and_esc_undoes_it() {
        const ASTRA: &str = "Codex · Astra 6.3 · persistent ";
        let mut t = Try::new();
        t.press("tab down x");
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert!(t.line().starts_with(ASTRA), "{}", t.line());
        t.press("tab right shift+tab esc");
        assert!(t.line().starts_with(ASTRA), "{}", t.line());
        assert_eq!(t.press("esc"), Did::Pass);
        // Without a prompt, Enter keeps the choice for the next one.
        let mut t = Try::empty();
        t.press("tab down enter");
        assert!(matches!(t.prompt.under, Under::Nothing) && t.sent.is_empty());
        assert!(t.line().starts_with(ASTRA), "{}", t.line());
    }

    /// `U` switches Ultra, but "Update the docs" is a sentence. The screen takes the letter back
    /// and then offers all of them again.
    #[test]
    fn letters_that_chose_something_are_taken_back() {
        for (letters, chose) in [
            ("u", "Opus max Ultra"),
            ("1", "Sol xhigh"),
            ("2u", "Fable max Ultra"),
        ] {
            let mut t = Try::empty();
            t.press("tab");
            for letter in letters.chars() {
                assert_eq!(t.press(&letter.to_string()), Did::Letter(None), "{letters}");
            }
            assert_eq!(names::words(&t.prompt.pick.choice(&t.home)), chose);
            for _ in letters.chars() {
                t.prompt.take_back(None, &t.home, &t.cx);
            }
            assert_eq!(names::words(&t.prompt.pick.choice(&t.home)), "Opus max");
            assert!(matches!(t.prompt.under, Under::Nothing), "{letters}");
            t.press(letters);
            assert_eq!(t.text(), letters);
        }
        // Kimi has no Ultra and there is no ninth earlier choice, so these are only text.
        for (open, letter) in [("tab down down down u", "u"), ("tab 9", "9")] {
            let mut t = Try::empty();
            t.press(open);
            assert_eq!(t.text(), letter, "{open}");
        }
    }

    #[test]
    fn right_leads_from_an_empty_prompt_to_the_tiles() {
        let mut t = Try::empty();
        assert_eq!(t.press("right"), Did::Done, "there are no tiles");
        t.cx.tiles = true;
        assert_eq!(t.press("right"), Did::Pass);
        assert_eq!(t.press("tab right"), Did::Done);
        assert!(t.line().starts_with("Claude · Sonnet"), "{}", t.line());
        assert_eq!(t.press("esc a right"), Did::Done, "the text comes first");
    }

    #[test]
    fn an_effort_stays_while_models_without_it_go_by() {
        let mut t = Try::new();
        t.press("@astra space @persistent space");
        let astra = "Codex · Astra 6.3 · persistent";
        assert!(t.line().starts_with(astra), "{}", t.line());
        t.press("tab right");
        assert!(t.line().starts_with("Codex · Sol · xhigh"), "{}", t.line());
        t.press("down down");
        assert!(t.line().starts_with("OpenCode · GLM"), "{}", t.line());
        assert!(!t.line().contains("max"), "{}", t.line());
        assert!(t.line().contains("pay per use"), "{}", t.line());
        t.press("up up left");
        assert!(t.line().starts_with(astra), "{}", t.line());
    }

    #[test]
    fn ctrl_c_closes_the_lists_then_clears_the_text_and_then_quits() {
        let mut t = Try::new();
        t.cx.tall = true;
        t.press("tab down");
        t.tap("~/src/api");
        assert_eq!(t.press("ctrl+c"), Did::Done);
        assert!(matches!(t.prompt.under, Under::Models(_)) && t.text() == TEXT);
        assert_eq!(t.press("ctrl+c"), Did::Done);
        assert!(matches!(t.prompt.under, Under::Nothing) && t.text() == TEXT);
        assert!(t.line().starts_with("Codex · Astra"), "the choice stays");
        assert_eq!(t.press("ctrl+c"), Did::Done);
        assert!(t.text().is_empty());
        assert!(t.line().starts_with("Codex · Astra"), "the choice stays");
        assert_eq!(t.press("ctrl+c"), Did::Pass);
        t.press("ctrl+z");
        assert_eq!(t.text(), TEXT, "undo brings the text back");
    }

    /// Opens the list of folders, and reads no files for the `@`, so that only this list wakes
    /// the test.
    fn open_folders(t: &mut Try) {
        let reader = t.prompt.reader.take();
        t.press("@folder enter");
        t.prompt.reader = reader;
    }

    // [prompt.choice]
    #[test]
    fn tab_finishes_a_path_in_place_and_only_enter_chooses_it() {
        use std::fs::{create_dir, write};
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let code = dir.path().join("code");
        create_dir(&code).unwrap();
        create_dir(dir.path().join(".other")).unwrap();
        for name in ["shop", "shell", ".settings", "cat猫", "cat犬"] {
            create_dir(code.join(name)).unwrap();
        }
        write(code.join("short"), "").unwrap();
        let (wake, events) = channel();
        let mut t = Try::new();
        t.prompt.me = Some(dir.path().to_str().unwrap().to_owned());
        t.prompt.reader = Some(crate::run::FolderReader::new(wake));
        let complete = |t: &mut Try, path: &str, expected: &str| {
            open_folders(t);
            t.paste(path);
            t.press("tab");
            events.recv_timeout(Duration::from_secs(5)).unwrap();
            t.prompt.changed(&t.home, &t.cx);
            let lines = t.prompt.lines(&t.home, &t.cx);
            let field = lines.iter().find(|line| line.key == "folder").unwrap();
            assert_eq!(field.text(), expected);
            assert_eq!(t.text(), TEXT);
            assert!(t.sent.is_empty());
        };
        for (typed, want) in [
            ("~/", "~/code/"),
            ("~/code/s", "~/code/sh"),
            ("~/code/sh", "~/code/sh"),
            ("~/code/ca", "~/code/cat"),
            ("~/code/.", "~/code/.settings/"),
            ("~/code/no", "~/code/no"),
            ("~/missing/no", "~/missing/no"),
        ] {
            complete(&mut t, typed, want);
            t.press("esc");
        }
        complete(&mut t, "~/code/sho", "~/code/shop/");
        t.press("enter");
        assert_eq!(folder(&t), code.join("shop").to_str().unwrap());
        assert!(t.sent.is_empty());
    }

    #[test]
    fn a_late_folder_match_cannot_replace_edits_or_reopen_the_field() {
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("shop")).unwrap();
        let (wake, events) = channel();
        let mut t = Try::new();
        t.prompt.reader = Some(crate::run::FolderReader::new(wake));
        let path = dir.path().join("sh");
        let path = path.to_str().unwrap();
        open_folders(&mut t);
        t.paste(path);
        t.press("tab enter");
        // The keys reach the prompt before the wake reaches the screen.
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        t.press("e");
        t.prompt.changed(&t.home, &t.cx);
        t.press("enter");
        assert_eq!(folder(&t), format!("{path}e"));
        open_folders(&mut t);
        t.paste(path);
        t.press("tab");
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        t.press("esc");
        t.prompt.changed(&t.home, &t.cx);
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
    }

    /// Someone types the first letters of `@folder`, and then taps the folder.
    // [prompt.choice]
    #[test]
    fn a_tap_on_the_folder_leaves_no_letters_of_its_name() {
        let mut t = Try::new();
        t.cx.tall = true;
        t.press("@fol");
        t.tap("~/src/api");
        assert!(matches!(t.prompt.under, Under::Folders(..)));
        t.tap("~/src/site");
        assert_eq!(folder(&t), SITE);
        t.press("enter");
        assert_eq!(t.starts()[0].1.trim(), TEXT.trim());
    }

    /// Letters that were typed for a list or for a command don't go out with the prompt once
    /// that list is open. Anything else may be the start of a word, so it stays.
    // [prompt.names]
    #[test]
    fn a_tap_that_opens_a_list_leaves_no_letters_of_a_name() {
        for (typed, hit, left) in [
            ("@fol", Hit::Folders, ""),
            ("@fol", Hit::Models, ""),
            ("@so", Hit::Models, ""),
            ("/", Hit::Models, ""),
            ("/mod", Hit::Models, ""),
            ("/re", Hit::Models, "/re"),
            ("@prom", Hit::Models, "@prom"),
            ("@prom", Hit::Folders, "@prom"),
        ] {
            let mut t = in_folder(&PATHS);
            t.press(typed);
            let what = format!("{typed}, {hit:?}");
            let did = t.prompt.tap(&Tap(hit.tap()), &t.home, &t.cx);
            assert_eq!((did, t.text()), (Did::Done, left), "{what}");
            let list = match t.prompt.under {
                Under::Models(_) => Hit::Models,
                Under::Folders(..) => Hit::Folders,
                _ => Hit::Keys,
            };
            assert_eq!(list, hit, "{what}");
        }
        // The list names Ctrl+G beside `/editor`.
        for (keys, text) in [("/ ctrl+g", ""), ("/re ctrl+g", "/re")] {
            let did = Try::empty().press(keys);
            assert_eq!(did, Did::And(Then::Edit(text.into())), "{keys}");
        }
    }

    #[test]
    fn a_folder_is_picked_from_the_list_by_name_or_by_path() {
        let mut t = Try::new();
        t.cx.tall = true;
        t.press("@site space");
        assert_eq!((&*folder(&t), t.text()), (SITE, TEXT));
        t.press("@fold");
        assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
        t.press("enter si");
        assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
        t.press("enter");
        assert_eq!(folder(&t), SITE);
        assert!(t.sent.is_empty(), "the list's Enter picks the folder");
        t.press("tab");
        t.tap("~/src/site");
        t.press("~/new/ enter");
        assert_eq!(folder(&t), "/Users/me/new");
        assert!(matches!(t.prompt.under, Under::Models(_)));
        t.tap("~/new");
        t.tap("~/src/api");
        assert_eq!(folder(&t), API);
        assert_eq!(t.text(), TEXT);
    }

    #[test]
    fn everything_that_a_key_does_takes_a_tap() {
        let mut t = Try::new();
        for (tap, starts) in [
            // The level in the heading, and the list with its rows.
            ("max", "Claude · Opus 5.6 · max  Ultra"),
            ("Tab models", "Claude · Opus 5.6 · max  Ultra"),
            ("Terra", "Codex · Terra · max  Ultra"),
            ("low", "Codex · Terra · low "),
            ("Antigravity", "Antigravity · Neon · low"),
            // A low level turned Ultra off, and Ultra needs a high one.
            ("Sol", "Codex · Sol · low "),
            ("Ultra needs xhigh", "Codex · Sol · max  Ultra"),
            ("xhigh", "Codex · Sol · xhigh  Ultra"),
            ("U", "Codex · Sol · xhigh "),
            ("Ultra off", "Codex · Sol · xhigh  Ultra"),
            ("Ultra on", "Codex · Sol · xhigh "),
            ("Shift+Tab cycle", "Codex · Sol · max "),
            ("2 Fable max", "Claude · Fable · max "),
            ("Mission", "Mission"),
        ] {
            t.tap(tap);
            assert!(t.line().starts_with(starts), "{tap}: {}", t.line());
        }
        t.tap("Ctrl+S default");
        assert!(matches!(&t.sent[..], [HomeRequest::SetDefault { .. }]));
        t.reply(HomeReply::Done);
        t.tap("Esc undo");
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert!(t.head().starts_with("Claude · Opus 5.6 · max  Ultra"));
        // A name in the list, and the heading while a name is typed.
        t.cx.now += READ;
        t.press("@s");
        t.tap("@sonnet");
        assert!(t.line().starts_with("Claude · Sonnet · max  Ultra"));
        t.press("@t");
        t.tap("max  Ultra");
        assert!(t.line().starts_with("Codex · Terra · low "));
        t.tap("Shift+Tab effort");
        assert!(t.line().starts_with("Codex · Terra · medium "));
        assert_eq!(t.text(), TEXT);
        t.tap("Enter start");
        assert_eq!(t.starts()[0].2, "Terra medium");
    }

    #[test]
    fn a_command_does_what_its_key_does() {
        let run = |words: &str| {
            let mut t = Try::empty();
            let did = t.press(words);
            (t, did)
        };
        for words in ["/mod enter", "/ tab", "/model tab", "/e up down enter"] {
            let (t, did) = run(words);
            let models = matches!(t.prompt.under, Under::Models(_));
            assert!(did == Did::Done && models, "{words}: {:?}", t.prompt.under);
            assert_eq!((t.text(), t.sent.len()), ("", 0), "{words}");
        }
        // The arrows move the level at once, and Right leads on from it.
        let (t, _) = run("/effort enter left left");
        assert!(t.head().starts_with("Claude · Opus 5.6 · high "));
        for (words, starts) in [
            ("/model space sol enter", "Codex · Sol · max "),
            ("/ down up space fable space", "Claude · Fable · max "),
            ("/model space codex tab", "Codex · Astra 6.3 · persistent "),
            ("/effort space h enter", "Claude · Opus 5.6 · high "),
            ("/effort space ultrac tab", "Claude · Opus 5.6 · max  Ultra"),
            ("/mis enter", "Mission"),
        ] {
            let (t, _) = run(words);
            assert!(t.head().starts_with(starts), "{words}: {}", t.head());
            assert_eq!((t.text(), t.sent.len()), ("", 0), "{words}");
        }
        let (t, _) = run("/mission space fix space the space wall enter");
        assert_eq!(t.starts()[0].1, "fix the wall");
        assert_eq!(t.starts()[0].2, "Mission");

        let (_, did) = run("/editor enter");
        assert_eq!(did, Did::And(Then::Edit(String::new())));
        let (_, did) = run("/res space");
        assert_eq!(did, Did::Done, "a space in the middle of a word is text");
        let (_, did) = run("/resume space");
        let closed = Then::Tap(Which::Sessions, Tap("head closed".into()));
        assert_eq!(did, Did::And(closed));
        let (t, _) = run("/default enter");
        assert_eq!(t.line(), "Claude Opus max is the default.");
        assert!(t.sent.is_empty(), "nothing differs from it");
        let (t, _) = run("@sol space /default enter");
        assert!(matches!(
            &t.sent[..],
            [HomeRequest::ChangeDefault {
                edit: DefaultEdit::Model {
                    model: Some(Family::Sol),
                    effort: None,
                    ..
                },
                ..
            }]
        ));
        let (t, _) = run("@sol space @site space /clear enter");
        assert!(t.head().starts_with("Claude · Opus 5.6 · max "));
        assert_eq!(t.place(), "~/src/site", "the folder is where the person is");
    }

    #[test]
    fn a_word_after_a_slash_that_is_no_command_goes_to_the_client() {
        for (words, prompt) in [
            ("/review enter", "/review"),
            ("/review space the space diff enter", "/review the diff"),
            ("/usr/bin space is space full enter", "/usr/bin is full"),
            ("/clear esc enter", "/clear"),
            ("/model esc space x enter", "/model x"),
            ("see space /clear enter", "see /clear"),
            ("/clear space x", ""),
        ] {
            let mut t = Try::empty();
            t.press(words);
            let started = t.starts();
            let started = started.first().map_or("", |start| &start.1);
            assert_eq!(started, prompt, "{words}");
        }
    }

    /// A prompt whose folder has these files.
    fn in_folder(paths: &[&str]) -> Try {
        let mut t = Try::empty();
        t.prompt.files = Some(Indexed {
            folder: t.prompt.pick.choice(&t.home).folder.unwrap(),
            files: Files::named(paths),
            since: NOW,
            fresh: false,
        });
        t
    }

    const PATHS: [&str; 5] = [
        "src/prompt.rs",
        "src/solver/mod.rs",
        "docs/my notes.md",
        "README.md",
        "src/",
    ];

    #[test]
    fn files_stand_after_the_names_and_stay_in_the_prompt() {
        let mut t = in_folder(&PATHS);
        t.press("see space @sol");
        let words = |t: &Try| -> Vec<_> {
            let (names, at) = t.prompt.names(&t.home);
            let sign = |i| if Some(i) == at { ">" } else { "" };
            let names = names.iter().enumerate();
            names
                .map(|(i, n)| format!("{}{}", sign(i), n.typed()))
                .collect()
        };
        assert_eq!(words(&t), [">@sol", "@src/solver/mod.rs"]);
        t.press("down enter");
        assert_eq!((t.text(), t.sent.len()), ("see @src/solver/mod.rs ", 0));
        assert!(t.head().starts_with("Claude · Opus"), "no model was chosen");

        // Enter takes the file that a word begins, and starts once the whole name is there.
        let mut t = in_folder(&PATHS);
        t.press("see space @prom");
        assert_eq!(
            (words(&t), &t.foot()[t.foot().len() - 12..]),
            (vec![">@src/prompt.rs".into()], "Enter choose")
        );
        t.press("enter");
        assert_eq!((t.text(), t.sent.len()), ("see @src/prompt.rs ", 0));
        t.press("back enter");
        assert_eq!(t.starts()[0].1, "see @src/prompt.rs");

        // Letters from its middle offer it, and Enter sends them as they are.
        for (keys, sent) in [
            ("@rompt enter", "@rompt"),
            ("@rompt space enter", "@rompt"),
            ("@rompt tab enter", "@src/prompt.rs"),
            ("@rompt down space x enter", "@src/prompt.rs x"),
        ] {
            let mut t = in_folder(&PATHS);
            t.press(keys);
            assert_eq!(t.starts()[0].1, sent, "{keys}");
        }

        // A folder stays open with what is in it, and a name with a space has quotes.
        let mut t = in_folder(&PATHS);
        t.press("@src tab");
        assert_eq!(t.text(), "@src/");
        assert_eq!(words(&t), ["@src/prompt.rs", "@src/solver/mod.rs"]);
        t.press("down down enter");
        assert_eq!(t.text(), "@src/solver/mod.rs ");
        t.press("@notes tab");
        assert_eq!(t.text(), "@src/solver/mod.rs @\"docs/my notes.md\" ");
        t.press("enter");
        assert!(
            t.prompt.files.is_none(),
            "nobody holds the names after a start"
        );
    }

    #[test]
    fn a_file_is_found_as_soon_as_it_was_read() {
        let mut t = in_folder(&[]);
        t.press("@prom");
        assert!(matches!(t.prompt.under, Under::Nothing));
        let read = |t: &mut Try| {
            let files = t.prompt.files.as_mut().unwrap();
            (files.files, files.fresh) = (Files::named(&PATHS), true);
            t.prompt.changed(&t.home, &t.cx);
        };
        read(&mut t);
        assert!(matches!(&t.prompt.under, Under::Names { files, .. } if files.len() == 1));
        // What Esc made text stays text, and an update of the daemon opens nothing again.
        t.press("esc");
        read(&mut t);
        assert!(matches!(t.prompt.under, Under::Nothing));

        // The highlight stays on the name that an arrow chose.
        let mut t = in_folder(&["zz/sol"]);
        t.press("@so down down");
        assert_eq!(t.prompt.lit(&t.home), Some(Word::File("zz/sol".into())));
        let files = t.prompt.files.as_mut().unwrap();
        (files.files, files.fresh) = (Files::named(&["so", "zz/sol"]), true);
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(t.prompt.lit(&t.home), Some(Word::File("zz/sol".into())));
    }

    #[test]
    fn no_row_of_names_files_or_commands_is_wider_than_its_pane() {
        let long = "crates/vapor-home/src/a_file_with_a_very_long_name_that_fits_nowhere.rs";
        for width in [27, 30, 33, 39, 47, 48, 51, 62, 63, 75, 81, 120] {
            for keys in [
                "@",
                "@s",
                "@a",
                "@l",
                "@m",
                "@fold",
                "/",
                "/model space",
                "/effort space",
            ] {
                let mut t = in_folder(&[long, "src/main.rs", "a/b/c/d/e/lib.rs"]);
                t.cx.width = width;
                t.press(keys);
                for _ in 0..t.prompt.names(&t.home).0.len() {
                    let Under::Names { files, .. } = &t.prompt.under else {
                        panic!("{keys} lists nothing");
                    };
                    let names = t.prompt.names(&t.home);
                    let list = picker::list(&names, files, &t.prompt.pick, &t.home, &t.cx, None);
                    for line in list.iter().filter(|line| line.key.starts_with("name")) {
                        let gap = if line.right.is_empty() { 0 } else { 2 };
                        let cells = picker::width(&line.left) + gap + picker::width(&line.right);
                        let words = line.text();
                        assert!(cells <= usize::from(width), "{width}: {words}");
                        let path = words.contains('/') && !words.starts_with('/')
                            || words.starts_with("@a_file");
                        assert!(path || !words.contains('…'), "{width}: {words}");
                    }
                    let marked = list.iter().filter(|line| line.marked).count();
                    assert_eq!(marked, 1, "{keys} at {width}");
                    t.press("down");
                }
            }
        }
    }

    #[test]
    fn without_a_login_there_is_only_the_prompt() {
        let mut t = Try::new();
        t.home = first_run();
        assert_eq!(t.prompt.lines(&t.home, &t.cx).len(), 1);
        for key in ["enter", "tab"] {
            assert_eq!(t.press(key), Did::And(Then::Focus(Which::Setup)));
        }
        t.press("@s");
        assert_eq!(t.prompt.lines(&t.home, &t.cx).len(), 1);
        assert!(t.sent.is_empty());
    }

    #[test]
    fn nothing_takes_the_keys_unseen_once_the_last_login_is_gone() {
        for open in ["tab", "@s"] {
            let mut t = Try::new();
            t.press(open);
            assert!(!matches!(t.prompt.under, Under::Nothing), "{open}");
            t.home = first_run();
            t.prompt.changed(&t.home, &t.cx);
            // Someone may tap a row in the moment before it goes away.
            for late in [Hit::Models, Hit::Folders] {
                t.prompt.tap(&Tap(late.tap()), &t.home, &t.cx);
            }
            assert_eq!(t.press("up"), Did::Pass, "{open}");
            // No name opens anything either, and the letters stay where the cursor shows.
            t.press("space @folder enter");
            assert!(t.text().ends_with(" @folder"), "{open}");
            let lines = t.prompt.lines(&t.home, &t.cx);
            assert!(lines.len() == 1 && lines[0].cursor.is_some(), "{open}");
        }
    }

    // [screen.letters] [prompt.choice]
    #[test]
    fn an_open_folder_field_keeps_the_cursor_when_the_shell_or_logins_change() {
        for before in ["", "/src"] {
            let mut t = Try::empty();
            t.cx.tall = true;
            if before.is_empty() {
                t.press("@folder enter");
            } else {
                t.press("tab");
                t.tap("~/src/api");
            }
            t.press(before);
            t.typed_in(SITE, 1);
            assert_eq!(folder(&t), API);
            t.home = first_run();
            t.prompt.changed(&t.home, &t.cx);
            for late in [Hit::Models, Hit::Folders] {
                t.prompt.tap(&Tap(late.tap()), &t.home, &t.cx);
            }
            let lines = t.prompt.lines(&t.home, &t.cx);
            assert!(
                lines
                    .iter()
                    .any(|l| l.key == "folder" && l.cursor.is_some())
            );
            t.paste("/example");
            t.press("s enter");
            let lines = t.prompt.lines(&t.home, &t.cx);
            let field = lines.iter().find(|l| l.cursor.is_some()).unwrap();
            assert_eq!(field.key, "folder");
            assert_eq!(field.text(), format!("{before}/examples"));
            assert_eq!(t.text(), "");
            assert!(t.sent.is_empty());
            t.press("esc");
            assert!(t.prompt.free());
        }
    }

    // [prompt.names]
    #[test]
    fn a_name_and_a_mission_brief_keep_their_text_across_setup() {
        for (typed, before) in [
            ("@s", "@s"),
            ("@mission space", ""),
            ("@mission space fix", "fix"),
        ] {
            let mut t = Try::empty();
            t.press(typed);
            t.home = first_run();
            t.prompt.changed(&t.home, &t.cx);
            assert!(t.prompt.lines(&t.home, &t.cx)[0].cursor.is_some());
            t.paste("more");
            t.home = sample();
            t.prompt.changed(&t.home, &t.cx);
            assert_eq!(t.text(), format!("{before}more"));
            if typed.starts_with("@mission") {
                assert!(t.line().starts_with("Mission"));
            }
            assert!(t.sent.is_empty());
        }
    }

    #[test]
    fn microphone_denied_shows_why_toggle_and_settings_action() {
        let voice = Voice::pretend();
        let mut t = Try::empty();
        t.prompt = Prompt::default().with_voice(voice.clone(), true);
        t.press("f2");
        voice.say(r#"{"is":"failed","why":"denied"}"#);
        t.prompt.changed(&t.home, &t.cx);
        let lines = t.prompt.lines(&t.home, &t.cx);
        let rendered = lines.iter().map(Line::text).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("Rex Server"), "{rendered}");
        assert!(
            rendered.contains("Vapor runs inside Rex Server"),
            "{rendered}"
        );
        assert!(rendered.contains("[─●]"), "{rendered}");
        if crate::guide::can_open_microphone_settings() {
            assert!(rendered.contains("Open Microphone settings"), "{rendered}");
            assert!(
                lines.iter().any(|line| {
                    line.left.iter().any(|piece| {
                        matches!(piece, Piece::Text { tap: Some(tap), .. } if tap.0 == Hit::Microphone.tap())
                    })
                }),
                "button has Hit::Microphone tap"
            );
        }
    }

    // ---- Any keys ----

    fn any_key() -> impl Strategy<Value = Key> {
        let named = "tab shift+tab up down left right esc enter space back ctrl+c ctrl+s ctrl+z";
        prop_oneof![
            3 => proptest::sample::select(keys(named)),
            2 => proptest::sample::select(keys("@@@asomlecdfhknti")),
        ]
    }

    // [prompt.choice]
    #[test]
    fn esc_restores_the_drafts_substitute_after_saving_another_default() {
        let mut t = Try::empty();
        t.home.choices.instead = instead::astra();
        t.paste(TEXT);
        t.cx.width = Margins::of(40).width;
        t.press("tab down ctrl+s");
        assert!(matches!(
            t.sent.as_slice(),
            [HomeRequest::ChangeDefault {
                edit: DefaultEdit::Model {
                    model: Some(Family::Neon),
                    ..
                },
                ..
            }]
        ));
        t.home.choices.models.push(Family::Neon);
        t.home.choices.instead = None;
        t.reply(HomeReply::Done);
        t.press("esc");
        assert_eq!(t.home.choices.default.target, Target::Model(Family::Opus));
        assert!(t.head().contains("Astra"), "{}", t.head());
        t.press("enter");
        assert!(matches!(
            t.sent.as_slice(),
            [_, HomeRequest::Start { choice, instead_of: Some(wanted), .. }]
                if choice.target == Target::Model(Family::Astra)
                    && wanted.target == Target::Model(Family::Opus)
        ));
    }

    proptest! {
        // [prompt.choice]
        #[test]
        fn enter_starts_what_the_heading_said(
            pressed in proptest::collection::vec((any_key(), any::<bool>()), 0..60),
            cols in proptest::sample::select(vec![40, 60, 80]),
            away in any::<bool>(),
            full in any::<bool>(),
        ) {
            let mut t = if away { drawing() } else { Try::new() };
            // This is the only offer. Esc can restore it after Ctrl+S changes the default.
            let offered_for = full.then_some(t.home.choices.default.target);
            if full {
                t.home.choices.instead = instead::astra();
                t.press("ctrl+c");
                t.paste(TEXT);
            }
            t.cx.width = Margins::of(cols).width;
            for (key, works) in pressed {
                let line = t.head();
                let did = t.prompt.key(key, &t.home, &t.cx);
                t.note(did);
                t.cx.now += READ;
                match t.sent.pop() {
                    Some(HomeRequest::Start { prompt, choice, instead_of, .. }) => {
                        prop_assert!(!prompt.trim().is_empty());
                        let mut home = t.home.clone();
                        if let Some(wanted) = &instead_of {
                            prop_assert_eq!(choice.target, Target::Model(Family::Astra));
                            prop_assert_eq!(Some(wanted.target), offered_for);
                            prop_assert!(choice.login.is_none());
                            // Only the daemon's proposal for these levels predicts
                            // a login. Editing the default can withdraw it.
                            let proposed = home.choices.instead.as_ref().map(|i| &i.choice);
                            let login = proposed.filter(|c| c.effort == choice.effort && c.ultra == choice.ultra)
                                .and_then(|c| c.login.clone());
                            let astra = home.models.iter_mut().flat_map(|r| &mut r.models)
                                .find(|m| m.family == Family::Astra).unwrap();
                            astra.order = login.into_iter().collect();
                            astra.by_effort.clear();
                        }
                        let mut cx = t.cx;
                        cx.now -= READ;
                        let started = ends::head(&Pick::of(&choice), &home, &cx);
                        let started = started.rows(t.cx.width, false, true).remove(0).text();
                        prop_assert_eq!(started.trim_start_matches("♨︎ "), &line);
                        let away = matches!(
                            choice.target,
                            Target::Model(f) if away && f.client() == Client::Antigravity
                        );
                        prop_assert!(!away, "{line}");
                        if works {
                            let wanted = instead_of.unwrap_or(choice);
                            vapor_core::choice::remember(&mut t.home.choices, &wanted);
                            t.reply(HomeReply::Started { id: "s".into() });
                        } else {
                            t.refuse("No.");
                            prop_assert_eq!(t.text().trim(), prompt.trim());
                        }
                    }
                    Some(HomeRequest::SetDefault { choice }) => {
                        vapor_core::choice::make_default(&mut t.home.choices, &choice);
                        // The daemon looks again, and the new default has room.
                        t.home.choices.instead = None;
                        t.reply(HomeReply::Done);
                        prop_assert!(!t.prompt.pick.differs(&t.home));
                    }
                    Some(_) => t.reply(HomeReply::Done),
                    None => {}
                }
            }
        }
    }
}
