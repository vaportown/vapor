// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The list of what Vapor does by itself. The first run shows the part of it that a careful
//! person may not want, and Settings under the logins shows all of it.
//!
//! Each item has a mark, a name, and a short sentence that says what Vapor does. The sentence
//! stands beside the name, or under it in a narrower pane. Nobody has to look for it, because
//! one of them says where text goes and what that costs. The rest about the highlighted item
//! stands in the last row of the screen, so that the list itself stays short.
//!
//! Setup offers a default effort. Settings opens New sessions to choose effort,
//! a client for Home, and a separate model or connection for each client.

use crate::fit::Token;
use crate::view::{CellWidth, Cx, Foot, Head, Join, Line, Piece, Tap, Tone, Which, wrap};
use std::cmp::Ordering::{Equal, Greater, Less};
use std::collections::BTreeMap;
use vapor_core::presentation::switch;
use vapor_proto::home::{Home, HomeRequest};
use vapor_proto::settings::{Quality, QualityRow, Setting, Settings};

#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
pub use desktop::Defaults;

pub const REVIEW: &str = "review-setup";
pub const LOCAL_MODELS: &str = "local-models";

/// All of them. What belongs to another one stands under it.
pub const ALL: [Setting; Setting::ALL.len()] = [
    Setting::ClaimResets,
    Setting::ApprovePermissions,
    Setting::ContinueTurns,
    Setting::SwitchLogins,
    Setting::OtherClients,
    Setting::FocusNeeds,
    Setting::SessionQuestions,
    Setting::SessionDetails,
    Setting::Shepherd,
    Setting::MissionScaling,
    Setting::QuestionHints,
    Setting::CloseFinished,
    Setting::SummarizeSessions,
    Setting::LocalSummaries,
    Setting::RenewSignIns,
];

/// What the summaries are for. The list itself says who reads the text, and the price.
const PURPOSE: &str = "Titles and chapters, covered by your plans.";
const LOCAL_HINTS: &str = "Send question lines to local Ollama.";
/// What approvals say while they are off, because their own sentence is about what goes through.
const WAITS: &str = "While it's off, each request waits for you.";
/// What a switch says while the one that it belongs to is off.
const IDLE: &str = "Only while the switch above is on.";
/// What the last row says about something that this screen can't change. The list says why.
const FIXED: &str = "You can't change this here.";
/// What stands above the switches.
const SWITCHES: &str = "Vapor does these without asking.";

/// Cells between the names and the sentences beside them.
const GAP: usize = 2;
/// Cells of a mark and the space after it.
const MARK: usize = 4;
/// A sentence stands beside its name when it has this many cells there. That is one row for
/// all but the two that nobody may miss.
const LEAST: usize = 38;
/// A wide pane gives a sentence no more than this. Two short rows are quicker to read than one
/// long row, and they are the same in every pane that has room for them.
const MOST: usize = 44;
/// From this width on, the last row of the screen writes the key as a word.
const WORDS: u16 = 63;

/// What an item is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// One of the values that the quality can have.
    Quality(Quality),
    Switch(Setting),
    NewSessions,
    Review,
}

impl What {
    /// Names the item in a tap and for the highlight.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NewSessions => crate::defaults::OPEN,
            Self::Review => REVIEW,
            Self::Quality(quality) => quality.name(),
            Self::Switch(setting) => setting.name(),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::NewSessions => "New sessions",
            Self::Review => "Review setup",
            Self::Quality(quality) => quality.label(),
            Self::Switch(setting) => setting.label(),
        }
    }
}

/// What the person chose on this screen. It goes before what the daemon says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub quality: Option<Quality>,
    pub to: BTreeMap<Setting, bool>,
}

impl Chosen {
    /// Chooses this quality, or gives the switch its other value. One that the person can't
    /// change keeps its own.
    pub fn turn(&mut self, item: &Item) {
        match item.what {
            What::Quality(quality) if !item.fixed && !item.on => self.quality = Some(quality),
            What::Switch(setting) if !item.fixed => {
                self.to.insert(setting, !item.on);
            }
            _ => {}
        }
    }

    /// Drops choices that match the daemon's current values so reopening setup only sends edits.
    pub fn drop_unchanged(&mut self, settings: &Settings) {
        if let Some(row) = &settings.quality
            && self.quality == Some(row.value)
        {
            self.quality = None;
        }
        self.to
            .retain(|&setting, &mut on| settings.row(setting).is_none_or(|row| row.on != on));
    }

