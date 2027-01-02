// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a prompt will start, the words for it, what the chosen model has left, and the lists
//! of names and folders.

use crate::cursor::{Field, Typed};
use crate::ends;
use crate::files::Found;
use crate::names::{Word, last, words};
use crate::view::{CellWidth, Code, Cx, Key, Line, Piece, Tap, Tone, cut};
use crate::{curve, usage};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use vapor_core::choice;
use vapor_core::strength;
use vapor_core::usage_outlook::{back, when};
use vapor_proto::connection::{ConnectionDefault, Selection, Source};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{
    Choice, Client, Cost, Effort, Family, Home, Instead, Login, LoginState, Model, OpenRouterModel,
    ProjectMatch, Room, Target, Window,
};
use vapor_proto::settings::{Quality, Setting};

/// How many earlier choices the list of models offers.
const RECENT: usize = 3;
/// As many as a model can have, with Ultra.
const LEVELS: usize = 8;

/// What a tap on a word of the prompt does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Hit {
    /// Opens the session that was started last.
    Open,
    /// Opens or closes the list of models.
    Models,
    /// Raises the effort by one level.
    Raise,
    /// Switches Ultra.
    Ultra,
    /// Enter and Esc.
    Start,
    /// The number changes with each quote, even if its label stays the same.
    StartPaid(u64),
    RefreshPaid(u64),
    Resolve(u64),
    Undo,
    /// Opens the list of folders.
    Folders,
    /// F2.
    Speak,
    /// Opens macOS Microphone settings and floating guide when voice permission was denied.
    Microphone,
    /// Moves from the empty prompt to the session grid.
    Sessions,
    /// Shows the page with every key.
    Keys,
    MakeDefault,
    /// A delayed tap must still name the selected revision and folder.
    Remember(Choice),
    Pick(Word),
    OpenRouter(OpenRouterModel),
    Filters,
    /// Chooses this login for the next start. Only its own page has it.
    Login(String),
}

impl Hit {
    pub(crate) fn tap(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub(crate) fn read(tap: &Tap) -> Option<Self> {
        serde_json::from_str(&tap.0).ok()
    }
}

// ---- The choice ----

/// Every model that some login offers.
pub(crate) fn models(home: &Home) -> impl Iterator<Item = &Model> {
    home.models.iter().flat_map(|row| &row.models)
}

pub(crate) fn find(home: &Home, family: Family) -> Option<&Model> {
    models(home).find(|m| m.family == family)
}

pub(crate) fn room(target: Target, home: &Home) -> Room {
    match target {
        // The manager waits for usage by itself.
        Target::Mission | Target::Connection(_) => Room::Ready,
        Target::Model(family) => find(home, family).map_or(Room::NoLogin, |m| m.room),
    }
}

/// The machine policy is distinct from merely having no logins. A damaged
/// catalog must also block starts until its folder requirements can be read.
pub(crate) fn restricted(home: &Home) -> bool {
    home.choices.connection_policy.connections_only || home.choices.connections_invalid
}

pub(crate) fn has_connections(home: &Home) -> bool {
    !home.choices.connections.is_empty()
        || restricted(home)
        || !home.choices.connection_policy.defaults.is_empty()
}

pub(crate) fn blocked(home: &Home) -> Option<&'static str> {
    let team = home.choices.connection_policy.managed;
    if home.choices.connections_invalid {
        return Some(if team {
            "Vapor couldn't read the team settings. Ask your administrator to check them."
        } else {
            "Vapor couldn't read the connections. In another terminal, run"
        });
    }
    if !home.choices.connections.is_empty() || !has_connections(home) {
        return None;
    }
    (restricted(home) || home.models.is_empty()).then_some(if team {
        "No connections are available. Ask your administrator to add one."
    } else {
        "No connections are available. To add one, run"
    })
}

pub(crate) fn check_command(home: &Home) -> &'static str {
    if home.choices.connection_policy.managed {
        CHECK_FOLDER
    } else if home.choices.connections_invalid {
        CHECK_CONNECTIONS
    } else {
        ADD_CONNECTION
    }
}

/// The default is a recommendation in this picker. It never supplies a target.
fn preference<'a>(home: &'a Home, c: &Selection) -> Option<&'a ConnectionDefault> {
    home.choices
        .connection_policy
        .defaults
        .get(&c.source.provider())
}

pub(crate) fn default_label(home: &Home, c: &Selection) -> Option<&'static str> {
    let default = preference(home, c).filter(|d| d.matches(c))?;
    Some(if default.admin {
        "Team default"
    } else {
        "Your default"
    })
}

/// One invitation to review the team's choices on an otherwise empty Home.
/// Tapping it opens the picker without selecting a destination.
pub(crate) fn team_hint(pick: &Pick, home: &Home, cx: &Cx) -> Option<Line> {
    let policy = &home.choices.connection_policy;
    if !restricted(home)
        || !policy.managed
        || !cx.focused
        || home.rex != vapor_proto::home::Rex::Connected
        || !home.sessions.is_empty()
        || !home.needs.is_empty()
        || !home.missions.is_empty()
    {
        return None;
    }
    let choice = pick.choice(home);
    let words = if home.choices.connections_invalid {
        "Vapor couldn't read team settings.".into()
    } else if home.choices.connections.is_empty() {
        "No team connections are available.".into()
    } else if choice.connection_id().is_some() || binding(&choice, home).is_some() {
        return None;
    } else if policy.defaults.values().any(|d| d.stale) {
        "A saved default changed. Press Tab.".into()
    } else {
        let names: Vec<_> = connections(&choice, home)
            .filter(|c| default_label(home, c).is_some())
            .map(|c| Client::for_connection(c).name())
            .collect();
        match names.as_slice() {
            [] => return None,
            [a] => format!("Review the {a} default"),
            [a, b] => format!("Review defaults for {a} and {b}"),
            _ => format!("Review {} client defaults", names.len()),
        }
    };
    let width = usize::from(cx.width);
    let label = if words.width() <= width {
        words
    } else {
        "Tab to review".into()
    };
    Some(Line::new(
        "team",
        vec![Piece::tap(Tone::Dim, label, Hit::Models.tap())],
    ))
}

pub(crate) fn can_remember(choice: &Choice, home: &Home) -> bool {
    choice
        .folder
        .as_deref()
        .is_some_and(|path| std::path::Path::new(path).is_absolute())
        && binding(choice, home).is_none()
        && selected(choice, home).is_some_and(|c| {
            home.choices
                .connection_policy
                .can_remember(c.source.provider())
                && default_label(home, c).is_none()
        })
}

/// The same command on first run and when adding another login.
pub(crate) fn setup_help(home: &Home, width: u16) -> Vec<Line> {
    if home.choices.connection_policy.managed {
        return command("Team API and cloud connections ·", CHECK_CONNECTIONS, width);
    }
    let line = |tone, words| Line::new("setup", vec![Piece::new(tone, words)]);
    let title = "API or cloud (no subscription)";
    let mut lines = if usize::from(width) >= title.len() {
        vec![line(Tone::Title, title)]
    } else {
        vec![
            line(Tone::Title, "API or cloud"),
            line(Tone::Dim, "No subscription needed"),
        ]
    };
    lines.extend(command("In another terminal, run", ADD_CONNECTION, width));
    let options = "Options · vapor connections --help";
    let words = if usize::from(width) >= options.width() {
        options
    } else {
        "vapor connections --help"
    };
    lines.push(line(Tone::Dim, words));
    lines
}

/// A one-line reminder for a screen with another main action.
pub(crate) fn add_hint(width: u16) -> Vec<Line> {
    command("API or cloud ·", ADD_CONNECTION, width)
}

/// Keep the command together when its introduction has to go on its own row.
pub(crate) fn command(label: &str, words: &str, width: u16) -> Vec<Line> {
    let command = Piece::new(Tone::Text, words);
    if usize::from(width) > label.width() + words.width() {
        let label = Piece::new(Tone::Dim, format!("{label} "));
        vec![Line::new("setup", vec![label, command])]
    } else {
        vec![
            Line::new(
                "setup",
                vec![Piece::new(Tone::Dim, label.trim_end_matches(" ·"))],
            ),
            Line::new("setup", vec![command]),
        ]
    }
}

const ADD_CONNECTION: &str = "vapor connections add";
pub(crate) const CHECK_CONNECTIONS: &str = "vapor connections list";
pub(crate) const CHECK_FOLDER: &str = "vapor connections here";

fn switches_logins(home: &Home) -> Option<bool> {
    home.settings.row(Setting::SwitchLogins).map(|row| row.on)
}

pub(crate) fn switching(home: &Home) -> &'static str {
    match switches_logins(home) {
        Some(true) => "Subscription logins can switch.",
        Some(false) => "Subscription login switching is off.",
        None => "Settings control subscription login switching.",
    }
}