    /// First run sends the whole list. Settings sends one item. Each answer goes with the
    /// sentence the person saw. Leave their quality default alone unless they changed it.
    #[must_use]
    pub fn ask(&self, items: &[Item], confirm: bool) -> HomeRequest {
        let mut to = BTreeMap::new();
        let mut quality = None;
        for item in items.iter().filter(|item| !item.fixed) {
            match item.what {
                What::NewSessions | What::Review => continue,
                What::Quality(_) => quality = self.quality,
                What::Switch(setting) => {
                    // Reopening setup must never reaffirm a summary policy or
                    // replace another screen's changes to untouched switches.
                    let pick = self.to.get(&setting).copied();
                    if let Some(on) = switch(item.on, item.fixed, item.idle, confirm, pick).save {
                        to.insert(setting.answer(on, &item.says), on);
                    }
                }
            }
        }
        HomeRequest::Set {
            to,
            quality,
            local_model: None,
            confirm,
        }
    }

    /// Every summary notice belongs to the same switch.
    pub fn join(&mut self, mut later: Self) {
        self.quality = later.quality.or(self.quality);
        for answer in [
            Setting::SummarizeWithClaudeCodexAntigravity,
            Setting::SummarizeIncludingGrok,
        ] {
            if let Some(on) = later.to.remove(&answer) {
                later.to.insert(Setting::SummarizeSessions, on);
            }
        }
        self.to.extend(later.to);
    }
}

/// One item as the person sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub what: What,
    /// The switch is on, or this is the chosen quality.
    pub on: bool,
    /// The person can't change it here, and the list says why.
    fixed: bool,
    /// What stands in the list, and what the last row of the screen adds to it.
    says: String,
    more: String,
    /// Nobody may miss what it says, so the list always has it.
    must: bool,
    /// Most people don't expect it, so it's as bright as the name.
    loud: bool,
    /// It has no effect while the one above it is off.
    idle: bool,
}

/// A single offer from the live Settings list. Keep the exact disclosure
/// and any related switch in the review, including across feed updates.
#[cfg(feature = "desktop")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preference {
    pub key: Setting,
    pub item: Item,
    pub explanation: Vec<String>,
    // Preserve even a fixed value's underlying disclosure, which can
    // change independently of the reason displayed on its own row.
    related: Option<vapor_proto::settings::Row>,
}

#[cfg(feature = "desktop")]
impl List {
    pub(crate) fn preference(&self, home: &Home, key: Setting) -> Option<Preference> {
        let settings = &home.settings;
        let mut rows = settings.rows.iter().filter(|row| row.setting == key);
        let row = rows.next()?;
        let item = self
            .items
            .iter()
            .find(|item| item.what == What::Switch(key))?;
        // A reply can beat the feed. Never offer the opposite of an
        // outdated value, even if it happens to have the same label.
        if !settings.confirmed
            || rows.next().is_some()
            || item.on != row.on
            || !switch(item.on, item.fixed, item.idle, false, None).review
        {
            return None;
        }
        let mut explanation = Vec::new();
        let mut say = |line: &str| {
            if !line.is_empty() && !explanation.iter().any(|s| s == line) {
                explanation.push(line.to_owned());
            }
        };
        // Keep the exact sentence Chosen::ask uses to resolve consent.
        // A legacy summary notice must never name a different set of readers.
        if key != Setting::SummarizeSessions && !key.says().starts_with(&item.says) {
            say(key.says());
        }
        say(&item.says);
        say(&item.more);
        if self.switches != SWITCHES {
            say(self.switches);
        }
        let pair = [
            (Setting::SwitchLogins, Setting::OtherClients),
            (Setting::SummarizeSessions, Setting::LocalSummaries),
        ]
        .into_iter()
        .find(|&(parent, child)| key == parent || key == child);
        let mut related = None;
        if let Some((parent, child)) = pair {
            let other = if key == child { parent } else { child };
            let mut matches = settings.rows.iter().filter(|row| row.setting == other);
            related = matches.next().cloned();
            if matches.next().is_some() {
                return None;
            }
            if key == child {
                let source = related.as_ref().filter(|row| row.on)?;
                say(&format!("{} stays on.", parent.label()));
                let notice = source.says();
                if notice.trim().is_empty() {
                    return None;
                }
                if key == Setting::LocalSummaries {
                    say("Current summary policy");
                    say(notice);
                    say(if item.on {
                        "Turning this off skips local Ollama. The summary policy can still send session text to remote providers."
                    } else {
                        "Using local Ollama first still allows the summary policy to send session text to remote providers."
                    });
                } else {
                    say(notice);
                }
            } else if let Some(child_row) = &related {
                let value = if child_row.on { "On" } else { "Off" };
                say(&format!(
                    "{} stays {value}. It applies only when {} is on.",
                    child.label(),
                    parent.label()
                ));
                if child_row.on {
                    say(child.says());
                    say(child_row.says());
                }
            }
        }
        Some(Preference {
            key,
            item: item.clone(),
            explanation,
            related,
        })
    }
}