/// This is a preview. Only the daemon can follow symlinks and check local configuration.
pub(crate) fn binding<'a>(choice: &Choice, home: &'a Home) -> Option<&'a str> {
    let projects = &home.choices.connection_projects;
    if projects.is_empty() {
        return None;
    }
    let folder = std::path::Path::new(choice.folder.as_deref()?);
    folder
        .ancestors()
        .find_map(|path| projects.get(path.to_str()?).map(String::as_str))
}

pub(crate) fn connections_only(choice: &Choice, home: &Home) -> bool {
    restricted(home)
        || (home.models.is_empty() && has_connections(home))
        || binding(choice, home).is_some()
}

pub(crate) fn connections<'a>(
    choice: &Choice,
    home: &'a Home,
) -> impl Iterator<Item = &'a Selection> {
    let required = binding(choice, home);
    home.choices
        .connections
        .iter()
        .filter(move |c| !home.choices.connections_invalid && required.is_none_or(|id| id == c.id))
}

pub(crate) fn selected<'a>(choice: &Choice, home: &'a Home) -> Option<&'a Selection> {
    let id = choice.connection_id()?;
    connections(choice, home)
        .find(|c| c.id == id && choice::same(choice, &Choice::on_connection(c)))
}

pub(crate) fn needs_connection(choice: &Choice, home: &Home) -> bool {
    (connections_only(choice, home) || matches!(choice.target, Target::Connection(_)))
        && selected(choice, home).is_none()
}

pub(crate) fn source(selection: &Selection) -> &'static str {
    match selection.source {
        Source::CodexApi => "Codex API",
        Source::CodexProvider => "Codex provider",
        Source::ClaudeApi => "Claude API",
        Source::ClaudeGateway => "Claude gateway",
        Source::Bedrock => "Bedrock",
        Source::Vertex => "Vertex AI",
        Source::Foundry => "Foundry",
        Source::AgyGemini => "Gemini API",
        Source::AgyAdc => "Google Cloud ADC",
    }
}

/// What the person changed for the next start. Anything absent is the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Pick {
    target: Option<Target>,
    /// The default and its substitute when the person began writing. Never
    /// save the state of the logins. Enter checks them again.
    #[serde(skip_serializing_if = "Option::is_none")]
    draft: Option<Target>,
    /// No client was chosen when this draft began. A refresh or restart
    /// cannot turn a missing choice into a subscription or a paid default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unselected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    substitute: Option<(Target, Option<Effort>, bool)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) openrouter_model: Option<OpenRouterModel>,
    /// The level they asked for. It stays while they look at a model that lacks it.
    effort: Option<Effort>,
    /// Whether it may split large tasks among agents.
    ultra: Option<bool>,
    /// A folder the person chose takes precedence over any inference.
    folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<Box<Route>>,
    /// The ID of the login that this start has to use.
    pub(crate) login: Option<String>,
}

/// Keep the last ordinary folder for missions and for Esc. The project from a
/// previous start remains subject to the same checks, even without a new match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Route {
    fallback: Option<String>,
    inherited: Option<ProjectMatch>,
    suggested: Option<ProjectMatch>,
}

impl Route {
    pub(crate) fn project(&self) -> Option<&ProjectMatch> {
        self.suggested.as_ref().or(self.inherited.as_ref())
    }

    pub(crate) fn after(&self) -> Self {
        Self {
            fallback: self.fallback.clone(),
            inherited: self.project().cloned(),
            suggested: None,
        }
    }
}

fn substitute(home: &Home) -> Option<(Target, Option<Effort>, bool)> {
    let choice = &home.choices.instead.as_ref()?.choice;
    Some((choice.target, choice.effort, choice.ultra))
}

/// A command naming only a client uses the same model as its name in the
/// prompt. A command pins the client, even when a different one has room.
pub fn client_start(home: &Home, client: Client) -> Option<Started> {
    if restricted(home) {
        return None;
    }
    let mut pick = Pick::default();
    pick.subscription(client, home);
    let Target::Model(family) = pick.target? else {
        return None;
    };
    find(home, family)?;
    let choice = pick.wanted(home);
    Some(Started {
        ultra: choice.ultra.then_some(true),
        ..Started::new(family, choice.effort)
    })
}

pub(crate) fn retired(choice: &Choice) -> bool {
    choice.target == Target::Model(Family::DeepSeek)
        || choice
            .openrouter_model
            .as_ref()
            .is_some_and(|id| choice::deepseek_flash(id.as_str()))
}

/// The last different choices that can be made again, newest first. The default isn't one of
/// them, because Enter alone makes it.
pub(crate) fn recent(home: &Home) -> Vec<Choice> {
    if restricted(home) {
        return Vec::new();
    }
    let default = Pick::default().wanted(home);
    let mut found: Vec<Choice> = Vec::new();
    for old in &home.choices.recent {
        if retired(old) {
            continue;
        }
        let offered = match old.target {
            Target::Model(family) => find(home, family).is_some(),
            Target::Mission => !home.models.is_empty(),
            Target::Connection(_) => false,
        };
        let again = Pick::of(old).choice(home);
        let new = !choice::same(&again, &default) && !found.contains(&again);
        // Without its login it would be another choice.
        if offered && new && again.login == old.login && found.len() < RECENT {
            found.push(again);
        }
    }
    found
}

/// Ultra splits large tasks, so a lower level turns it off, and it raises one that is lower.
/// Codex has it in place of a level, so a low one beside it would promise what doesn't happen.
pub(crate) fn goes_with_ultra(effort: Effort) -> bool {
    effort.is_step() && effort >= Effort::Xhigh
}

impl Pick {
    /// The changes that make this choice again.
    pub(crate) fn of(choice: &Choice) -> Self {
        Self {
            target: Some(choice.target),
            draft: None,
            unselected: false,
            substitute: None,
            openrouter_model: choice.openrouter_model.clone(),
            effort: choice.effort,
            ultra: Some(choice.ultra),
            folder: choice.folder.clone(),
            route: None,
            login: choice.login.clone(),
        }
    }

    pub(crate) fn drafting(&mut self, home: &Home, writing: bool) {
        if !writing {
            self.draft = None;
            self.substitute = None;
            self.unselected = false;
        } else if self.target.is_none() && self.draft.is_none() && !self.unselected {
            if connections_only(&self.wanted(home), home) || self.unselected(home) {
                self.unselected = true;
            } else if !home.models.is_empty() {
                self.draft = Some(home.choices.default.target);
                self.substitute = substitute(home);
            }
        }
    }

    pub(crate) fn explicit(&self) -> bool {
        self.target.is_some()
    }

    /// An empty prompt with a paid default waits for a choice. Editing the
    /// connection later must never turn that draft into a subscription start.
    pub(crate) fn unselected(&self, home: &Home) -> bool {
        matches!(self.target, Some(Target::Connection(_))) && self.login.is_none()
            || self.target.is_none()
                && (self.unselected
                    || (self.draft.is_none()
                        && self.login.is_none()
                        && crate::defaults::needs_choice(home)))
    }

    pub(crate) fn explicit_effort(&self, choice: &Choice) -> Option<Effort> {
        (self.effort.is_some() || self.ultra.is_some())
            .then_some(choice.effort)
            .flatten()
    }

    fn target(&self, home: &Home) -> Target {
        self.target
            .or(self.draft)
            .unwrap_or(home.choices.default.target)
    }