/// The list as the person sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    /// Setup starts with the effort options. Settings starts with navigation.
    pub items: Vec<Item>,
    /// What stands beside the name of the quality, and then what else can stand there on this
    /// screen. It has the rows of the longest one, so that nothing moves when somebody chooses.
    about: Vec<String>,
    switches: &'static str,
    setup: bool,
}

/// How much of the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// A phone. The last row of the screen has no room for more words there, so the list also
    /// says what the summaries are for. Everything to press has space under it for a thumb.
    Whole,
    /// With space between the switches.
    Airy,
    Close,
    /// Without the sentences that the last row of the screen can say one at a time.
    Short,
}

/// The rows of the list.
#[derive(Debug)]
pub struct Rows {
    pub lines: Vec<Line>,
    /// The first row of each item.
    pub at: Vec<usize>,
    /// Some sentences had no room. The last row of the screen says them.
    pub short: bool,
}

/// What stands above the values of the quality.
fn quality_heading() -> String {
    format!("{} for new sessions", Quality::LABEL)
}

/// What the stronger one costs, or what goes before both of them until the person has `chosen`
/// one. What nobody can change here says only why.
fn about(row: &QualityRow, chosen: bool) -> Vec<String> {
    if let Some(why) = &row.fixed {
        return vec![why.clone()];
    }
    let best = Quality::Best.label();
    let mut says = vec![format!("{best} uses up your limits sooner.")];
    let saved = row
        .saved
        .as_ref()
        .map(|saved| format!("You saved {saved}. Saved effort takes priority."));
    says.extend(row.note.clone().or(saved));
    if !chosen {
        says.reverse();
    }
    says
}

/// The first sentence, and the rest.
fn halves(says: &str) -> (&str, &str) {
    let end = says.find(". ").map_or(says.len(), |at| at + 1);
    let (first, rest) = says.split_at(end);
    (first, rest.trim_start())
}

/// The heading of this page, and what Esc does. A tap on those words does the same.
pub fn head(name: &'static str, esc: &str) -> Head {
    let close = Token::new(Tone::Dim, esc).tap("close");
    Head {
        name,
        ..Head::of(Which::Setup)
    }
    .right(vec![close])
}

/// What Enter does, for the last row of the screen: in words, or beside its sign.
pub fn enter(words: &str, short: &str, cx: &Cx) -> Vec<Token> {
    let says = if cx.width < WORDS {
        format!("↵ {short}")
    } else {
        format!("Enter {words}")
    };
    vec![Token::new(Tone::Dim, says).or(30, "↵")]
}

impl List {
    /// A connection can be set up before anyone sees the subscription defaults.
    pub(crate) fn for_home(which: &[Setting], home: &Home, chosen: &Chosen) -> Self {
        let mut list = Self::of(which, &home.settings, chosen);
        let menu = which == ALL;
        let connections = !home.choices.connections.is_empty();
        let subscriptions = home
            .models
            .iter()
            .any(|r| r.client != vapor_proto::home::Client::OpenCode && !r.models.is_empty());
        if menu || connections && !subscriptions {
            list.items
                .retain(|item| matches!(item.what, What::Switch(_)));
            list.about.clear();
        }
        if menu {
            let open = |what, more: &str| Item {
                what,
                more: more.into(),
                on: false,
                fixed: false,
                says: String::new(),
                must: false,
                loud: false,
                idle: false,
            };
            list.items
                .insert(0, open(What::Review, "Review first-run choices."));
            if subscriptions || connections || !home.choices.connection_policy.defaults.is_empty() {
                let hint = if subscriptions {
                    "Choose models and effort."
                } else {
                    "Choose connections."
                };
                list.items.insert(0, open(What::NewSessions, hint));
            }
        }
        if connections {
            list.switches = "On API or cloud connections, you handle approvals. Vapor skips summaries and switching.";
        }
        list
    }