    /// The login that the person chose, while Vapor has it and it runs the chosen model.
    pub(crate) fn named<'a>(&self, home: &'a Home) -> Option<&'a Login> {
        let id = self.login.as_ref()?;
        let Target::Model(family) = self.target(home) else {
            return None;
        };
        let logins = &mut home.usage.logins.iter();
        logins.find(|login| login.id == *id && login.client == family.client())
    }

    /// The changes that ask for the default again, with this level and folder.
    pub(crate) fn of_default(wanted: &Choice) -> Self {
        Self {
            target: None,
            ..Self::of(wanted)
        }
    }

    /// What a start leaves for the next prompt: its folder. The daemon needs a moment to put
    /// that first in its list, and the next Enter may come sooner.
    pub(crate) fn after(started: &Choice) -> Self {
        Self {
            route: started.folder.as_ref().map(|folder| {
                Box::new(Route {
                    fallback: Some(folder.clone()),
                    ..Route::default()
                })
            }),
            ..Self::default()
        }
    }

    /// The shell supplies a starting directory, not a choice in the picker.
    pub(crate) fn opened_in(&mut self, folder: String) {
        self.use_route(Box::new(Route {
            fallback: Some(folder),
            ..Route::default()
        }));
    }

    pub(crate) fn pin(&mut self, folder: String) {
        self.folder = Some(folder);
        self.route = None;
    }

    pub(crate) fn use_route(&mut self, route: Box<Route>) {
        self.folder = None;
        self.route = Some(route);
    }

    /// Compare the chosen login even if it has disappeared. Enter must then keep the draft.
    /// Opening the list forgets the OpenRouter model, which by itself counts as no change.
    pub(crate) fn same_model(&self, before: &Self, home: &Home) -> bool {
        let shown = |pick: &Self| {
            let choice = pick.choice(home);
            let model = (choice.target, choice.effort, choice.ultra);
            (model, pick.unselected(home))
        };
        let forgotten = self.openrouter_model.is_none();
        self.login == before.login
            && (forgotten || self.openrouter_model == before.openrouter_model)
            && shown(self) == shown(before)
    }

    pub(crate) fn keep_folder(&mut self, mut pick: Self) {
        pick.folder = self.folder.take();
        pick.route = self.route.take();
        *self = pick;
    }

    pub(crate) fn can_route(&self, home: &Home) -> bool {
        self.folder.is_none() && self.target(home) != Target::Mission
    }

    pub(crate) fn project(&self, home: &Home) -> Option<&ProjectMatch> {
        self.route
            .as_ref()?
            .project()
            .filter(|_| self.can_route(home))
    }

    pub(crate) fn remember(&mut self, home: &Home) -> &mut Route {
        self.route.get_or_insert_with(|| {
            Box::new(Route {
                fallback: home.choices.folders.first().cloned(),
                ..Route::default()
            })
        })
    }

    pub(crate) fn suggest(&mut self, project: Option<ProjectMatch>, home: &Home) {
        if project.is_none() && self.route.is_none() {
            return;
        }
        let route = self.remember(home);
        let current = route
            .inherited
            .as_ref()
            .map(|p| &p.folder)
            .or(route.fallback.as_ref());
        route.suggested = project.filter(|p| {
            // A draft inside the project can depend on a narrower set of instructions.
            !current.is_some_and(|cwd| std::path::Path::new(cwd).starts_with(&p.folder))
        });
    }

    pub(crate) fn undo_project(&mut self, home: &Home) -> bool {
        if self.project(home).is_none() {
            return false;
        }
        if let Some(route) = &mut self.route
            && route.suggested.take().is_none()
        {
            route.inherited = None;
        }
        true
    }

    /// The exact choice that Enter starts.
    pub(crate) fn choice(&self, home: &Home) -> Choice {
        let instead = self.instead(home).map(|(choice, _)| choice);
        instead.unwrap_or_else(|| self.wanted(home))
    }

    /// On the same client the wrapper takes the model's usual login order.
    /// Across clients the daemon proposes a first login for one specific
    /// switch. Without a matching proposal, leave the login off the screen.
    pub(crate) fn shown(&self, home: &Home) -> Option<Choice> {
        let Some((mut choice, offer)) = self.instead(home) else {
            return Some(Choice {
                login: self.login.clone(),
                ..self.wanted(home)
            });
        };
        if let (Target::Model(wish), Target::Model(other)) = (self.target(home), choice.target)
            && wish.client() != other.client()
        {
            let proposed = &offer?.choice;
            if (choice.effort, choice.ultra) != (proposed.effort, proposed.ultra) {
                return None;
            }
            if other.client() != Client::OpenCode {
                choice.login = Some(proposed.login.clone()?);
            }
        }
        Some(choice)
    }

    /// What stands in for the default while that has no room, and why. Whoever names a model or
    /// a login gets that one or none.
    pub(crate) fn instead<'a>(&self, home: &'a Home) -> Option<(Choice, Option<&'a Instead>)> {
        if self.target.is_some()
            || self.login.is_some()
            || self.unselected(home)
            || restricted(home)
        {
            return None;
        }
        let (target, effort, ultra) = match self.draft {
            Some(_) => self.substitute?,
            None => substitute(home)?,
        };
        let wanted = self.wanted(home);
        let (Target::Model(wish), Target::Model(family)) = (wanted.target, target) else {
            return None;
        };
        let offered =
            home.choices.instead.as_ref().filter(|i| {
                home.choices.default.target == wanted.target && i.choice.target == target
            });
        // A missing row cannot supply levels. Keep the model so Enter explains
        // why it can't start instead of falling through to another client.
        let (effort, ultra) =
            if (self.effort.is_none() && self.ultra.is_none()) || find(home, family).is_none() {
                (effort, ultra)
            } else {
                // The daemon spoke of the default's own level, and it checks another one like this.
                let wish = Started {
                    ultra: Some(wanted.ultra),
                    ..Started::new(wish, wanted.effort)
                };
                let offered = |other| {
                    let model = find(home, family).filter(|_| other == family);
                    model.map(|model| model.efforts.clone())
                };
                let quality = Quality::Best;
                let runs = strength::counterpart(&wish, family.client(), quality, offered)?.runs;
                (runs.choice_effort(), runs.ultra == Some(true))
            };
        let choice = Choice {
            target,
            effort,
            ultra,
            ..wanted
        };
        Some((choice, offered))
    }

    /// What the person asks for, whether or not it has room.
    pub(crate) fn wanted(&self, home: &Home) -> Choice {
        let default = &home.choices.default;
        let target = self.target(home);
        let (effort, ultra) = match target {
            Target::Mission | Target::Connection(_) => (None, false),
            Target::Model(family) => {
                let model = find(home, family);
                let offered = model.map(|m| m.efforts.as_slice());
                let effort = choice::effort(&home.choices, family, self.effort, offered);
                let saved = home.choices.personal.ultra.contains(&family)
                    || default.ultra && default.target == target;
                let can = model.is_none_or(|m| m.efforts.contains(&Effort::Ultra));
                let ultra = can && self.ultra.unwrap_or(saved);
                let effort = if ultra && effort == Some(Effort::Persistent) {
                    offered.and_then(|levels| strength::level(Effort::Max, levels))
                } else {
                    effort
                };
                (effort, ultra)
            }
        };
        let folder = self
            .folder
            .as_ref()
            .or_else(|| self.project(home).map(|p| &p.folder))
            .or_else(|| self.route.as_ref()?.fallback.as_ref())
            .or(home.choices.folders.first());
        Choice {
            openrouter_model: self
                .openrouter_model
                .clone()
                .filter(|_| target == Target::Model(Family::OpenRouter)),
            target,
            effort,
            ultra,
            folder: folder.cloned(),
            login: match target {
                // Keep the exact token if the connection is withdrawn or changes.
                Target::Connection(_) => self.login.clone(),
                _ => self.named(home).map(|login| login.id.clone()),
            },
        }
    }

    /// The same changes with another model or a mission.
    pub(crate) fn with(&self, target: Target) -> Self {
        Self {
            target: Some(target),
            login: None,
            openrouter_model: None,
            ..self.clone()
        }
    }

    /// [prompt.default] The subscription model Ctrl+S saves, even when another model
    /// stands in for the one the person chose.
    pub(crate) fn default_model(&self, home: &Home) -> Option<Family> {
        match self.target(home) {
            Target::Model(f) if f.client() != Client::OpenCode => Some(f),
            _ => None,
        }
    }

    /// Whether Ctrl+S would change the default.
    pub(crate) fn differs(&self, home: &Home) -> bool {
        if self.unselected(home)
            || matches!(self.target(home), Target::Connection(_))
            || connections_only(&self.wanted(home), home)
        {
            return false;
        }
        // A login is chosen for one start, and it never becomes the default.
        let choice = Choice {
            login: None,
            ..self.wanted(home)
        };
        if let Some(family) = self.default_model(home) {
            let client = family.client();
            let prefs = &home.choices.personal;
            return crate::defaults::paid(home, client).is_some()
                || (self.explicit() && !prefs.models.contains(&family))
                || self
                    .explicit_effort(&choice)
                    .is_some_and(|level| !prefs.efforts.contains(&(family, level)))
                || self.ultra.is_some() && prefs.ultra.contains(&family) != choice.ultra;
        }
        !choice.searches_openrouter() && !choice::same(&choice, &Self::default().wanted(home))
    }

    /// Cycle through the levels, persistent, and Ultra where offered.
    pub(crate) fn raise(&mut self, home: &Home) {
        if self.unselected(home) || connections_only(&self.choice(home), home) {
            return;
        }
        let shown = |pick: &Self| {
            let choice = pick.choice(home);
            (choice.effort, choice.ultra)
        };
        let before = self.clone();
        // What stands in for the default can lack a level, and a key that changes nothing on the
        // screen looks broken.
        for _ in 0..LEVELS {
            self.raise_wanted(home);
            if shown(self) != shown(&before) {
                return;
            }
        }
        *self = before;
    }

    fn raise_wanted(&mut self, home: &Home) {
        let choice = self.wanted(home);
        if let Target::Model(family) = choice.target
            && let Some(model) = find(home, family)
            && let Some(effort) = choice.effort
        {
            let open = effort == Effort::Persistent;
            let next = strength::raise(if open { Effort::Max } else { effort }, &model.efforts);
            let last = open || next.is_none_or(|next| next <= effort);
            if last && !choice.ultra && !open && model.efforts.contains(&Effort::Persistent) {
                self.take(&Word::Effort(Effort::Persistent), home);
            } else if last && !choice.ultra && model.efforts.contains(&Effort::Ultra) {
                self.take(&Word::Effort(Effort::Ultra), home);
            } else {
                self.effort = next;
                self.ultra = Some(false);
            }
        }
    }

    /// Turns Ultra on or off. Only a model that offers it has it on.
    pub(crate) fn switch_ultra(&mut self, home: &Home) {
        if self.choice(home).ultra {
            self.ultra = Some(false);
        } else {
            self.take(&Word::Effort(Effort::Ultra), home);
        }
    }

    /// An explicitly selected login and --subscription bypass a paid
    /// preference. A client name alone waits for a destination.
    pub(crate) fn subscription(&mut self, client: Client, home: &Home) {
        self.openrouter_model = None;
        let usual = choice::first_model(&home.choices, client);
        if let Some(row) = home.models.iter().find(|r| r.client == client) {
            let available =
                |family: &Family| row.models.iter().any(|model| model.family == *family);
            let automatic = || strength::models(client).iter().copied().find(available);
            let local = || {
                (client == Client::OpenCode)
                    .then(|| row.models.first().map(|m| m.family))
                    .flatten()
            };
            // A missing family cannot send a draft to a different client.
            let family = Some(usual)
                .filter(available)
                .or_else(automatic)
                .or_else(local)
                .unwrap_or(usual);
            self.target = Some(Target::Model(family));
        }
    }

    pub(crate) fn take(&mut self, word: &Word, home: &Home) {
        match word {
            Word::Again(choice) => {
                self.target = Some(choice.target);
                self.openrouter_model = choice.openrouter_model.clone();
                self.effort = choice.effort;
                self.ultra = matches!(choice.target, Target::Model(_)).then_some(choice.ultra);
                self.login = choice.login.clone();
            }
            Word::Client(client) => {
                if crate::defaults::paid(home, *client).is_some() {
                    self.target = Some(Target::Connection(*client));
                    self.login = None;
                    self.openrouter_model = None;
                } else {
                    self.subscription(*client, home);
                }
            }
            Word::Target(target) => {
                self.target = Some(*target);
                self.openrouter_model = None;
            }
            Word::Effort(Effort::Ultra) => {
                if !self.wanted(home).effort.is_none_or(goes_with_ultra) {
                    self.effort = Some(Effort::Max);
                }
                self.ultra = Some(true);
            }
            Word::Effort(effort) => {
                self.effort = Some(*effort);
                if !goes_with_ultra(*effort) {
                    self.ultra = Some(false);
                }
            }
            Word::Folder(path) => self.pin(path.clone()),
            Word::Folders | Word::File(_) | Word::Command(_) => {}
        }
        if matches!(word, Word::Target(_) | Word::Client(_)) && self.named(home).is_none() {
            self.login = None;
        }
    }
}