    /// The quality and these switches as they are, with what the person chose. One that the
    /// daemon doesn't name is left out.
    pub fn of(which: &[Setting], settings: &Settings, chosen: &Chosen) -> Self {
        let (mut items, mut says) = (Vec::new(), Vec::new());
        if let Some(row) = &settings.quality {
            let mine = chosen.quality.filter(|_| row.fixed.is_none());
            let value = mine.unwrap_or(row.value);
            says = about(row, mine.is_some());
            let fixed = row.fixed.is_some();
            items.extend(Quality::ALL.map(|quality| {
                let more = match quality {
                    _ if fixed => FIXED,
                    Quality::Best => "The models think as long as they can.",
                    Quality::Balanced => "The models think less. Limits last longer.",
                };
                Item {
                    what: What::Quality(quality),
                    on: value == quality,
                    fixed,
                    // Without a client there are no models to name.
                    says: match row.means(quality) {
                        "" => String::new(),
                        models => format!("{models}."),
                    },
                    more: more.into(),
                    must: true,
                    loud: false,
                    idle: false,
                }
            }));
        }
        let on = |setting: Setting| {
            let row = settings.row(setting)?;
            let mine = chosen.to.get(&setting).copied();
            Some(switch(row.on, row.fixed.is_some(), false, false, mine).on)
        };
        items.extend(which.iter().filter_map(|&setting| {
            let row = settings.row(setting)?;
            let on_now = on(setting)?;
            let idle = (setting == Setting::OtherClients
                && on(Setting::SwitchLogins) != Some(true))
                || (setting == Setting::LocalSummaries
                    && on(Setting::SummarizeSessions) != Some(true));
            let (says, more) = match setting {
                _ if idle => (IDLE, ""),
                // Whoever presses Enter at once has to know where that ends.
                Setting::ApprovePermissions if on_now => (setting.says(), ""),
                Setting::ApprovePermissions => (setting.says(), WAITS),
                Setting::SwitchLogins => {
                    let others = on(Setting::OtherClients) != Some(false);
                    let says = match others {
                        // Settings has a switch of its own for other clients, below this one.
                        _ if which.contains(&Setting::OtherClients) => {
                            "The conversation goes along."
                        }
                        true => "The conversation can go to any client.",
                        false => "The conversation stays in its client.",
                    };
                    let more = if others {
                        "The same client's logins come first."
                    } else {
                        "Only the login changes."
                    };
                    (says, more)
                }
                Setting::QuestionHints => {
                    (LOCAL_HINTS, "Uses Muse Glimmer 1.5 or your local model.")
                }
                Setting::SummarizeSessions => (Setting::SummarizeIncludingGrok.says(), PURPOSE),
                Setting::LocalSummaries => (
                    "Write summaries in local Ollama.",
                    "Uses your local model at zero plan cost.",
                ),
                // Show where to read the reply even when the footer only has room for the key.
                Setting::CloseFinished => (setting.says(), ""),
                setting => halves(setting.says()),
            };
            // The first run asks for a yes to the sentence, so nothing takes its place there.
            // A reply can beat the feed. The old readers no longer describe the switch then.
            let note = row.note.as_deref().filter(|_| {
                !idle
                    && settings.confirmed
                    && (setting != Setting::SummarizeSessions
                        || row.on && !chosen.to.contains_key(&setting))
            });
            let told = row.fixed.as_deref().or(note);
            let approve = setting == Setting::ApprovePermissions;
            Some(Item {
                what: What::Switch(setting),
                on: on_now,
                fixed: row.fixed.is_some(),
                says: told.unwrap_or(says).into(),
                more: if row.fixed.is_some() { FIXED } else { more }.into(),
                must: told.is_some()
                    || approve
                    || matches!(
                        setting,
                        Setting::SummarizeSessions
                            | Setting::LocalSummaries
                            | Setting::QuestionHints
                            | Setting::CloseFinished
                    ),
                loud: told.is_none() && approve && on_now,
                idle,
            })
        }));
        Self {
            items,
            about: says,
            switches: SWITCHES,
            setup: which == Setting::FIRST_RUN,
        }
    }

    /// The cell where the sentences begin, when they have room beside the names.
    pub fn beside(&self, width: u16) -> Option<usize> {
        let heading = self.about.first().map(|_| quality_heading().width());
        let names = self.items.iter().map(Item::ends).chain(heading).max()?;
        Some(names + GAP).filter(|at| usize::from(width) >= at + LEAST)
    }

    /// The list in this much `room`. Beside the names, the sentences take no rows of their own,
    /// so the list is the same in every pane that is wide enough. Under the names, it uses the
    /// room there is, and leaves some of them to the last row of the screen when it `may`. A
    /// pane that is too low even then scrolls.
    pub fn rows(&self, cx: &Cx, room: usize, may: bool) -> Rows {
        let beside = self.beside(cx.width);
        let looks: &[Look] = match beside {
            _ if cx.narrow() => &[Look::Whole],
            Some(_) => &[Look::Close],
            None if may => &[Look::Airy, Look::Close, Look::Short],
            None => &[Look::Airy, Look::Close],
        };
        let mut rows = self.draw(cx, beside, looks[0]);
        for look in &looks[1..] {
            if rows.lines.len() > room {
                rows = self.draw(cx, beside, *look);
            }
        }
        rows
    }

    fn draw(&self, cx: &Cx, beside: Option<usize>, look: Look) -> Rows {
        let width = usize::from(cx.width);
        let is_value = |item: &&Item| !matches!(item.what, What::Switch(_));
        let values = self.items.iter().take_while(is_value).count();
        // Keep the model lists aligned when they fit. Best has a shorter label
        // than Balanced, so its longer list can start a few cells earlier.
        let labels = &self.items[..values];
        let aligned = beside.or_else(|| {
            let fit = labels.iter().all(|v| v.ends() + v.says.width() < width);
            labels
                .iter()
                .map(Item::ends)
                .max()
                .filter(|_| fit)
                .map(|at| at + GAP)
        });
        let airy = matches!(look, Look::Whole | Look::Airy);
        let mut lines = self.heading(beside, width, look);
        let mut at = Vec::new();
        for (n, item) in self.items.iter().enumerate() {
            let space = match n.cmp(&values) {
                Less => look == Look::Whole,
                // In compact setup give this gap to the worktree notice.
                Equal => n > 0 && !(self.setup && look == Look::Short),
                Greater => airy,
            };
            if space {
                lines.push(Line::blank());
            }
            if n == values {
                lines.extend(Line::flow("list", Tone::Text, self.switches, width));
                if airy {
                    lines.push(Line::blank());
                }
            }
            at.push(lines.len());
            let column = if n < values {
                aligned
                    .map(|at| at.min(width.saturating_sub(item.says.width()).max(item.ends() + 1)))
            } else {
                beside
            };
            let mut rows = item.lines(column, width, look);
            // On the 54-column setup screen keep both destinations and the
            // quota cost in sight without displacing the cache preview. Only
            // compact the standard hint. Never shorten a service notice.
            if look == Look::Short
                && let Some(row) = rows.first_mut()
            {
                match item.what {
                    What::Switch(Setting::MissionScaling) if !item.must => {
                        row.left
                            .push(Piece::new(Tone::Dim, "  Use spare weekly quota."));
                    }
                    What::Switch(Setting::QuestionHints)
                        if self.setup && !item.fixed && item.says == LOCAL_HINTS =>
                    {
                        row.left
                            .push(Piece::new(Tone::Dim, "  Lines to local Ollama."));
                        rows.truncate(1);
                    }
                    _ => {}
                }
            }
            // Short rows have at least 48 cells. Put GitHub access beside
            // the switch before setup confirmation or a tap can enable it.
            // Keep the space above the list for the disk cleanup preview.
            if look == Look::Short
                && item.what == What::Switch(Setting::Shepherd)
                && (self.setup || !item.on)
                && !item.must
                && let Some(row) = rows.first_mut()
            {
                row.left
                    .push(Piece::new(Tone::Dim, "  GitHub PRs every 2h."));
            }
            lines.extend(rows);
        }
        Rows {
            lines,
            at,
            short: look == Look::Short,
        }
    }