// ---- Words ----

/// Keep the full model name unless its first word is already the client label.
pub(crate) fn without_client(client: Client, model: &str) -> Option<&str> {
    model.strip_prefix(client.name())?.strip_prefix(' ')
}

/// The number of a release as people say it, such as `5.6` or `7`.
pub(crate) fn number(id: &str) -> Option<String> {
    let (family, version) = choice::release(id)?;
    choice::version_number(family, version)
}

/// `Opus`, or `Opus 5.5` while no login with a newer one has room. A model that is paid by
/// use or runs on this computer always has its whole name, such as `Kimi K3.1 Pro`.
pub(crate) fn name(family: Family, home: &Home) -> String {
    if matches!(family.client(), Client::OpenCode | Client::Grok) {
        return full(family, home);
    }
    let older = find(home, family).filter(|m| m.newest.is_some());
    match older.and_then(|m| number(m.release.as_deref()?)) {
        Some(number) => format!("{} {number}", family.name()),
        None => family.name().into(),
    }
}

/// `Opus 5.6`, or `Opus` while nobody knows the release.
pub(crate) fn full(family: Family, home: &Home) -> String {
    let model = find(home, family);
    if let Some(name) = model.and_then(|m| m.name.clone()) {
        return name;
    }
    let release = model.and_then(|m| m.release.as_deref());
    match release.and_then(number) {
        Some(number) => format!("{} {number}", family.name()),
        None => family.name().into(),
    }
}

/// Why a start gets something else than usual: another model while the default has no room, an
/// older release, or a lower level than the one that the person made its default.
pub(crate) fn less(pick: &Pick, home: &Home) -> Option<String> {
    if pick.unselected(home) || connections_only(&pick.choice(home), home) {
        return None;
    }
    if let Some((_, Some(offer))) = pick.instead(home) {
        return Some(format!("{}.", offer.why));
    }
    let choice = pick.choice(home);
    let Target::Model(family) = choice.target else {
        return None;
    };
    let model = find(home, family).filter(|m| m.room == Room::Ready)?;
    if let Some(newest) = model.newest.as_deref().and_then(number) {
        return Some(format!("No login with {newest} has room."));
    }
    if pick.ultra == Some(true) && !choice.ultra {
        return Some(match family.client() {
            Client::Claude | Client::Codex => "No login with room offers Ultra.".into(),
            Client::Antigravity | Client::Grok | Client::OpenCode => {
                format!("{} has no Ultra.", family.name())
            }
        });
    }
    if pick.effort == Some(Effort::Persistent) && choice.effort != pick.effort {
        return Some(match family.client() {
            Client::Codex => "No login with room offers persistent.".into(),
            _ => format!("{} has no persistent mode.", family.name()),
        });
    }
    // Only a level that the person saved for this model says that some login has it.
    let usual = choice::saved_level(&home.choices, family)?;
    let lower = pick.effort.is_none() && choice.effort.is_some_and(|level| level < usual);
    lower.then(|| format!("No login with room offers {}.", usual.name()))
}

/// OpenCode's models cost money for each start, except the one on this computer.
fn pays(family: Family) -> bool {
    family.client() == Client::OpenCode && family != Family::Local
}