    /// The name of the quality, and what stands beside it or under it.
    fn heading(&self, beside: Option<usize>, width: usize, look: Look) -> Vec<Line> {
        let Some(says) = self.about.first() else {
            return Vec::new();
        };
        let words = |tone| move |row: String| vec![Piece::new(tone, row)];
        let room = width.saturating_sub(beside.unwrap_or(0)).min(MOST);
        let rows = self.about.iter().map(|says| wrap(says, room, 0).len());
        let says = sentence(says, room).into_iter();
        let mut says: Vec<_> = says.map(words(Tone::Dim)).collect();
        says.resize(rows.max().unwrap_or(0), Vec::new());
        // The last row of the screen says as much about each value.
        let fixed = self.items.first().is_some_and(|item| item.fixed);
        if look == Look::Short && self.about.len() == 1 && !fixed {
            says.clear();
        }
        let name = wrap(&quality_heading(), width, 0).into_iter();
        let name = name.map(words(Tone::Text)).collect();
        rows_of("list", (0, name), says, beside, 0)
    }
}

impl Item {
    /// What the last row of the screen says while it has the highlight: what the list leaves out,
    /// or else its name, and what Enter does. It never leaves an end empty, because the screen
    /// would then look for words in the item, where a dim one has its mark first, and would say
    /// that Enter opens it.
    pub fn foot(&self, short: bool, cx: &Cx) -> Foot {
        let says = if short && !self.must && !self.says.is_empty() {
            self.says.as_str()
        } else if self.what == What::Switch(Setting::Shepherd) && !self.must {
            halves(&self.more).1
        } else {
            &self.more
        };
        // A phone has no room for a sentence beside the key. What can't change has no key.
        let fits = self.fixed || !cx.narrow();
        let says = Some(says).filter(|says| !says.is_empty() && fits);
        let does = match self.what {
            _ if self.fixed => None,
            What::NewSessions | What::Review => Some(("open", "open")),
            What::Quality(_) if self.on => None,
            What::Quality(_) => Some(("choose", "choose")),
            What::Switch(_) if self.on => Some(("turn off", "off")),
            What::Switch(_) => Some(("turn on", "on")),
        };
        Foot {
            left: vec![says.map_or_else(
                || Token::title(Tone::Dim, self.what.label(), 8),
                |says| Token::new(Tone::Dim, says),
            )],
            right: does.map_or_else(
                || vec![Token::none()],
                |(words, short)| enter(words, short, cx),
            ),
        }
    }

    const fn indent(&self) -> usize {
        match self.what {
            What::Switch(Setting::OtherClients | Setting::LocalSummaries) => 2,
            _ => 0,
        }
    }

    /// Its mark and its name. The narrowest phone has no room for the longest in one row.
    fn name(&self, width: usize) -> Vec<Vec<Piece>> {
        // A tick means that something is chosen, as in the queue. The box says that it can
        // change, also without color. Green is on, and amber isn't the default.
        let (mark, tone) = match (self.what, self.on) {
            (What::NewSessions, _) => ("N  ", Tone::Title),
            // Keep both setup shortcuts on one row. Each has its own tap target.
            (What::Review, _) => {
                let (review, local) = if width < 34 {
                    ("R Setup", "L Local")
                } else {
                    ("R  Review setup", "L  Local models")
                };
                return vec![vec![
                    Piece::tap(Tone::Title, review, REVIEW),
                    Piece::new(Tone::Dim, "   "),
                    Piece::tap(Tone::Title, local, LOCAL_MODELS),
                ]];
            }
            (What::Quality(Quality::Best), true) => ("(•)", Tone::Good),
            (What::Quality(_), true) => ("(•)", Tone::Changed),
            (What::Quality(_), false) => ("( )", Tone::Dim),
            (What::Switch(_), true) => ("[✓]", Tone::Good),
            (What::Switch(_), false) => ("[ ]", Tone::Changed),
        };
        let quiet = self.fixed || self.idle;
        let (tone, words) = if quiet {
            (Tone::Dim, Tone::Dim)
        } else {
            (tone, Tone::Text)
        };
        let rows = wrap(&format!("{mark} {}", self.what.label()), width, MARK);
        rows.into_iter()
            .map(|row| match row.strip_prefix(mark) {
                Some(name) => vec![Piece::new(tone, mark), Piece::new(words, name)],
                None => vec![Piece::new(words, row)],
            })
            .collect()
    }

    /// The cell after its name, when that has one row.
    fn ends(&self) -> usize {
        self.indent() + cells(&self.name(usize::MAX).concat())
    }

    /// What it says in this look, in rows of this many cells.
    fn says(&self, room: usize, look: Look) -> Vec<Vec<Piece>> {
        let more = !self.fixed
            && matches!(
                self.what,
                What::Switch(
                    Setting::SummarizeSessions | Setting::LocalSummaries | Setting::QuestionHints
                )
            );
        let says = match look {
            Look::Short if !self.must => String::new(),
            Look::Whole if more => format!("{} {}", self.says, self.more),
            _ => self.says.clone(),
        };
        let says = says.trim();
        if says.is_empty() {
            return Vec::new();
        }
        let mut loud = self.loud;
        let rows = sentence(says, room).into_iter();
        rows.map(|row| {
            let end = row.find('.').map(|at| at + 1);
            let at = if loud { end.unwrap_or(row.len()) } else { 0 };
            loud &= end.is_none();
            let (first, rest) = row.split_at(at);
            let words = [(Tone::Text, first), (Tone::Dim, rest)].into_iter();
            let words = words.filter(|(_, words)| !words.is_empty());
            words.map(|(tone, words)| Piece::new(tone, words)).collect()
        })
        .collect()
    }

    /// The sentence begins at the cell `beside` of the row with the name, or else under the name.
    /// A tap on any of the rows is a tap on the item.
    fn lines(&self, beside: Option<usize>, width: usize, look: Look) -> Vec<Line> {
        let under = self.indent() + MARK;
        let room = width.saturating_sub(beside.unwrap_or(under)).min(MOST);
        let name = self.name(width.saturating_sub(self.indent()));
        let key = self.what.name();
        let mut says = self.says(room, look);
        // The cleanup notice stays beside the switch even when the other
        // details move to the footer. A tap on it toggles the same setting.
        if self.what == What::Switch(Setting::Shepherd) && !self.must {
            let (cleanup, _) = halves(&self.more);
            says.extend(
                sentence(cleanup, room)
                    .into_iter()
                    .map(|line| vec![Piece::new(Tone::Dim, line)]),
            );
        }
        let mut lines = rows_of(key, (self.indent(), name), says, beside, under);
        for line in &mut lines {
            line.tap = Some(Tap(key.into()));
            // Turning summaries or local model switches on asks for an explicit yes.
            line.asks = !self.on
                && matches!(
                    self.what,
                    What::Switch(
                        Setting::SummarizeSessions
                            | Setting::LocalSummaries
                            | Setting::QuestionHints
                    )
                );
        }
        lines
    }
}

fn cells(pieces: &[Piece]) -> usize {
    pieces.iter().map(Piece::width).sum()
}

/// A name with its indent, and its sentence: from the cell `beside` of the same row on, or from
/// the cell `under` of the next one. Each of the two is one line of text.
fn rows_of(
    key: &str,
    (indent, mut name): (usize, Vec<Vec<Piece>>),
    says: Vec<Vec<Piece>>,
    beside: Option<usize>,
    under: usize,
) -> Vec<Line> {
    let mut says = says.into_iter().enumerate();
    let mut label = 0;
    if let (Some(at), Some(row)) = (beside, name.first_mut())
        && let Some((_, first)) = says.next()
    {
        let space = at.saturating_sub(indent + cells(row));
        row.push(Piece::new(Tone::Dim, " ".repeat(space)));
        label = row.len();
        row.extend(first);
    }
    let name = name.into_iter().enumerate();
    let name = name.map(|(n, row)| (n, indent, row));
    let says = says.map(|(n, row)| (n, beside.unwrap_or(under), row));
    let rows = name.chain(says).map(|(n, indent, left)| Line {
        indent: u16::try_from(indent).unwrap_or(u16::MAX),
        join: Join::nth(n),
        ..Line::new(key, left)
    });
    let mut rows: Vec<_> = rows.collect();
    if let Some(first) = rows.first_mut() {
        first.label = label;
    }
    rows
}

/// The text in as few rows as it needs. A single word in the last row looks left over, so the
/// rows above it get shorter, as long as that takes no row more.
fn sentence(text: &str, room: usize) -> Vec<String> {
    let rows = wrap(text, room, 0);
    let count = rows.len();
    (1..=room)
        .rev()
        .map(|room| wrap(text, room, 0))
        .take_while(|rows| rows.len() == count)
        .find(|rows| count == 1 || rows[count - 1].contains(' '))
        .unwrap_or(rows)
}

#[cfg(test)]
pub(crate) mod tests;