/// A path as a person writes it. `me` is their own folder.
pub(crate) fn short(path: &str, me: Option<&str>) -> String {
    match me.and_then(|me| path.strip_prefix(me)) {
        Some("") => "~".into(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}

/// The end of a path in at most `width` cells, because its last folder says the most.
pub(crate) fn tail(path: &str, width: usize) -> String {
    tail_by(path, width, CellWidth::width)
}

fn tail_by(path: &str, width: usize, mut cells: impl FnMut(&str) -> usize) -> String {
    let mut end = path.len();
    let mut room = width;
    let mut suffix = None;
    // Count each folder with its slash. Only the whole path can use the ellipsis cell.
    let starts = path.rmatch_indices('/').map(|(at, _)| at);
    for at in starts.chain([0]) {
        let Some(left) = room.checked_sub(cells(&path[at..end])) else {
            break;
        };
        if at == 0 {
            return path.into();
        }
        if left > 0 && at + 1 < path.len() {
            suffix = Some(&path[at..]);
        }
        room = left;
        end = at;
    }
    match suffix {
        Some(end) => format!("…{end}"),
        None => cut(last(path), width),
    }
}

/// A hold and an empty login both give the model no room. When logins differ,
/// the board doesn't know which of them offer this model.
fn on_hold(target: Target, home: &Home) -> bool {
    let Target::Model(family) = target else {
        return false;
    };
    let mut logins = home
        .usage
        .logins
        .iter()
        .filter(|l| l.client == family.client())
        .peekable();
    logins.peek().is_some() && logins.all(|l| matches!(l.state, LoginState::OnHold { .. }))
}

/// The login that a start has to name, because no other one has the model and this one is
/// separate.
fn apart(target: Target, home: &Home) -> Option<&Login> {
    let Target::Model(family) = target else {
        return None;
    };
    let model = find(home, family).filter(|m| m.room == Room::NoLogin)?;
    let first = model.order.first()?;
    home.usage.logins.iter().find(|login| login.id == *first)
}

fn missing(target: Target, home: &Home) -> bool {
    matches!(target, Target::Model(f) if find(home, f).is_none())
}

/// Why something can't start, or when it comes back.
pub(crate) fn away(target: Target, home: &Home, cx: &Cx) -> Option<String> {
    match room(target, home) {
        Room::Ready => None,
        Room::UsedUp { .. } if on_hold(target, home) => Some("paused".into()),
        Room::UsedUp { until: Some(at) } => Some(back(at, cx.now, cx.utc_offset)),
        Room::UsedUp { until: None } => Some("no room".into()),
        Room::NoLogin if missing(target, home) => Some("unavailable".into()),
        Room::NoLogin if apart(target, home).is_some() => Some("separate".into()),
        Room::NoLogin => Some("signed out".into()),
    }
}

/// Why the login that the person chose can't start this model, as far as the screen knows. The
/// daemon looks again, also at a limit that only this model has.
fn refuses(login: &Login, target: Target, model: &str) -> Option<String> {
    let who = &login.name;
    let own_pool = match target {
        Target::Model(family) => crate::forecast::own_pool_room(login, family),
        Target::Mission | Target::Connection(_) => None,
    };
    Some(match login.state {
        LoginState::Ready | LoginState::Unknown => match own_pool {
            Some(false) => format!("{who} has no room for {model}."),
            _ => return None,
        },
        LoginState::SignedOut => format!("{who} is signed out."),
        LoginState::OnHold { .. } => format!("{who} is paused. Choose Resume in Usage."),
        LoginState::Parked => format!("{who} isn't the active login."),
        LoginState::Empty if own_pool == Some(true) => return None,
        LoginState::Empty | LoginState::Kept => format!("{who} has no room for {model}."),
    })
}

/// Why this choice can't start, if it can't. Vapor never picks another model by itself.
pub(crate) fn refusal(pick: &Pick, home: &Home, cx: &Cx) -> Option<String> {
    let choice = pick.choice(home);
    if blocked(home).is_some() {
        return Some(format!(
            "Check your connections with `{}`.",
            check_command(home)
        ));
    }
    if matches!(choice.target, Target::Connection(_)) && choice.login.is_some() {
        return selected(&choice, home)
            .is_none()
            .then(|| "Connection changed. Press Tab to choose again.".into());
    }
    if connections_only(&choice, home) || matches!(choice.target, Target::Connection(_)) {
        return Some("Press Tab to choose a connection.".into());
    }
    let target = choice.target;
    let name = Word::Target(target).text();
    if retired(&choice) || missing(target, home) {
        return Some(format!(
            "{name} is unavailable. Press Tab to choose a model."
        ));
    }
    if let Some(login) = pick.named(home) {
        return refuses(login, target, &name);
    }
    if pick.login.is_some() {
        return Some("That login is gone. Press Tab to choose a model.".into());
    }
    Some(match room(target, home) {
        Room::Ready => return None,
        Room::NoLogin => match apart(target, home) {
            Some(login) => {
                let login = usage::name(login, &home.usage.logins);
                format!("Only {login} offers {name}. Start it on that login's page.")
            }
            None => format!("No signed-in login offers {name}."),
        },
        Room::UsedUp { until } => {
            let paused = on_hold(target, home);
            let why = if paused {
                format!("Every login for {name} is paused.")
            } else {
                format!("No login has room for {name}.")
            };
            match until {
                Some(at) => format!("{why} It's {}.", back(at, cx.now, cx.utc_offset)),
                None if paused => format!("{why} Open a login in Usage and choose Resume."),
                None => why,
            }
        }
    })
}

/// A word to click, with the space on both sides that the highlight needs.
fn word(tone: Tone, text: &str, does: Word) -> Piece {
    Piece::tap(tone, format!(" {text} "), Hit::Pick(does).tap())
}

pub(crate) fn space(cells: usize) -> Option<Piece> {
    (cells > 0).then(|| Piece::new(Tone::Text, " ".repeat(cells)))
}

pub(crate) fn width(pieces: &[Piece]) -> usize {
    pieces.iter().map(Piece::width).sum()
}

/// The next place in a list, and from its end to its start.
pub(crate) fn around(at: usize, len: usize, forward: bool) -> usize {
    match (len, forward) {
        (0, _) => 0,
        (_, true) => (at + 1) % len,
        (_, false) => (at + len - 1) % len,
    }
}

/// On a phone, every row has a blank one under it for a thumb.
pub(crate) fn thumb(cx: &Cx) -> Option<Line> {
    cx.narrow().then(Line::blank)
}

/// What the chosen model has left, for the column beside the board: the logins that can run
/// it, in the order in which Vapor takes them, each with the curve of its week. With few rows,
/// the curves go first.
pub(crate) fn preview(pick: &Pick, home: &Home, cx: &Cx) -> Vec<Line> {
    let choice = pick.choice(home);
    let mut lines = Line::flow("", Tone::Title, &words(&choice), cx.width.into());
    let about = |text: &str| Line::flow("", Tone::Dim, text, cx.width.into()).into_iter();
    if let Some(reason) = blocked(home) {
        return about(reason).chain(about(check_command(home))).collect();
    }
    if pick.unselected(home) && !connections_only(&choice, home) {
        let notice = crate::defaults::notice(pick, home);
        let why = notice
            .as_deref()
            .unwrap_or("Choose where to send this draft. Your earlier choices changed.");
        return about(why).collect();
    }
    if let Some(c) = selected(&choice, home) {
        lines.extend(about(&format!("{} · {}", source(c), c.model)));
        if let Some(label) = default_label(home, c) {
            lines.extend(about(&format!(
                "{label} for {}.",
                Client::for_connection(c).name()
            )));
        } else if can_remember(&choice, home) {
            lines.extend(about(&format!(
                "Ctrl+S asks before saving this connection as your {} default. Your draft stays here.",
                Client::for_connection(c).name()
            )));
        }
        lines.extend(about(&format!("Payer label · {}", c.payer)));
        lines.extend(about("Only the provider or gateway can confirm billing."));
        lines.push(Line::blank());
        lines.extend(about(
            "Vapor keeps this session on one connection. It won't switch destinations or use this one as a fallback.",
        ));
        lines.extend(about(
            "You handle approvals. Vapor skips session summaries.",
        ));
    } else if needs_connection(&choice, home) {
        lines = about(if home.choices.connections.is_empty() {
            "That connection is gone. Choose a model or set up another connection."
        } else if choice.connection_id().is_some() {
            "The connection changed. Review the model and payer before choosing again."
        } else {
            "Choose one API or cloud connection for this session. Check its model and payer label first."
        }).collect();
    }
    if connections_only(&choice, home) || matches!(choice.target, Target::Connection(_)) {
        if let Some(id) = binding(&choice, home) {
            lines.push(Line::blank());
            lines.extend(about(&format!(
                "This folder requires {id}. To see where the binding comes from, run this command in the folder."
            )));
            lines.extend(about(CHECK_FOLDER));
        }
        return lines;
    }
    let Target::Model(family) = choice.target else {
        lines.extend(about(
            "A manager picks the models and keeps the work going.",
        ));
        return lines;
    };
    let model = find(home, family);
    let release = model.and_then(|m| m.release.as_deref());
    let release = release.map(|id| Piece::new(Tone::Dim, id));
    lines[0].right.extend(release);

    let all = &home.usage.logins;
    let order = model
        .iter()
        .flat_map(|m| m.order_for(choice.effort, choice.ultra));
    let login = |id: &String| all.iter().find(|login| login.id == *id);
    let logins: Vec<_> = match pick.shown(home) {
        None => Vec::new(),
        Some(Choice {
            login: Some(id), ..
        }) => login(&id).into_iter().collect(),
        Some(_) => order.filter_map(login).collect(),
    };
    let names: Vec<_> = logins.iter().map(|login| usage::name(login, all)).collect();
    let who = match (refusal(pick, home, cx), &names[..]) {
        (Some(why), _) => why,
        (None, _) if choice.searches_openrouter() => {
            "Press Enter to search. Choosing a model returns you to your draft.".into()
        }
        (None, []) if pays(family) => {
            "OpenRouter bills per request. Check prices before starting.".into()
        }
        (None, []) if family == Family::Local => "It runs here, so it has no limit.".into(),
        (None, []) => String::new(),
        (None, [only]) => format!("Uses {only}."),
        (None, [first, ..]) if switches_logins(home) == Some(false) => format!("Uses {first}."),
        (None, [first, then @ ..]) => format!("Uses {first} first, then {}.", then.join(", then ")),
    };
    lines.extend(about(&who));
    if !home.choices.connections.is_empty() && family.client() != Client::OpenCode {
        lines.extend(about(switching(home)));
        lines.extend(about(
            "Vapor never switches to a saved API or cloud connection at a limit.",
        ));
    }
    lines.extend(less(pick, home).iter().flat_map(|why| about(why)));

    let named = logins.iter().zip(&names);
    let rows = named.map(|(login, name)| login_rows(login, name, family, cx));
    let rows: Vec<_> = rows.collect();
    let used = lines.len() + rows.iter().map(|rows| rows.len() + 1).sum::<usize>();
    let free = usize::from(cx.rows).saturating_sub(used) / rows.len().max(1);
    // The days stand below a curve, and a blank row on each side of the login's other limits.
    let high = free.saturating_sub(3).min(8) as u16;
    for (login, mut rows) in logins.into_iter().zip(rows) {
        lines.push(Line::blank());
        if high >= 3 {
            let mut week = curve::week(login, high, cx);
            if rows.len() > 1 {
                week.push(Line::blank());
            }
            rows.splice(1..1, week);
            rows.push(Line::blank());
        }
        lines.extend(rows);
    }
    lines
}

/// The limits of a login that count for this model, the one for every model first.
fn limits(login: &Login, family: Family) -> impl Iterator<Item = &Window> {
    let counts = move |limit: &&Window| limit.only.is_none_or(|only| only == family);
    login.windows.iter().filter(counts)
}

/// A row for each limit. The login's name takes the place of the first one's.
fn login_rows(login: &Login, name: &str, family: Family, cx: &Cx) -> Vec<Line> {
    let dim = |text: String| Piece::new(Tone::Dim, text);
    let row = |limit: &Window| {
        let back = limit.resets.map(|at| when(at, cx.now, cx.utc_offset));
        let mut right = Vec::from_iter(back.map(|at| dim(format!("resets {at}   "))));
        right.push(Piece::new(Tone::Text, format!("{}%", limit.left)));
        Line::new("", vec![dim(limit.name.clone())]).right(right)
    };
    let mut rows: Vec<_> = limits(login, family).map(row).collect();
    if rows.is_empty() {
        rows.push(Line::default().right(vec![dim("not read yet".into())]));
    }
    let head = &mut rows[0];
    head.left = vec![Piece::new(Tone::Text, name)];
    let many = if login.sessions == 1 { "" } else { "s" };
    let sessions = dim(format!("   {} session{many}", login.sessions));
    let all = width(&head.left) + sessions.width() + 2 + width(&head.right);
    if login.sessions > 0 && all <= usize::from(cx.width) {
        head.left.push(sessions);
    }
    rows
}

// ---- The lists ----

/// The part of a list that shows: a phone's keyboard covers the rest.
pub(crate) fn shown(at: usize, len: usize, most: usize, cx: &Cx) -> std::ops::Range<usize> {
    let most = if cx.narrow() { 4 } else { most };
    let top = (at + 1).saturating_sub(most);
    top..len.min(top + most)
}

/// What a name stands for, from the most words to the fewest.
fn about(name: &Word, choice: &Choice, home: &Home, me: Option<&str>) -> Vec<String> {
    let model = |family: Family| {
        let mark = match find(home, family).map(Model::cost) {
            Some(Cost::PerRequest) => " $",
            Some(Cost::Local) => " local",
            _ => "",
        };
        let client = family.client().name();
        let full = full(family, home);
        if without_client(family.client(), &full).is_some() {
            vec![format!("{full}{mark}"), client.into()]
        } else {
            vec![format!("{client} · {full}{mark}"), client.into()]
        }
    };
    let both = |words: [&str; 2]| words.map(str::to_owned).to_vec();
    match (name, choice.target) {
        (Word::Folder(path), _) => vec![short(path, me)],
        (Word::Folders, _) => both(["lists your folders", "folders"]),
        (Word::File(_), _) => Vec::new(),
        (Word::Command(crate::names::Command::Model), _) if connections_only(choice, home) => {
            both(["choose a connection", "connections"])
        }
        (Word::Command(command), _) => both(command.about()),
        (Word::Effort(Effort::Ultra), _) => {
            both(["splits large tasks among agents", "splits large tasks"])
        }
        (Word::Effort(Effort::Persistent), _) => {
            both(["lets Codex spend longer on a turn", "longer Codex turns"])
        }
        (Word::Effort(_), _) => both(["effort", "effort"]),
        (_, Target::Model(family)) => model(family),
        (Word::Client(client), Target::Connection(_))
            if let Some(default) = crate::defaults::paid(home, *client) =>
        {
            vec![format!("Review {}", default.id), "Review connection".into()]
        }
        (_, Target::Connection(client)) => vec![client.name().into()],
        (_, Target::Mission) => both(["a manager picks the models", "a manager picks"]),
    }
}

/// A path with the letters that were typed. Its start gives way when there is no room.
fn path(file: &Found, tone: Tone, room: usize) -> Vec<Piece> {
    let shown = tail(&file.path, room.saturating_sub(1));
    let words = shown.trim_start_matches('…');
    let mut pieces = vec![Piece::new(tone, "@")];
    if !file.path.ends_with(words) {
        // Even the name of the file is too long.
        pieces.push(Piece::new(tone, shown));
        return pieces;
    }
    pieces.extend((words.len() < shown.len()).then(|| Piece::new(Tone::Dim, "…")));
    let gone = file.path.len() - words.len();
    let mut at = gone;
    let mut push = |tone, end: usize, at: &mut usize| {
        if end > *at {
            pieces.push(Piece::new(tone, &file.path[*at..end]));
            *at = end;
        }
    };
    for mark in file.marks.iter().filter(|mark| mark.start >= gone) {
        push(tone, mark.start, &mut at);
        push(Tone::Match, mark.end, &mut at);
    }
    push(tone, file.path.len(), &mut at);
    pieces
}

/// The names, files, or commands that fit what is typed, one in a row.
pub(crate) fn list(
    (names, at): &(Vec<Word>, Option<usize>),
    files: &[Found],
    pick: &Pick,
    home: &Home,
    cx: &Cx,
    me: Option<&str>,
) -> Vec<Line> {
    let commands = matches!(names.first(), Some(Word::Command(_)));
    let seen = shown(
        at.unwrap_or(0),
        names.len(),
        if commands { 8 } else { 6 },
        cx,
    );
    let width = usize::from(cx.width);
    let labels = names.iter().filter(|name| !matches!(name, Word::File(_)));
    let label = labels.map(|name| name.typed().width()).max().unwrap_or(0);
    let label = label.min(width / 3) + 2;

    let choices: Vec<_> = names[seen.clone()]
        .iter()
        .map(|name| match name {
            Word::Again(_) | Word::Client(_) | Word::Target(_) => {
                let mut pick = pick.clone();
                pick.take(name, home);
                pick.choice(home)
            }
            // A mission has no login, so nothing stands at the right of these.
            _ => pick.with(Target::Mission).choice(home),
        })
        .collect();
    let mut ends = ends::column(&choices, width / 3, home, cx).into_iter();
    let first_file = names.len() - files.len();

    let mut lines = Vec::new();
    for ((i, name), choice) in seen.map(|i| (i, &names[i])).zip(&choices) {
        let mut end = ends.next().unwrap_or_default();
        let on = *at == Some(i);
        let tap = Hit::Pick(name.clone()).tap();
        let tone = match away(choice.target, home, cx) {
            _ if on => Tone::Title,
            None => Tone::Text,
            Some(_) => Tone::Dim,
        };
        let left = if let Some(file) = i.checked_sub(first_file).and_then(|i| files.get(i)) {
            path(file, tone, width)
        } else {
            if let Word::Command(command) = name
                && let Some([word, sign]) = command.key()
            {
                end.push(Piece::new(Tone::Dim, ends::key(cx, word, sign)));
            }
            let text = cut(&name.typed(), width);
            let used = label.max(text.width() + 2);
            let mut left = vec![Piece::tap(tone, &*text, tap.clone())];
            left.extend(space(used - text.width()));
            let about = about(name, choice, home, me);
            let fitting = |end: &[Piece]| {
                let taken = used
                    + if end.is_empty() {
                        0
                    } else {
                        self::width(end) + 2
                    };
                let room = width.saturating_sub(taken);
                let words = about.iter().find(|words| words.width() <= room).cloned();
                // The end of a path says the most.
                let is_path = matches!(name, Word::Folder(_)) && room > 4;
                words.or_else(|| {
                    let path = about.last().filter(|_| is_path)?;
                    Some(tail(path, room))
                })
            };
            let mut words = fitting(&end);
            if words.is_none() && matches!(name, Word::Command(_)) {
                end.clear();
                words = fitting(&end);
            }
            let words = words.unwrap_or_default();
            left.push(Piece::new(Tone::Dim, words));
            left
        };
        lines.push(Line {
            tap: Some(Tap(tap)),
            marked: on,
            ..Line::new(format!("name {i}"), left).right(end)
        });
        lines.extend(thumb(cx));
    }
    lines
}

/// The list of folders, with a field to find one or to type another.
#[derive(Debug, Clone)]
pub(crate) struct Folders {
    field: Field,
    at: usize,
    /// Only this Tab can still add letters. Editing or closing the field drops it.
    pending: Option<Arc<OnceLock<String>>>,
}

impl Folders {
    pub(crate) fn open() -> Self {
        Self {
            field: Field::one_line(),
            at: 0,
            pending: None,
        }
    }

    pub(crate) fn field(&mut self) -> &mut Field {
        &mut self.field
    }

    fn path(typed: &str, me: Option<&str>) -> Option<String> {
        match (typed.strip_prefix('~'), me) {
            (Some(rest), Some(me)) if rest.is_empty() || rest.starts_with('/') => {
                Some(format!("{me}{rest}"))
            }
            _ => typed.starts_with('/').then(|| typed.to_owned()),
        }
    }

    /// Tab on a search or on another highlighted row still picks that folder.
    pub(crate) fn complete(
        &mut self,
        me: Option<&str>,
        reader: Option<&mut crate::run::FolderReader>,
    ) -> bool {
        let typed = self.field.text();
        let Some(path) = Self::path(typed, me).filter(|_| self.at == 0) else {
            return false;
        };
        if self.field.at() != typed.len() || self.pending.is_some() {
            return true;
        }
        let home = typed == "~";
        // What is selected stays, and the rest goes behind it.
        self.field.let_go();
        if home {
            self.field.insert("/");
        } else if let Some(reader) = reader {
            self.pending = Some(reader.lookup(path));
        }
        true
    }

    pub(crate) fn completed(&mut self) {
        if let Some(rest) = self.pending.as_ref().and_then(|p| p.get()) {
            self.field.move_to_end();
            self.field.insert(rest);
            self.pending = None;
        }
    }

    /// The path that was typed, if it is one, and then the folders that have these letters.
    fn matches(&self, home: &Home, me: Option<&str>) -> Vec<String> {
        let typed = self.field.text().trim();
        let path = Self::path(typed, me).map(|p| match p.trim_end_matches('/') {
            "" => "/".to_owned(),
            p => p.to_owned(),
        });
        let letters = typed.to_lowercase();
        let known = home.choices.folders.iter().filter(|p| {
            short(p, me).to_lowercase().contains(&letters) && path.as_ref() != Some(*p)
        });
        path.clone().into_iter().chain(known.cloned()).collect()
    }

    /// No folder has these letters, so Enter has nothing to take.
    pub(crate) fn finds_none(&self, home: &Home, me: Option<&str>) -> bool {
        self.matches(home, me).is_empty()
    }

    pub(crate) fn chosen(&self, home: &Home, me: Option<&str>) -> Option<String> {
        // Enter arriving with Tab must not choose the unfinished path.
        if self.pending.is_some() {
            return None;
        }
        self.matches(home, me).into_iter().nth(self.at)
    }

    pub(crate) fn paste(&mut self, text: &str) {
        self.pending = None;
        self.field.paste(text);
        self.at = 0;
    }

    pub(crate) fn key(&mut self, key: Key, home: &Home, cx: &Cx, me: Option<&str>) {
        self.pending = None;
        let len = self.matches(home, me).len();
        match key.code {
            Code::Up | Code::Down => self.at = around(self.at, len, key.code == Code::Down),
            _ if self.field.key(key, cx) == Typed::Changed => self.at = 0,
            _ => {}
        }
    }

    pub(crate) fn tap(&mut self, tap: &Tap, cell: u16, cx: &Cx) -> bool {
        let ours = self.field.tap_in("folder", tap, cell, cx);
        if ours {
            self.pending = None;
        }
        ours
    }

    pub(crate) fn focus_input(&mut self, cx: &Cx) {
        self.pending = None;
        self.field.tap_beside(&Cx { rows: 1, ..*cx });
    }

    pub(crate) fn field_lines(&self, cx: &Cx) -> Vec<Line> {
        self.field.lines_in("folder", "Find or type a folder", cx)
    }

    pub(crate) fn lines(&self, home: &Home, cx: &Cx, me: Option<&str>) -> Vec<Line> {
        let mut lines = self.field_lines(cx);
        let all = self.matches(home, me);
        for i in shown(self.at, all.len(), 6, cx) {
            let tone = if i == self.at { Tone::On } else { Tone::Text };
            let text = tail(&short(&all[i], me), cx.width.into());
            let name = Word::Folder(all[i].clone());
            lines.push(Line {
                tap: Some(Tap(Hit::Pick(name.clone()).tap())),
                ..Line::new(format!("folder {i}"), vec![word(tone, &text, name)])
            });
            lines.extend(thumb(cx));
        }
        lines
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chooser::Chooser;
    use crate::ends;

    pub(crate) const CX: Cx = Cx {
        width: 75,
        rows: 10,
        focused: true,
        now: crate::sample::NOW,
        utc_offset: 0,
        pictures: false,
        room: None,
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
    };

    #[test]
    fn a_release_has_the_number_that_people_say() {
        let said = |id| number(id).unwrap_or_default();
        assert_eq!(said("claude-opus-5-6"), "5.6");
        assert_eq!(said("claude-opus-6-20261224"), "6");
        assert_eq!(said("gpt-6.3.1-astra"), "6.3.1");
        assert_eq!(said("gemini-helium"), "");
        assert_eq!(said("grok-5-beta"), "5 Beta");
        assert_eq!(said("grok-4.7"), "4.7");
        assert_eq!(full(Family::Grok, &crate::sample::grok()), "Grok 5 Beta");
    }

    /// The day of the drawings, with room for every model.
    pub(crate) fn sample() -> Home {
        let mut home = crate::sample::quiet();
        home.choices.folders = vec!["/Users/me/src/api".into(), "/Users/me/src/site".into()];
        for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
            model.room = Room::Ready;
        }
        let logins = &mut home.usage.logins;
        logins.retain(|l| ["Claude A", "Codex A"].contains(&&*l.name));
        for login in logins {
            login.windows[0].left = if login.client == Client::Claude {
                62
            } else {
                18
            };
        }
        let left: Vec<_> = home.usage.logins.iter().map(|l| l.id.clone()).collect();
        for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
            model.order.retain(|id| left.contains(id));
        }
        home
    }

    /// Every login of the busy day, in the order that the daemon would take them.
    pub(crate) fn all_logins(home: &mut Home) {
        home.usage.logins = crate::sample::busy().usage.logins;
        let models = |home: Home| home.models.into_iter().flat_map(|row| row.models);
        let mut all = models(crate::sample::quiet());
        for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
            model.order = all.next().unwrap().order;
        }
    }

    fn model(family: Family, effort: Effort) -> Choice {
        Choice {
            openrouter_model: None,
            target: Target::Model(family),
            effort: Some(effort),
            ultra: false,
            folder: None,
            login: None,
        }
    }

    // [prompt.choice] The ID in an old draft must remain readable without becoming a start.
    #[test]
    fn deepseek_flash_cannot_be_picked_again_from_history() {
        let mut home = sample();
        let old = Choice {
            target: Target::Model(Family::OpenRouter),
            openrouter_model: Some(
                "deepseek/deepseek-v4.1-flash-1214"
                    .to_owned()
                    .try_into()
                    .unwrap(),
            ),
            ..Home::empty().choices.default
        };
        home.choices.recent = vec![old.clone(), model(Family::DeepSeek, Effort::High)];
        assert!(recent(&home).is_empty());
        let draft = Pick::of(&old);
        assert!(refusal(&draft, &home, &CX).is_some());
        assert_eq!(draft.choice(&home).openrouter_model, old.openrouter_model);
    }

    #[test]
    fn earlier_choices_leave_out_the_default_and_what_nobody_offers() {
        let mut home = sample();
        home.choices.recent = vec![
            model(Family::Opus, Effort::Max),
            model(Family::Local, Effort::High),
            model(Family::Sol, Effort::Ultra),
            // An earlier Vapor called the switch a level. Sol ran at max with it.
            model(Family::Sol, Effort::Max),
            model(Family::Astra, Effort::Low),
            Choice {
                openrouter_model: None,
                target: Target::Mission,
                effort: None,
                ultra: false,
                folder: None,
                login: None,
            },
            model(Family::Terra, Effort::Low),
        ];
        let names = |home: &Home| recent(home).iter().map(words).collect::<Vec<_>>();
        assert_eq!(names(&home), ["Sol max", "Astra low", "Mission"]);
        // Another default lets the old one in.
        choice::make_default(&mut home.choices, &model(Family::Sol, Effort::Max));
        assert_eq!(names(&home), ["Opus max", "Astra low", "Mission"]);
    }

    #[test]
    fn a_chosen_login_counts_while_vapor_has_it_and_it_runs_the_model() {
        let mut home = sample();
        let id = |home: &Home, client: Client| {
            let login = home.usage.logins.iter().find(|l| l.client == client);
            login.unwrap().id.clone()
        };
        let (claude, codex) = (id(&home, Client::Claude), id(&home, Client::Codex));
        let on = |login: &str| Pick {
            login: Some(login.into()),
            ..Pick::default()
        };
        let pick = on(&claude);
        assert_eq!(pick.choice(&home).login, Some(claude.clone()));
        assert!(!pick.differs(&home), "a login never becomes the default");
        assert_eq!(Pick::after(&pick.choice(&home)).login, None);
        assert_eq!(on(&codex).choice(&home).login, None, "it can't run Opus");
        let mission = Pick {
            target: Some(Target::Mission),
            ..pick.clone()
        };
        assert_eq!(mission.choice(&home).login, None);

        // Enter starts it only on this login. Another one with room doesn't help.
        let mut full = home.clone();
        let login = full.usage.logins.iter_mut().find(|l| l.id == claude);
        login.unwrap().state = LoginState::Empty;
        assert_eq!(refusal(&Pick::default(), &full, &CX), None);
        assert_eq!(
            refusal(&pick, &full, &CX).as_deref(),
            Some("Claude A has no room for Opus.")
        );

        home.choices.recent = vec![pick.choice(&home)];
        let again = recent(&home);
        assert_eq!(
            again.len(),
            1,
            "the default without the login is another one"
        );
        let mut taken = Pick::default();
        taken.take(&Word::Again(again[0].clone()), &home);
        assert_eq!(taken.choice(&home).login, Some(claude.clone()));
        home.usage.logins.retain(|login| login.id != claude);
        assert!(recent(&home).is_empty(), "the login is gone");
        assert_eq!(pick.choice(&home).login, None);
    }

    #[test]
    fn a_model_that_only_a_separate_login_has_names_that_login() {
        let mut home = sample();
        let claude = &mut home.models[0].models;
        let opus = claude.iter_mut().find(|m| m.family == Family::Opus);
        let opus = opus.unwrap();
        (opus.room, opus.order) = (Room::NoLogin, vec!["claude-a".into()]);
        let target = Target::Model(Family::Opus);
        let mut pick = Pick::default().with(target);
        assert_eq!(away(target, &home, &CX).as_deref(), Some("separate"));
        let why = "Only Claude A offers Opus. Start it on that login's page.";
        assert_eq!(refusal(&pick, &home, &CX).as_deref(), Some(why));
        let shown = |pick: &Pick| {
            let lines = preview(pick, &home, &CX);
            lines.iter().map(Line::text).collect::<Vec<_>>().join("\n")
        };
        assert!(shown(&pick).contains(why), "{}", shown(&pick));

        pick.login = Some("claude-a".into());
        assert_eq!(refusal(&pick, &home, &CX), None);
        assert!(shown(&pick).contains("Uses Claude A."), "{}", shown(&pick));
    }

    #[test]
    fn the_logins_beside_the_models_are_those_that_a_start_can_use() {
        let mut home = sample();
        all_logins(&mut home);
        let claude = home
            .usage
            .logins
            .iter()
            .filter(|l| l.client == Client::Claude);
        let ids: Vec<_> = claude.map(|login| login.id.clone()).collect();
        assert!(ids.len() > 1);
        let last = ids.last().unwrap();
        let pick = Pick {
            login: Some(last.clone()),
            ..Pick::default()
        };
        let login = home
            .usage
            .logins
            .iter_mut()
            .find(|l| l.id == *last)
            .unwrap();
        login.state = LoginState::Ready;
        let name = usage::name(pick.named(&home).unwrap(), &home.usage.logins);
        let lines = preview(&pick, &home, &CX);
        let text: Vec<_> = lines.iter().map(Line::text).collect();
        assert!(text.contains(&format!("Uses {name}.")), "{text:?}");
    }

    #[test]
    fn a_changing_model_list_keeps_the_request_and_explains_the_fallback() {
        let mut home = sample();
        let mut pick = Pick::default();
        pick.take(&Word::Client(Client::Codex), &home);
        let offers = |home: &mut Home, levels: &[Effort]| {
            let model = home
                .models
                .iter_mut()
                .flat_map(|r| &mut r.models)
                .find(|m| m.family == Family::Astra)
                .unwrap();
            model.efforts = levels.to_vec();
        };
        offers(&mut home, &[Effort::Max, Effort::Persistent, Effort::Ultra]);
        assert_eq!(words(&pick.choice(&home)), "Astra persistent");
        pick.raise(&home);
        assert_eq!(words(&pick.choice(&home)), "Astra max Ultra");
        pick.take(&Word::Effort(Effort::Persistent), &home);
        offers(&mut home, &[Effort::Medium, Effort::High]);
        assert_eq!(words(&pick.choice(&home)), "Astra high");
        assert_eq!(
            less(&pick, &home).as_deref(),
            Some("No login with room offers persistent.")
        );
        offers(&mut home, &Effort::ALL);
        assert_eq!(words(&pick.choice(&home)), "Astra persistent");
        assert_eq!(less(&pick, &home), None);
    }

    #[test]
    fn a_client_picks_its_own_model_or_the_first_one_it_has() {
        let mut home = sample();
        let pick = |home: &Home, client| {
            let mut pick = Pick::default();
            pick.take(&Word::Client(client), home);
            words(&pick.choice(home))
        };
        assert_eq!(pick(&home, Client::Antigravity), "Neon xhigh");
        assert_eq!(pick(&home, Client::OpenCode), "Mistral");
        choice::make_default(&mut home.choices, &model(Family::Carbon, Effort::Low));
        assert_eq!(pick(&home, Client::Antigravity), "Carbon low");
        // Only a local model is set up.
        home.models[3].models.truncate(1);
        home.models[3].models[0].family = Family::Local;
        assert_eq!(pick(&home, Client::OpenCode), "Local");
    }

    /// Claude has one login with room left, and the person put it on hold.
    pub(crate) fn hold_claude(home: &mut Home, until: Option<u64>) {
        let logins = &mut home.usage.logins;
        let login = logins
            .iter_mut()
            .find(|l| l.client == Client::Claude)
            .unwrap();
        login.state = LoginState::OnHold {
            until,
            reason: String::new(),
        };
        for model in &mut home.models[0].models {
            model.room = Room::UsedUp { until };
            model.order.clear();
        }
    }

    #[test]
    fn a_timed_hold_explains_the_wait_only_if_every_login_is_held() {
        let mut home = sample();
        hold_claude(&mut home, Some(CX.now + 3_600));
        let pick = Pick::default();
        let opus = pick.choice(&home).target;
        assert_eq!(away(opus, &home, &CX).as_deref(), Some("paused"));
        assert_eq!(
            refusal(&pick, &home, &CX).as_deref(),
            Some("Every login for Opus is paused. It's back at 4:20pm.")
        );

        let empty = |l: &Login| l.client == Client::Claude && l.state == LoginState::Empty;
        let other = crate::sample::quiet()
            .usage
            .logins
            .into_iter()
            .find(empty)
            .unwrap();
        home.usage.logins.push(other);
        assert_eq!(away(opus, &home, &CX).as_deref(), Some("back at 4:20pm"));
    }

    #[test]
    fn a_path_keeps_its_end() {
        let me = Some("/Users/me");
        assert_eq!(short("/Users/me", me), "~");
        assert_eq!(short("/Users/me/src/api", me), "~/src/api");
        assert_eq!(short("/Users/mean", me), "/Users/mean");
        assert_eq!(
            tail("~/src/vapor/lanes/prompt", 24),
            "~/src/vapor/lanes/prompt"
        );
        assert_eq!(tail("~/src/vapor/lanes/prompt", 20), "…/vapor/lanes/prompt");
        assert_eq!(tail("~/src/vapor/lanes/prompt", 15), "…/lanes/prompt");
        assert_eq!(tail("~/src/vapor/lanes/prompt", 5), "prom…");
        assert_eq!(tail("~/src/api", 0), "");
        assert_eq!(tail("/src/鍵/e\u{301}", 6), "…/鍵/e\u{301}");
        assert_eq!(tail("/src/api/", 3), "api");
    }

    #[test]
    fn a_long_path_measures_each_folder_at_most_once() {
        let path = "/a".repeat(50_000);
        let mut scanned = 0;
        let shown = tail_by(&path, 75, |part| {
            scanned += part.len();
            // One more folder than the 37 that fit is enough to stop.
            assert!(scanned <= 76);
            part.width()
        });
        assert_eq!(shown, format!("…{}", "/a".repeat(37)));

        let mut folders = Folders::open();
        folders.paste(&path);
        let home = sample();
        for width in [40, 60, 80] {
            let lines = folders.lines(&home, &Cx { width, ..CX }, None);
            let row = lines.iter().find(|line| line.key == "folder 0").unwrap();
            let end = "/a".repeat(usize::from(width / 2 - 1));
            assert_eq!(row.text().trim(), format!("…{end}"));
        }
        assert_eq!(folders.chosen(&home, None).as_deref(), Some(path.as_str()));
    }

    /// Every width has room for a local model on OpenCode's row.
    #[test]
    fn every_word_fits_on_a_pane_of_any_width() {
        let mut home = sample();
        let mut local = home.models[3].models[0].clone();
        local.family = Family::Local;
        home.models[3].models.push(local);
        home.choices
            .folders
            .insert(0, format!("/src/{}", "long-".repeat(9)));
        for wide in 30..=120 {
            let cx = Cx { width: wide, ..CX };
            for row in &home.models {
                for model in &row.models {
                    let pick = Pick {
                        target: Some(Target::Model(model.family)),
                        ..Pick::default()
                    };
                    let list = Chooser::open(&pick, &home);
                    let mut lines = list.lines(&pick, &home, &cx);
                    let keys = ends::of_prompt(&cx, true);
                    lines.push(ends::place(&pick, &home, &cx, &keys, true, None));
                    // The loop may cut what the list says about a mission.
                    for line in lines.iter().filter(|l| l.key != "Mission") {
                        let used = usize::from(line.indent) + width(&line.left);
                        let gap = if line.right.is_empty() { 0 } else { 2 };
                        let all = used + gap + width(&line.right);
                        // The spaces of the first and the last word hang over the edges.
                        assert!(all <= usize::from(wide) + 2, "{wide}: {}", line.text());
                    }
                    let name = |l: &Line| l.text().contains(model.family.name());
                    assert!(lines.iter().any(name), "{wide}");
                }
            }
        }
    }
}
