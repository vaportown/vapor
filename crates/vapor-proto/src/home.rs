// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor's one screen shows, and what a person can ask it to do.
//!
//! `GET /v1/home/feed?format=20` answers with one JSON object per line: [`HomeEvent::All`]
//! first, then a [`HomeEvent::Change`] whenever something changes. A quiet feed sends
//! nothing. `POST /v1/home/act` takes one [`HomeRequest`] and answers with a [`HomeReply`].
//! Only the person's own token may use either route. A session never can.
//!
//! A screen may stay open while Vapor updates. When [`FORMAT`] differs, the daemon answers
//! 426 and the screen restarts itself, so no type here needs to accept unknown values.

use crate::ProviderKind;
use crate::connection::Selection;
use crate::session_input::{Availability, InputKey, Receipt, SendInput};
use crate::settings::{LocalChoice, Quality, Setting, Settings};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod replies;

/// [queue.show-all] Bound both wire images and decoded buffers, per picture.
pub const DECISION_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const DECISION_IMAGE_PIXELS: u32 = 2 * 1024 * 1024;
pub const DECISION_IMAGE_SIDE: u32 = 4096;
/// [queue.person-answers] Maximum length in Unicode scalar values of a request for evidence.
pub const DECISION_INFO_CHARS: usize = 4000;

/// Raise this for an incompatible feed and in each release that changes the screen.
/// Older screens rely on a 426 response to start the installed program.
pub const FORMAT: u32 = 20;

/// [queue.first] Minimum age of a request and of the last local input.
pub const IDLE_MS: u64 = 6_000;
pub const FEED: &str = "/v1/home/feed";
pub const ACT: &str = "/v1/home/act";
/// An answer control that requests the active draft without sending it.
pub const EDIT_DRAFT: &str = "edit-draft";
/// The only control available on a collapsed Codex queue. The wrapper
/// checks the same offer again before it can open the editor.
pub const REVEAL_QUESTION: &str = "reveal";
const QUEUED: &str = "question-queued-";
const MENU: &str = "question-menu-";
/// A request may name the process that sends it, so that the daemon needn't search all of
/// them. It is a hint: the daemon checks that this process holds the connection.
pub const PROCESS: &str = "x-vapor-process";

/// Unix time in seconds.
pub type Secs = u64;

fn is_false(value: &bool) -> bool {
    !*value
}

// ---- What can be chosen ----

/// A client that runs an agent, in the order the board lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Client {
    Claude,
    Codex,
    Antigravity,
    Grok,
    OpenCode,
}

impl Client {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Antigravity,
        Self::Grok,
        Self::OpenCode,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Grok => "Grok",
            Self::OpenCode => "OpenCode",
        }
    }

    /// Full product name in setup and settings. Narrow labels use name().
    pub const fn product_name(self) -> &'static str {
        match self.provider() {
            Some(client) => client.product_name(),
            None => self.name(),
        }
    }

    pub fn for_connection(selection: &Selection) -> Self {
        Self::subscription(selection.source.provider())
    }

    /// The login choices in setup and Home, in display order. [usage.actions]
    pub fn subscriptions() -> impl Iterator<Item = (Self, ProviderKind)> {
        Self::ALL
            .into_iter()
            .filter_map(|client| Some((client, client.provider()?)))
    }

    pub const fn subscription(provider: ProviderKind) -> Self {
        match provider {
            crate::ProviderKind::Claude => Self::Claude,
            crate::ProviderKind::Codex => Self::Codex,
            crate::ProviderKind::Antigravity => Self::Antigravity,
            crate::ProviderKind::Grok => Self::Grok,
        }
    }

    pub const fn provider(self) -> Option<ProviderKind> {
        match self {
            Self::Claude => Some(ProviderKind::Claude),
            Self::Codex => Some(ProviderKind::Codex),
            Self::Antigravity => Some(ProviderKind::Antigravity),
            Self::Grok => Some(ProviderKind::Grok),
            Self::OpenCode => None,
        }
    }
}

/// [prompt.default] [limit.other-client] Every subscription client appears
/// once. A paid connection or an OpenCode model cannot occupy a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<ProviderKind>")]
pub struct SubscriptionOrder([ProviderKind; ProviderKind::ALL.len()]);

impl SubscriptionOrder {
    pub fn clients(self) -> [Client; ProviderKind::ALL.len()] {
        self.0.map(Client::subscription)
    }

    pub fn position(self, client: ProviderKind) -> usize {
        self.0
            .iter()
            .position(|&p| p == client)
            .expect("every subscription has a position")
    }

    /// One move preserves every other preference. Repeated moves can reach any
    /// order without listing a factorial number of choices in Settings.
    pub fn prefer(mut self, client: ProviderKind) -> Self {
        let at = self.position(client);
        self.0[..=at].rotate_right(1);
        self
    }
}

impl Default for SubscriptionOrder {
    fn default() -> Self {
        Self(ProviderKind::ALL)
    }
}

impl TryFrom<Vec<ProviderKind>> for SubscriptionOrder {
    type Error = &'static str;

    fn try_from(mut providers: Vec<ProviderKind>) -> Result<Self, Self::Error> {
        // Saved orders start with the original three subscriptions. Append
        // later clients in release order, then reject any gaps or duplicates.
        if (3..ProviderKind::ALL.len()).contains(&providers.len()) {
            providers.extend_from_slice(&ProviderKind::ALL[providers.len()..]);
        }
        if providers.len() != ProviderKind::ALL.len()
            || !ProviderKind::ALL.iter().all(|p| providers.contains(p))
        {
            return Err("List each subscription client once.");
        }
        Ok(Self(providers.try_into().expect("length checked")))
    }
}

/// A line of models. Vapor points each one at its newest release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Fable,
    Opus,
    Sonnet,
    Astra,
    Sol,
    Terra,
    Carbon,
    Neon,
    Helium,
    AntigravityOpus,
    AntigravitySonnet,
    Grok,
    Kimi,
    DeepSeek,
    Glm,
    Mistral,
    /// Search OpenRouter or run the model picked there.
    OpenRouter,
    /// A model that runs on this machine through OpenCode.
    Local,
}

impl Family {
    pub const ALL: [Self; 18] = [
        Self::Fable,
        Self::Opus,
        Self::Sonnet,
        Self::Astra,
        Self::Sol,
        Self::Terra,
        Self::Carbon,
        Self::Neon,
        Self::Helium,
        Self::AntigravityOpus,
        Self::AntigravitySonnet,
        Self::Grok,
        Self::Kimi,
        Self::DeepSeek,
        Self::Glm,
        Self::Mistral,
        Self::OpenRouter,
        Self::Local,
    ];

    pub const fn client(self) -> Client {
        match self {
            Self::Fable | Self::Opus | Self::Sonnet => Client::Claude,
            Self::Grok => Client::Grok,
            Self::Astra | Self::Sol | Self::Terra => Client::Codex,
            Self::Carbon
            | Self::Neon
            | Self::Helium
            | Self::AntigravityOpus
            | Self::AntigravitySonnet => Client::Antigravity,
            Self::Kimi
            | Self::DeepSeek
            | Self::Glm
            | Self::Mistral
            | Self::OpenRouter
            | Self::Local => Client::OpenCode,
        }
    }

    /// Whether this family uses Antigravity's separate third-party (`3p`) quota pool.
    pub const fn is_antigravity_third_party(self) -> bool {
        matches!(self, Self::AntigravityOpus | Self::AntigravitySonnet)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Fable => "Fable",
            Self::Opus => "Opus",
            Self::Sonnet => "Sonnet",
            Self::Astra => "Astra",
            Self::Sol => "Sol",
            Self::Terra => "Terra",
            Self::Carbon => "Carbon",
            Self::Neon => "Neon",
            Self::Helium => "Helium",
            Self::AntigravityOpus => "Claude Opus",
            Self::AntigravitySonnet => "Claude Sonnet",
            Self::Grok => "Grok",
            Self::Kimi => "Kimi",
            Self::DeepSeek => "DeepSeek",
            Self::Glm => "GLM",
            Self::Mistral => "Mistral",
            Self::OpenRouter => "OpenRouter",
            Self::Local => "Local",
        }
    }
}

/// How long a model thinks, from least to most. No model offers every level.
///
/// `Persistent` and `Ultra` are no steps, although Codex keeps them in the same place: the first
/// leaves a turn open, and the second lets the agent split its work among others. Nothing that
/// raises, lowers, or compares levels may land on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Persistent,
    Max,
    Ultra,
}

impl Effort {
    pub const ALL: [Self; 7] = [
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Persistent,
        Self::Max,
        Self::Ultra,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Persistent => "persistent",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }

    pub const fn is_step(self) -> bool {
        !matches!(self, Self::Persistent | Self::Ultra)
    }
}

/// What a prompt starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// A session with this model.
    Model(Family),
    /// The connection supplies the exact model. Older daemons reject this target.
    Connection(Client),
    /// A mission. Its manager chooses the models.
    Mission,
}

/// The ID in a search result. The OpenCode pane checks availability and price again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct OpenRouterModel(Box<str>);

impl OpenRouterModel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for OpenRouterModel {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !valid_openrouter_model(&id) {
            return Err("Choose an OpenRouter model by organization/model.");
        }
        Ok(Self(id.into_boxed_str()))
    }
}

/// Compares the terms shown on this computer with a fresh quote. This is
/// neither a credential nor proof that the person pressed Enter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRouterReview {
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback: bool,
    pub model: OpenRouterModel,
    /// The login shell in Rex may have different defaults from Home.
    pub permissions: crate::session_approval::PermissionMode,
    pub continue_turns: bool,
    pub terms: [u8; 32],
}

pub fn valid_openrouter_model(id: &str) -> bool {
    let id = id.strip_suffix(":free").unwrap_or(id);
    id.len() <= 160
        && id.split_once('/').is_some_and(|(org, name)| {
            !matches!(org, "openrouter" | "vapor")
                && [org, name].iter().all(|s| {
                    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                })
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Choice {
    pub target: Target,
    /// Only for an OpenRouter result. Older requests chose the model in the session pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter_model: Option<OpenRouterModel>,
    /// Absent when the model sets its own effort, and for a mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The agent splits large tasks among others without being asked. Only for this session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ultra: bool,
    /// An absolute path, required for a connection. Otherwise absent means the folder used last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The login to start on or, for a connection, its required ID and revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
}

impl Choice {
    pub fn on_connection(selection: &Selection) -> Self {
        Self {
            target: Target::Connection(Client::for_connection(selection)),
            login: Some(selection.token()),
            effort: None,
            ultra: false,
            openrouter_model: None,
            folder: None,
        }
    }

    /// The name alone is for display or lookup. Always compare the revision before use.
    pub fn connection_id(&self) -> Option<&str> {
        let Target::Connection(_) = self.target else {
            return None;
        };
        let token = self.login.as_deref()?.strip_prefix("connection/")?;
        let (id, revision) = token.split_once('/')?;
        (!id.is_empty() && !revision.is_empty()).then_some(id)
    }

    pub fn searches_openrouter(&self) -> bool {
        self.target == Target::Model(Family::OpenRouter) && self.openrouter_model.is_none()
    }
}

/// Whether some login can run a model now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Room {
    Ready,
    /// Every login that offers it is empty. The first one returns at this time.
    UsedUp {
        until: Option<Secs>,
    },
    /// No signed-in login offers it.
    NoLogin,
}

/// How the person pays for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cost {
    Included,
    PerRequest,
    Local,
}

impl Cost {
    pub const fn for_family(family: Family) -> Self {
        match (family, family.client()) {
            (Family::Local, _) => Self::Local,
            (_, Client::OpenCode) => Self::PerRequest,
            _ => Self::Included,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub family: Family,
    /// The name to show, such as `Opus 5.6`. Older daemons send neither name nor cost.
    #[serde(
        default,
        deserialize_with = "decode_model_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
    /// The exact release that the family points to, such as `claude-opus-5-6`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// The model's newest release, when only logins without room offer that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<String>,
    /// The logins that can run it, in the order in which Vapor would take them. Beside
    /// [`Room::NoLogin`], the separate ones that have it, and a start has to name one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    /// Only the levels that would change the order above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_effort: Vec<(Effort, Vec<String>)>,
    /// The levels it offers, from least to most. Empty when the model sets its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<Effort>,
    pub room: Room,
}

fn decode_model_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(Model::plain_name))
}

impl Model {
    /// Keep the release ID separate. If a label contains instructions for the terminal
    /// or markup, use the family instead of guessing which part was the name.
    pub fn plain_name(mut name: String) -> Option<String> {
        const LIMIT: usize = 40;
        let mut used = 0;
        let mut end = 0;
        for (at, c) in name.char_indices() {
            if !c.is_alphanumeric() && !" .-:/…".contains(c) {
                return None;
            }
            // Catalog IDs are ASCII. Reserve two cells for other letters on a newer feed.
            used += if c.is_ascii() || c == '…' { 1 } else { 2 };
            if used > LIMIT {
                name.truncate(end);
                name.push('…');
                break;
            }
            if used < LIMIT {
                end = at + c.len_utf8();
            }
        }
        name.chars().any(char::is_alphanumeric).then_some(name)
    }

    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_else(|| self.family.name())
    }

    pub fn cost(&self) -> Cost {
        self.cost.unwrap_or_else(|| Cost::for_family(self.family))
    }

    /// The logins that would take a start at this level, the first one first.
    pub fn order_for(&self, effort: Option<Effort>, ultra: bool) -> &[String] {
        let at = |wanted: Effort| self.by_effort.iter().find(|(level, _)| *level == wanted);
        let ultra = ultra.then(|| at(Effort::Ultra)).flatten();
        let found = ultra.or_else(|| effort.and_then(at));
        found.map_or(&self.order, |(_, ids)| ids)
    }
}

/// One row of the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRow {
    pub client: Client,
    pub models: Vec<Model>,
}

/// The checkout the wrapper must verify before handing over a fresh prompt.
pub const PROJECT_IDENTITY: &str = "vapor.project_identity";

/// A trusted main checkout on this computer. The daemon checks both fields again at Enter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMatch {
    pub folder: String,
    pub identity: String,
}

/// [limit.other-client] An amount to review, never permission to spend.
pub const SUGGESTED_WEEKLY_USD: &str = "10";

/// Only the local person sees these settings. Never send the connection
/// identifier, account balance, or usage history to a picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaidFallback {
    pub enabled: bool,
    pub weekly: Option<String>,
    pub revision: [u8; 32],
}

impl PaidFallback {
    /// [limit.other-client] Prices in USD per million tokens. The screen,
    /// stored consent, and request check must use the same ceilings.
    pub const MAX_INPUT: &str = "1";
    pub const MAX_OUTPUT: &str = "3";
    pub const MODEL: &str = "Mistral 5 Flash";
}

/// The person's saved subscription choices, independent of the current offer.
/// [prompt.default] A diagnostic never contains text from the configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Personal {
    pub home: Option<Client>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<SubscriptionOrder>,
    pub models: Vec<Family>,
    pub efforts: Vec<(Family, Effort)>,
    pub ultra: Vec<Family>,
    pub quality: Option<Quality>,
    pub revision: String,
    pub problems: BTreeMap<Client, String>,
    pub error: Option<String>,
}

impl Personal {
    /// Older settings name one client. Keep it first and use the usual
    /// order for the rest.
    pub fn subscription_order(&self) -> SubscriptionOrder {
        self.order
            .or_else(|| Some(SubscriptionOrder::default().prefer(self.home?.provider()?)))
            .unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DefaultEdit {
    PaidFallback {
        seen: PaidFallback,
        enabled: bool,
    },
    WeeklyAllowance {
        seen: PaidFallback,
        amount: String,
    },
    Order {
        order: SubscriptionOrder,
    },
    Home {
        client: Option<Client>,
    },
    /// None for automatic. Omitted effort preserves an explicit per-model level.
    Model {
        client: Client,
        model: Option<Family>,
        effort: Option<Effort>,
        ultra: bool,
        previous: Option<crate::connection::ConnectionDefault>,
    },
    Connection {
        selection: Selection,
        previous: Option<crate::connection::ConnectionDefault>,
        folder: Option<String>,
    },
    ForgetConnection {
        client: Client,
        previous: crate::connection::ConnectionDefault,
    },
    ResetEffort {
        family: Family,
    },
    Effort {
        quality: Quality,
    },
}

/// What the board opens with. The person changes these with "Make default".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_fallback: Option<PaidFallback>,
    #[serde(default, skip_serializing_if = "Personal::is_empty")]
    pub personal: Personal,
    /// Only the part of each local connection that the person needs to choose a session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<Selection>,
    /// The daemon resolves the folder again before launch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connection_projects: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub connections_invalid: bool,
    #[serde(default, skip_serializing_if = "crate::connection::Policy::is_empty")]
    pub connection_policy: crate::connection::Policy,
    /// What Enter does with nothing chosen.
    pub default: Choice,
    /// What it does while the default has no room, if anything may take its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<Instead>,
    /// The models that the person saved for a client's name. For the others Vapor chooses.
    pub models: Vec<Family>,
    /// The levels that the person saved. The other models start at the level of `quality`.
    pub efforts: Vec<(Family, Effort)>,
    /// What Vapor starts where the person saved nothing.
    #[serde(default)]
    pub quality: Quality,
    /// The latest different choices, newest first.
    pub recent: Vec<Choice>,
    /// Folders to offer, most recently used first.
    pub folders: Vec<String>,
    /// Only on the local screen. An older daemon offers no automatic matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectMatch>,
    /// Where the person typed `vapor` last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<TypedIn>,
}

/// What takes the place of the default for now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instead {
    /// The model, its effort, and the login that would take the session. It names no folder.
    pub choice: Choice,
    /// Why, in a few words without a full stop, such as `Claude is full until 9:48pm`.
    pub why: String,
}

/// The folder of a shell in which the person typed `vapor`, and when. It is never their own
/// home folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypedIn {
    pub folder: String,
    pub at: Secs,
}

// ---- Sessions ----

/// The headings shared by Vapor's screen and the Rex groups it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OurGroup {
    Screen,
    Sessions,
    Missions,
}

impl OurGroup {
    pub const fn heading(self) -> (&'static str, &'static str) {
        match self {
            Self::Screen => ("♨︎", "Vapor"),
            Self::Sessions => ("◎", "Sessions"),
            Self::Missions => ("❖", "Missions"),
        }
    }

    pub const fn name(self) -> &'static str {
        self.heading().1
    }

    pub fn label(self) -> String {
        let (sign, name) = self.heading();
        format!("{sign} {name}")
    }
}

/// A Rex session, which the person sees as a group in Rex's sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    /// Vapor made it, so Vapor may title it. It never renames any other group.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ours: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Working,
    NeedsYou,
    /// Every login it may use is empty.
    WaitingForUsage {
        until: Option<Secs>,
    },
    /// The turn ended. A finished session also has no open pane.
    Done,
    Closed,
}

/// [sessions.count] The order of sessions in Vapor’s list and counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SessionSection {
    NeedsYou,
    Done,
    Idle,
    Landing,
    Working,
    Closed,
}

/// Where Rex last reported a session's pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "in", rename_all = "snake_case")]
pub enum Place {
    /// In a tab. `order` sorts a group: by tab, then top to bottom and left to right.
    Rex {
        group: String,
        tab: String,
        order: u32,
    },
    /// Running in another terminal.
    Elsewhere,
    /// Not running. Opening it brings the conversation back.
    Nowhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The mission's conversation with the person.
    Chat,
    /// A session that the mission started for one piece of work.
    Worker,
}

/// How the review of a completed turn left its idle prompt. Older clients
/// omit it. Neither case is a permission or a reply to a form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    Checking,
    Input,
    /// A pull request watch is keeping this session open.
    Landing,
}

impl TurnEnd {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking whether to continue",
            Self::Input => "Waiting for your input",
            Self::Landing => "Landing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub client: Client,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<Family>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Its client started with Ultra. Nobody reports a change that the person makes there later.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ultra: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<crate::dispatch::Launched>,
    pub folder: String,
    pub state: SessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_end: Option<TurnEnd>,
    /// Rex ended during work or a request, and nobody has visited or resumed work since.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut_off: bool,
    /// An older wrapper left no settings for this closed session.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uses_current_settings: bool,
    /// Identifies the idle session and pane that Archive would close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_revision: Option<u64>,
    pub place: Place,
    pub started: Secs,
    pub updated: Secs,
    /// One line: the newest summary, or what the session is doing until there is one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Start of the turn this digest describes. Absent for status lines and local answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_at: Option<Secs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The [`Login::id`] of the login that it runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The repository of the tracked pull request or the main checkout, for display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The branch that is checked out in its folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl Session {
    /// A verified result kept in the list after its program and pane closed.
    /// A live client can also be idle after a single turn.
    pub const fn finished(&self) -> bool {
        matches!(self.state, SessionState::Done) && matches!(self.place, Place::Nowhere)
    }

    /// A prompt can be idle while Vapor checks whether the turn should continue.
    pub const fn section(&self) -> SessionSection {
        match (self.state, self.turn_end) {
            (SessionState::NeedsYou, _) => SessionSection::NeedsYou,
            (SessionState::Done, _) if self.finished() => SessionSection::Done,
            (SessionState::Done, Some(TurnEnd::Checking)) => SessionSection::Working,
            (SessionState::Done, Some(TurnEnd::Landing)) => SessionSection::Landing,
            (SessionState::Done, Some(TurnEnd::Input) | None) => SessionSection::Idle,
            (SessionState::Working | SessionState::WaitingForUsage { .. }, _) => {
                SessionSection::Working
            }
            (SessionState::Closed, _) => SessionSection::Closed,
        }
    }

    /// An explicit project or a known repository takes precedence over title guesses.
    pub fn project(&self) -> Option<&str> {
        let word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
        if let Some((tag, _)) = self
            .title
            .trim_start()
            .strip_prefix('[')
            .and_then(|t| t.split_once(']'))
            && tag.starts_with(char::is_alphanumeric)
            && tag.chars().all(word)
        {
            return Some(tag);
        }
        self.repository.as_deref().filter(|name| !name.is_empty())
    }

    pub fn folder_name(&self) -> Option<&str> {
        let name = std::path::Path::new(&self.folder)
            .file_name()?
            .to_str()?
            .trim();
        (!name.is_empty() && name != "~").then_some(name)
    }

    /// [sessions.count] The badge may guess from a changing title.
    /// Only stable project names, start times, and IDs decide ties within a section.
    pub fn list_key(&self) -> (SessionSection, String, Secs, &str) {
        let project = self
            .project()
            .or_else(|| self.folder_name())
            .unwrap_or_default();
        (
            self.section(),
            project.to_lowercase(),
            self.started,
            &self.id,
        )
    }
}

/// One part of a session's work. A session's chapters are numbered from 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub session: String,
    pub number: u32,
    pub title: String,
    pub summary: String,
    pub at: Secs,
}

/// The most that summaries use in a day. One fuel is one US cent at the price of the API.
pub const SUMMARY_FUEL: u32 = 20;

// ---- What a session did last ----

/// The most moments that travel for one session.
pub const MOMENTS: usize = 40;

/// What a session did last, from its client's own record of the conversation. The daemon sends
/// it for the sessions that a screen looks at, and keeps it only in memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub session: String,
    /// Rises with every change, so the same number means the same words.
    pub seq: u64,
    /// Oldest first, at most [`MOMENTS`]. Empty when the client recorded nothing yet.
    pub moments: Vec<Moment>,
    /// A filtered request can begin a turn without adding any visible words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<RecentTurn>,
    /// Older moments may follow soon and stand before these. The preview leaves them room.
    #[serde(default, skip_serializing_if = "is_false")]
    pub more: bool,
}

/// [sessions.live] Which part of the visible history belongs to this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentTurn {
    /// Index of the first moment in this turn, or the length if none are visible.
    pub start: usize,
    pub asked_at: Option<Secs>,
    /// Whether the last moment is a complete answer. A plan can be current without being final.
    pub answered: bool,
}

impl Recent {
    /// A preview has room for this many characters of each message.
    pub const PREVIEW: usize = 4_000;

    /// Keep only preview-sized messages after leaving the full conversation.
    pub fn keep_preview(&mut self) {
        for moment in &mut self.moments {
            let text = &mut moment.text;
            if text.len() > Self::PREVIEW
                && let Some((end, _)) = text.char_indices().nth(Self::PREVIEW)
            {
                text.truncate(end);
                text.push('…');
                text.shrink_to_fit();
            }
        }
    }
}

/// What goes on at this moment. The daemon sends it for what a screen shows, also for what has
/// only a row there, and keeps it only in memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Now {
    /// The ID that the rest of the feed uses for the same row.
    pub id: String,
    /// The most important thing first. A row shows as many as fit. Empty when nothing is known,
    /// and when it only waits.
    #[serde(deserialize_with = "known")]
    pub live: Vec<Live>,
}

/// A newer daemon can say what this screen doesn't know. That stays out, and the rest shows.
fn known<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Live>, D::Error> {
    let all = Vec::<serde_json::Value>::deserialize(d)?;
    let known = |live| serde_json::from_value(live).ok();
    Ok(all.into_iter().filter_map(known).collect())
}

/// Window for reported output in the live session list, in seconds.
pub const OUTPUT_WINDOW: Secs = 10;

/// One thing that goes on. Its words come from a client's own record or screen, so they go to a
/// screen that shows its row and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Live {
    /// The session itself changes. This one stands alone.
    Changing(Changing),
    /// A named piece of work with a count: a workflow, a list of steps, or a test run.
    Steps { name: String, done: u32, of: u32 },
    /// A pull request that `vapor land` watches.
    Pull {
        /// [sessions.live] Two finished watches can share a number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        number: u64,
        state: PullState,
        passed: u32,
        checks: u32,
    },
    /// What the client does now, such as `Editing usage.rs`.
    Doing(String),
    /// Agents, commands, and tasks that run beside the turn.
    Beside(u32),
    /// When the last measured answer arrived, and how many output tokens
    /// the client reported over the last `OUTPUT_WINDOW` seconds.
    Output { at: Secs, count: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Changing {
    /// Vapor looks for another login with room.
    Switching,
    /// It moves to the login with this [`Login::id`].
    Login(String),
    /// The client shortens its conversation.
    Compacting,
    /// Vapor brings its pane and its conversation back.
    Reopening,
}

/// Body of `PUT /v1/sessions/{id}/sight`: what a client says on its own terminal about its work
/// and writes into no record. The wrapper sees it there. It is for the session's live line, and
/// is never stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sight {
    /// How many agents, commands, and tasks run beside the turn.
    pub beside: u32,
    /// The program that runs right now, such as `cargo test`, without what it was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    Checking,
    /// Its checks passed, and the merge or a review is still to come.
    Ready,
    Failed,
    /// It can't merge into its branch as it is.
    Conflicting,
    Merged,
    ClosedUnmerged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moment {
    pub at: Secs,
    pub kind: MomentKind,
    /// The client has announced a command or edit and has yet to report its result.
    #[serde(default, skip_serializing_if = "is_false")]
    pub open: bool,
    /// The words, the command, or the file. For any other tool, its name and what it was given.
    /// A line break is its only control character.
    pub text: String,
    /// The end of the output, or the lines that an edit changed. Empty while a command runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<MomentLine>,
    /// How many lines an edit added in all. `lines` may hold fewer. Absent when the client
    /// doesn't record it, and for anything else than an edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MomentKind {
    /// The person, or a mission, asked for something.
    Asked,
    /// The agent wrote something.
    Said,
    /// Progress the agent shared while working on the current request.
    Update,
    /// A reasoning summary the client shows. Never raw model reasoning.
    ReasoningSummary,
    /// A child agent's display name. `open` means the client reports it working.
    Agent,
    /// A command, still pending or running when open.
    Ran,
    /// It read a file.
    Read,
    /// A file edit, still pending or in progress when open.
    Edited,
    /// It used any other tool.
    Used,
}

/// One line without its line break.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MomentLine {
    pub kind: LineKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Plain,
    Added,
    Removed,
    /// From a command or a tool that failed.
    Failed,
}

// ---- Needs you ----

/// [queue.unsure] The generic status for a client prompt without its text.
/// Older wrappers used the same words for menus and questions. Claude Code says only
/// "input needed" or "permission prompt" when the text is too long for its report.
pub fn client_prompt_hint(message: &str) -> Option<&'static str> {
    use crate::{CLIENT_CHOICES, CLIENT_DIALOG, CLIENT_QUESTION};
    match message.trim() {
        "A question is waiting for you." | CLIENT_QUESTION => Some(CLIENT_QUESTION),
        CLIENT_CHOICES => Some(CLIENT_CHOICES),
        "" | "Waiting for your answer" | "Check the session for a request" | CLIENT_DIALOG => {
            Some(CLIENT_DIALOG)
        }
        text if text.eq_ignore_ascii_case("dialog open") => Some(CLIENT_DIALOG),
        text if text.eq_ignore_ascii_case("input needed") => Some(CLIENT_QUESTION),
        text if text.eq_ignore_ascii_case("permission prompt") => Some(CLIENT_CHOICES),
        _ => None,
    }
}

/// [queue.unsure] Keep prompt hints out of session summaries, including saved headlines.
pub fn session_message(message: &str) -> &str {
    if client_prompt_hint(message).is_some() {
        ""
    } else {
        message
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedKind {
    Question,
    /// [queue.unsure] The client reported a prompt without a live answer form.
    CheckSession,
    /// Leave to run a command or change a file.
    Permission,
    SignIn,
    Usage,
    /// [missions.stop] The manager recorded a final result for a stopped mission.
    MissionResult,
    /// Work to look at, a progress report, or an error.
    Review,
}

impl NeedKind {
    /// A session waits for the person even when only its pane has the controls.
    pub const fn waits_for_person(self) -> bool {
        matches!(
            self,
            Self::Question | Self::CheckSession | Self::Permission | Self::SignIn
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub label: String,
    /// What a lasting permission covers, in the client's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers: Option<String>,
    /// It opens the window where the person goes on. The item stays until the step is done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opens: bool,
}

/// How the person can answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "with", rename_all = "snake_case")]
pub enum Reply {
    One {
        answers: Vec<Answer>,
    },
    Several {
        answers: Vec<Answer>,
    },
    Text,
    /// Vapor can't read the prompt with certainty, so only the pane can answer it.
    Pane,
}

/// [queue.person-answers] A product question can stay open while the person asks for evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub comparison: bool,
    pub requested: bool,
    /// Only present while Edit draft gives the answer its own version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

/// Two bounded PNGs encoded in base64. Only the selected screen receives them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Comparison {
    pub before: String,
    pub after: String,
}

impl std::fmt::Debug for Comparison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Comparison")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    pub id: String,
    pub kind: NeedKind,
    /// The title of the session, mission, or login that asks.
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission: Option<String>,
    /// The whole question or request, never shortened.
    pub text: String,
    /// What the client says about its own prompt, such as why it asks. It has less weight on
    /// screen and scrolls with the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Why Vapor left it to the person, in at most twelve words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// It is about money, secrets, or a delete that nothing brings back, so no answer may be
    /// one key away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub care: bool,
    /// An agent wrote this request for leave itself, so Vapor couldn't check what it allows. No
    /// answer is chosen beforehand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchecked: bool,
    /// It is about something that went wrong.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    pub reply: Reply,
    pub since: Secs,
    /// When the asker stops waiting. Nothing else ends by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Secs>,
    /// Names what the person saw. An answer to anything newer is refused.
    pub seen: String,
}

// [queue.first] Bind the shortcut to the form that offers it. Older
// daemons use the same button name but require an explicit selection.
#[must_use]
pub fn queued_version(nonce: u128, form: u64) -> String {
    format!("{QUEUED}{nonce:032x}-{form}")
}

/// [queue.next] Bind the boundary between answers and editor controls
/// to the same version the daemon verifies before dispatch.
#[must_use]
pub fn menu_version(nonce: u128, form: u64, answers: usize) -> String {
    format!("{MENU}{answers}-{nonce:032x}-{form}")
}

/// A named answer can have exactly the same label as a control.
#[must_use]
pub fn question_control(seen: &str, id: &str) -> bool {
    if id == REVEAL_QUESTION {
        return seen.starts_with("question-");
    }
    let Some((count, _)) = seen.strip_prefix(MENU).and_then(|s| s.split_once('-')) else {
        return false;
    };
    let Some(pick) = id.strip_prefix("pick-") else {
        return false;
    };
    matches!((count.parse::<usize>(), pick.parse::<usize>()), (Ok(n), Ok(i)) if i > n)
}

impl Need {
    /// [queue.changed] Copying an answer uses the pane version. Comparing
    /// evidence, asking for more, and notifying use the original decision.
    #[must_use]
    pub fn review_seen(&self) -> &str {
        if crate::below::pane_draft(&self.seen)
            && let Some(seen) = self.decision.as_ref().and_then(|d| d.original.as_deref())
        {
            return seen;
        }
        &self.seen
    }

    #[must_use]
    pub fn queued_question(&self) -> bool {
        self.kind == NeedKind::Question
            && self.client == Some(Client::Codex)
            && self.session.is_some()
            && self.seen.starts_with(QUEUED)
    }

    #[must_use]
    pub fn question_menu(&self) -> bool {
        self.seen.starts_with(MENU)
    }

    /// [queue.person-answers] The person sent a follow-up. Only the asker has work to do.
    pub const fn waiting_for_info(&self) -> bool {
        matches!(self.kind, NeedKind::Question)
            && matches!(&self.decision, Some(d) if d.requested)
            && !self.care
            && !self.unchecked
            && !self.failed
    }
}

// ---- Missions ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionState {
    NeedsYou,
    WaitingForUsage {
        until: Option<Secs>,
    },
    Working,
    /// The manager marked the brief complete. A next check means it keeps checking.
    Done,
    /// Nothing is running. The manager looks again at `Mission::next_check`.
    Resting,
    Paused,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    Brief,
    Result,
    Decision,
    Answer,
    Message,
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: Secs,
    pub kind: LogKind,
    /// Who wrote it: the person, the manager, or a session's title.
    pub by: String,
    pub text: String,
}

/// A report pauses the mission. Another limit can prevent resuming past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportPause {
    Resume { revision: u64 },
    Limited,
}

/// [missions.stop] A link names the destination independently of the
/// words on screen. The reader never has to parse a mission title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingLine {
    pub text: String,
    /// Keep the urgent count visible during a recurring report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mission {
    pub id: String,
    pub title: String,
    pub brief: String,
    pub folder: String,
    pub state: MissionState,
    #[serde(
        default,
        skip_serializing_if = "crate::missions::MissionSummary::is_empty"
    )]
    pub summary: crate::missions::MissionSummary,
    /// The manager's latest line on how the work is going.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    /// Outstanding counts, current findings, then linked missions. The command has individual evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<FindingLine>,
    /// Always present while a mission is active. That is what keeps it from stopping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<Secs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<String>,
    /// Workers that aren't open so far, such as `w2 waits for w1: Add the tests`. At most twelve,
    /// a short line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// The newest lines, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<LogLine>,
    pub updated: Secs,
    /// Three letters for its repository. Empty from an earlier daemon.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    /// What it used. Absent until something was counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel: Option<MissionFuel>,
    /// The most fuel it may use in seven days, once the person set a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The models it may use. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Family>,
    /// It starts a worker this often, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<Secs>,
    /// Shuts the mission off once the brief is met, with optional check and time bounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_stop: Option<crate::missions::StopPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<crate::missions::Checks>,
    /// The mission ended as failed after reaching an auto-stop bound.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    /// Present only for a pause at the planned report time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_pause: Option<ReportPause>,
}

impl Mission {
    /// A pause can leave a question open. Answering does not resume work.
    pub fn request<'a>(&self, needs: &'a [Need]) -> Option<&'a Need> {
        if !matches!(self.state, MissionState::NeedsYou | MissionState::Paused) {
            return None;
        }
        needs.iter().find(|need| {
            need.mission.as_ref() == Some(&self.id)
                && need.kind.waits_for_person()
                && !need.waiting_for_info()
        })
    }
}

/// What a mission used: its chat, its manager, and all its workers, on every login. One fuel
/// is one US cent at the price of the API, rounded up, so whatever was used is at least 1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionFuel {
    /// In the last seven days.
    pub week: u32,
    /// Since the mission began.
    pub all: u32,
    /// Where something is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Gap>,
}

/// Some of the use has no price, or was never counted, so a number is the least it can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    /// In the last seven days, and so in both numbers.
    Week,
    /// Only before that.
    All,
}

impl MissionFuel {
    /// With a `week` of 0, nobody knows.
    pub fn week_at_least(&self) -> bool {
        self.gap == Some(Gap::Week)
    }

    pub fn all_at_least(&self) -> bool {
        self.gap.is_some()
    }
}

/// [missions.fuel] [sessions.live] Fuel used in consecutive intervals, oldest
/// first. The chart carries no request text, account names, or file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuelHistory {
    pub subject: crate::work::Subject,
    pub start: Secs,
    /// Seconds per bar. A mission has seven local days.
    pub step: Secs,
    /// Millionths of a fuel. Round only after adding the intervals.
    pub microfuel: Vec<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<(Secs, FuelEvent)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FuelEvent {
    Switched,
    NeedsYou,
}

// ---- Usage ----

/// The one line above the logins. The screen turns it into words, because they depend on
/// the reader's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum Outlook {
    /// No login is set up. The screen shows how to add one.
    NotSetUp,
    /// Every login is on hold or signed out.
    NoneUsable,
    /// A login is ready, and no usage has been read from it so far.
    NotRead,
    /// At the recent speed, sessions pause at `at`. The first login can take work
    /// at `resets`, even if its weekly balance doesn't increase then.
    Depleted {
        at: Secs,
        resets: Option<Secs>,
        to_claim: u32,
    },
    OnPace {
        resets: Secs,
    },
    Spare {
        /// The percentage of the full weekly allowance that expires unused.
        percent: u8,
        expires: Secs,
        several: bool,
    },
    Empty {
        resets: Option<Secs>,
        to_claim: u32,
    },
    Stale {
        read: Secs,
    },
    /// Too little history for a forecast.
    TooSoon {
        left: u8,
    },
}

/// The name of the limit that fills within hours.
pub const FIVE_HOURS: &str = "5 hours";

/// One limit of a login, such as its week.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// `Week`, [`FIVE_HOURS`], or `Fable week`.
    pub name: String,
    /// Percent left.
    pub left: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<Secs>,
    /// Limits one model, so it doesn't stop the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Family>,
    /// Independent quota pool shared by these families (for example Antigravity's third-party
    /// Claude models). When non-empty, those families use only these windows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub families: Vec<Family>,
    /// Whether this window is a short (five-hour) window for an independent quota pool.
    #[serde(default, skip_serializing_if = "is_false")]
    pub short: bool,
    /// Tenths of a percent used each hour over the last three hours, for an independent pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<u32>,
    /// The same, over the last two days, for an independent pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usual_speed: Option<u32>,
    /// Past and forecast curve for an independent pool window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

impl Window {
    /// Whether this window is a five-hour window.
    pub fn is_five_hours(&self) -> bool {
        self.short || self.name == FIVE_HOURS
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum LoginState {
    Ready,
    Empty,
    SignedOut,
    OnHold {
        until: Option<Secs>,
        reason: String,
    },
    /// This login waits for the shared sign-in.
    Parked,
    /// A mission is active, and what is left is held for its manager. A session gets this
    /// login only when a person allows it.
    Kept,
    /// Never read.
    Unknown,
}

/// [usage.actions] Antigravity can use one shared sign-in alongside private ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityLogin {
    /// A private sign-in has no place in the shared slot, even if its files are missing.
    pub slot: Option<crate::ExclusiveSlotState>,
    pub default: bool,
}

impl AntigravityLogin {
    pub fn from_record(row: &crate::AccountRecord) -> Option<Self> {
        (row.provider == ProviderKind::Antigravity).then(|| Self {
            slot: (!row.has_agy_profile()).then(|| {
                crate::ExclusiveSlotMeta::from_record(row)
                    .map_or(crate::ExclusiveSlotState::Active, |m| m.state)
            }),
            default: row.agy_default(),
        })
    }
}

/// The forecast's first reset for this login. Only the daemon uses it
/// for admission. A display response cannot authorize a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expiring {
    pub reset: Secs,
    pub weekly_bps: u16,
    /// Hundredths of one short-window point per weekly point.
    pub short_ratio: Option<u16>,
    /// Basis points already needed by ordinary work before the short reset.
    pub short_spend: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    #[serde(skip)]
    pub expiring: Option<Expiring>,
    /// [missions.reserve] Other IDs for the same provider-confirmed
    /// subscription. Keep them with the forecast that chose this meter.
    #[serde(skip)]
    pub same_login_as: Vec<String>,
    /// The harness ID, as `vapor harness` names it.
    pub id: String,
    pub client: Client,
    pub name: String,
    /// Three letters that stand for the name where there is no room for it. No other login of
    /// this client has them, and the same address has the same ones in every client. An
    /// earlier daemon sends none.
    #[serde(default)]
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub state: LoginState,
    /// The windows it has, the one that covers every model first.
    pub windows: Vec<Window>,
    /// Tenths of a percent used each hour, over the last three hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<u32>,
    /// The same, over the last two days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usual_speed: Option<u32>,
    /// Open sessions, including ones at an idle prompt.
    pub sessions: u32,
    /// Agents at work on this login, including the subagents Vapor can see.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Secs>,
    /// Why the last reading failed, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trouble: Option<String>,
    /// Resets that can be claimed, and when the first one expires.
    #[serde(default)]
    pub to_claim: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_by: Option<Secs>,
    /// Vapor claims them by itself when the login is empty.
    #[serde(default, skip_serializing_if = "is_false")]
    pub claims_itself: bool,
    /// Absent for other clients and on earlier daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity: Option<AntigravityLogin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_expires: Option<Secs>,
    /// Whose instructions and tools its sessions have. Absent for a client's only login and
    /// for Antigravity, whose guidance Vapor doesn't share across profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<Uses>,
    /// Each token can cost money there, and its client has another login. A session starts on it
    /// only if the person names it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub by_name: bool,
    /// What the person or a session did with it last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<Change>,
    /// The first window over the last days, and the last day of the five-hour limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week: Option<Curve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<Curve>,
}

impl Login {
    /// [missions.reserve] A newly recognized enrollment can have its own
    /// reservations. Reprice the subscription on a later scheduler pass.
    pub fn covered_by(&self, charged_peers: &[String]) -> bool {
        self.same_login_as
            .iter()
            .all(|id| charged_peers.contains(id))
    }

    /// Older daemons reported only the number of open sessions.
    pub fn agents(&self) -> u32 {
        self.agents.unwrap_or(self.sessions)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uses {
    pub files: Files,
    /// The login whose files the others can share, by its ID, or their folder while Vapor
    /// doesn't have that login. Nothing on that login itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    /// It becomes so once no session runs on the login.
    #[serde(default, skip_serializing_if = "is_false")]
    pub waits: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    /// Those of the first login.
    Shared,
    Own,
    /// Its own, and no session comes to the login or leaves it by itself.
    Separate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub what: Changed,
    /// The ID of the session that did it, or nothing when it was the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at: Secs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Changed {
    Added,
    Held,
    Resumed,
    SignedIn,
}

/// The balance before and after a refill, in tenths of a percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Refill {
    pub at: Secs,
    pub before: u16,
    pub after: u16,
}

/// What was left over time, in tenths of a percent, and what a forecast leaves of it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Curve {
    /// The time of the last reading. `past` ends there, and `ahead` goes on from there.
    pub read: Secs,
    /// Seconds from one point to the next.
    pub step: Secs,
    pub past: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ahead: Vec<u16>,
    /// Jumps in the combined balance, including ones spent between samples.
    /// A five-hour window opening adds nothing to this balance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refills: Vec<Refill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub outlook: Outlook,
    /// Grouped by client, the soonest reset first. That is the order Vapor uses them in.
    pub logins: Vec<Login>,
    /// What each client's logins have together, in the same order. An earlier daemon sends
    /// none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clients: Vec<ClientUse>,
    /// All logins together that can take work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
    /// Tokens reported by local sessions over the last hour, day, and week.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rates: Option<[TokenRate; 3]>,
}

/// One rolling interval, compared with the preceding interval of equal length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRate {
    pub tokens: u64,
    /// Absent until both intervals have been observed.
    pub trend: Option<Trend>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trend {
    Up,
    Down,
    Same,
    /// Higher than every earlier window of this length on this machine.
    Record,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientUse {
    pub client: Client,
    /// The forecast for the logins of this client, with the work that moves there.
    pub outlook: Outlook,
    /// Percent left. 100 is a full week on every login that can take work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<u8>,
    /// The login that takes over once the one in use is empty. While none is in use, it's the
    /// one that the next session gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

// ---- The whole screen ----

/// The person's choice lasts until they change it. The local service saves it and asks
/// the system again after a restart. Automatic sleep prevention during work is separate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    #[default]
    Automatic,
    Awake,
    Unlocked,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeSupport {
    #[default]
    Unavailable,
    System,
    Display,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub support: WakeSupport,
    pub mode: WakeMode,
}

impl Wake {
    /// A display request needs a separate, explicit choice after Keep awake.
    pub fn allows(self, to: WakeMode) -> bool {
        use WakeMode::{Automatic, Awake, Unlocked};
        self.support != WakeSupport::Unavailable
            && match (self.mode, to) {
                (Automatic | Unlocked, Awake) | (Awake | Unlocked, Automatic) => true,
                (Awake, Unlocked) => self.support == WakeSupport::Display,
                _ => false,
            }
    }
}

/// Whether Vapor can reach Rex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rex {
    Connected,
    Connecting,
    NotRunning,
    NotInstalled,
    TooOld,
}

/// [screen.restart] An update is information, never an item to answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Update {
    #[default]
    Quiet,
    Available {
        version: String,
        command: String,
    },
    Installed {
        version: String,
    },
}

impl Update {
    fn quiet(&self) -> bool {
        matches!(self, Self::Quiet)
    }
}

/// [work.request] Only a live, uninterrupted feed can preserve a reference
/// during an outage. Status, title, and next steps require a successful read.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    #[default]
    Current,
    Unavailable(Vec<(crate::work::Subject, u64)>),
}

impl WorkStatus {
    fn current(&self) -> bool {
        matches!(self, Self::Current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    /// Rises by one with each change.
    pub version: u64,
    pub rex: Rex,
    /// In the order of Rex's sidebar.
    pub groups: Vec<Group>,
    pub sessions: Vec<Session>,
    /// Every chapter of the sessions above.
    pub chapters: Vec<Chapter>,
    /// Another number after each change to the closed sessions, or to what was written about
    /// them. What [`HomeRequest::FindClosed`] found is out of date then.
    #[serde(default)]
    pub closed: u64,
    /// Sessions closed by this person in the last seven days.
    #[serde(default)]
    pub recently_closed: u32,
    /// What Vapor does by itself.
    #[serde(default, with = "crate::settings::feed")]
    pub settings: Settings,
    #[serde(default)]
    pub wake: Wake,
    #[serde(default, skip_serializing_if = "Update::quiet")]
    pub update: Update,
    /// The queue, in the order to answer it.
    pub needs: Vec<Need>,
    /// Open work, oldest first. A session and a mission can share an id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<crate::work::Card>,
    #[serde(default, skip_serializing_if = "WorkStatus::current")]
    pub work_status: WorkStatus,
    pub missions: Vec<Mission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fuel: Vec<FuelHistory>,
    pub usage: Usage,
    pub models: Vec<ModelRow>,
    pub choices: Choices,
    /// What the sessions in view did last. Empty until this screen sends a
    /// [`HomeRequest::Look`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<Recent>,
    /// What goes on in the rows in view.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live: Vec<Now>,
}

/// Short lists travel whole. Sessions, chapters, what a session did last, and what goes on now
/// travel one by one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeChange {
    /// The version this change makes.
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rex: Option<Rex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<Group>>,
    /// New or changed sessions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Session>,
    /// Sessions that left the list. Their chapters leave with them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// New or changed chapters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<Chapter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recently_closed: Option<u32>,
    #[serde(
        default,
        with = "crate::settings::feed::change",
        skip_serializing_if = "Option::is_none"
    )]
    pub settings: Option<Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<Wake>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<Update>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<Vec<Need>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missions: Option<Vec<Mission>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel: Option<Vec<FuelHistory>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<Vec<crate::work::Card>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_status: Option<WorkStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<ModelRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choices: Option<Choices>,
    /// New words of the sessions in view. An earlier screen passes over them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<Recent>,
    /// The rows in view where something else goes on since. An earlier screen passes over them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub live: Vec<Now>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeEvent {
    /// Everything. Sent first, and again whenever a small change isn't possible.
    All(Box<Home>),
    Change(Box<HomeChange>),
}

/// A change arrived out of order. The reader opens the feed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missed;

impl Home {
    /// The empty screen that a first run draws before the feed answers.
    pub fn empty() -> Self {
        Self {
            version: 0,
            rex: Rex::Connecting,
            groups: Vec::new(),
            sessions: Vec::new(),
            chapters: Vec::new(),
            closed: 0,
            recently_closed: 0,
            settings: Settings::default(),
            wake: Wake::default(),
            update: Update::Quiet,
            needs: Vec::new(),
            missions: Vec::new(),
            fuel: Vec::new(),
            work: Vec::new(),
            work_status: WorkStatus::Current,
            usage: Usage {
                outlook: Outlook::NotSetUp,
                logins: Vec::new(),
                clients: Vec::new(),
                curve: None,
                rates: None,
            },
            models: Vec::new(),
            choices: Choices {
                paid_fallback: None,
                personal: Personal::default(),
                connections: Vec::new(),
                connection_projects: BTreeMap::new(),
                connections_invalid: false,
                connection_policy: Default::default(),
                projects: Vec::new(),
                default: Choice {
                    openrouter_model: None,
                    target: Target::Model(Family::Astra),
                    effort: Some(Effort::Max),
                    ultra: false,
                    folder: None,
                    login: None,
                },
                instead: None,
                models: Vec::new(),
                efforts: Vec::new(),
                quality: Quality::Best,
                recent: Vec::new(),
                folders: Vec::new(),
                typed: None,
            },
            recent: Vec::new(),
            live: Vec::new(),
        }
    }

    /// Applies the next change. Nothing is applied when one went missing.
    pub fn apply(&mut self, change: HomeChange) -> Result<(), Missed> {
        if change.version != self.version + 1 {
            return Err(Missed);
        }
        self.version = change.version;
        for session in change.sessions {
            match self.sessions.iter_mut().find(|s| s.id == session.id) {
                Some(old) => *old = session,
                None => self.sessions.push(session),
            }
        }
        if !change.gone.is_empty() {
            self.sessions.retain(|s| !change.gone.contains(&s.id));
            self.chapters.retain(|c| !change.gone.contains(&c.session));
            self.recent.retain(|r| !change.gone.contains(&r.session));
            self.live.retain(|n| !change.gone.contains(&n.id));
        }
        for chapter in change.chapters {
            let same =
                |c: &&mut Chapter| c.session == chapter.session && c.number == chapter.number;
            match self.chapters.iter_mut().find(same) {
                Some(old) => *old = chapter,
                None => self.chapters.push(chapter),
            }
        }
        for recent in change.recent {
            match self.recent.iter_mut().find(|r| r.session == recent.session) {
                Some(old) => *old = recent,
                None => self.recent.push(recent),
            }
        }
        for now in change.live {
            self.live.retain(|n| n.id != now.id);
            if !now.live.is_empty() {
                self.live.push(now);
            }
        }
        fn put<T>(old: &mut T, new: Option<T>) {
            if let Some(new) = new {
                *old = new;
            }
        }
        put(&mut self.rex, change.rex);
        put(&mut self.groups, change.groups);
        put(&mut self.closed, change.closed);
        put(&mut self.recently_closed, change.recently_closed);
        put(&mut self.settings, change.settings);
        put(&mut self.wake, change.wake);
        put(&mut self.update, change.update);
        put(&mut self.needs, change.needs);
        put(&mut self.missions, change.missions);
        put(&mut self.fuel, change.fuel);
        put(&mut self.work, change.work);
        put(&mut self.work_status, change.work_status);
        put(&mut self.usage, change.usage);
        put(&mut self.models, change.models);
        put(&mut self.choices, change.choices);
        Ok(())
    }

    /// The change that turns `self` into `next`, or nothing when only the version differs.
    /// `next.version` is ignored: the change always makes the version after `self`.
    pub fn change_to(&self, next: &Self) -> Option<HomeChange> {
        fn new<T: Clone + PartialEq>(old: &T, next: &T) -> Option<T> {
            (old != next).then(|| next.clone())
        }
        let old: std::collections::HashMap<_, _> =
            self.sessions.iter().map(|s| (s.id.as_str(), s)).collect();
        let kept: std::collections::HashSet<_> =
            next.sessions.iter().map(|s| s.id.as_str()).collect();
        let read: std::collections::HashMap<_, _> = self
            .chapters
            .iter()
            .map(|c| ((c.session.as_str(), c.number), c))
            .collect();
        let change = HomeChange {
            version: self.version + 1,
            rex: new(&self.rex, &next.rex),
            groups: new(&self.groups, &next.groups),
            sessions: next
                .sessions
                .iter()
                .filter(|s| old.get(s.id.as_str()) != Some(s))
                .cloned()
                .collect(),
            gone: self
                .sessions
                .iter()
                .filter(|s| !kept.contains(s.id.as_str()))
                .map(|s| s.id.clone())
                .collect(),
            chapters: next
                .chapters
                .iter()
                .filter(|c| read.get(&(c.session.as_str(), c.number)) != Some(c))
                .cloned()
                .collect(),
            closed: new(&self.closed, &next.closed),
            recently_closed: new(&self.recently_closed, &next.recently_closed),
            settings: new(&self.settings, &next.settings),
            wake: new(&self.wake, &next.wake),
            update: new(&self.update, &next.update),
            needs: new(&self.needs, &next.needs),
            missions: new(&self.missions, &next.missions),
            fuel: new(&self.fuel, &next.fuel),
            work: new(&self.work, &next.work),
            work_status: new(&self.work_status, &next.work_status),
            usage: new(&self.usage, &next.usage),
            models: new(&self.models, &next.models),
            choices: new(&self.choices, &next.choices),
            recent: next
                .recent
                .iter()
                .filter(|r| self.recent(&r.session).map(|old| old.seq) != Some(r.seq))
                .cloned()
                .collect(),
            live: next
                .live
                .iter()
                .filter(|n| self.live(&n.id) != n.live)
                .cloned()
                .collect(),
        };
        let nothing = HomeChange {
            version: change.version,
            ..HomeChange::default()
        };
        (change != nothing).then_some(change)
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// What this session did last, once a screen looked at it.
    pub fn recent(&self, session: &str) -> Option<&Recent> {
        self.recent.iter().find(|r| r.session == session)
    }

    /// What goes on in the row with this ID, while a screen shows it. Empty when nothing is known.
    pub fn live(&self, id: &str) -> &[Live] {
        let now = self.live.iter().find(|n| n.id == id);
        now.map_or(&[], |now| &now.live)
    }
}

// ---- What the person asks for ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Given {
    One(String),
    Several(Vec<String>),
    /// A client accepts checked labels and a write-in as separate values.
    WithText {
        picks: Vec<usize>,
        text: String,
    },
    Text(String),
}

impl Given {
    /// The write-in submitted with this answer, if any.
    #[must_use]
    pub fn written(&self) -> Option<&str> {
        match self {
            Self::Text(text) | Self::WithText { text, .. } => Some(text),
            Self::One(_) | Self::Several(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionAct {
    Pause,
    Resume,
    /// A person can lift only the timer on the report they saw.
    ResumeAfterReport {
        revision: u64,
    },
    Archive,
    Reopen,
    /// The manager looks now, and not only at `Mission::next_check`.
    CheckNow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginAct {
    /// Accepted on the wire so an older screen gets a refusal during an update.
    Hold {
        until: Option<Secs>,
    },
    Resume,
    ReadAgain,
    ClaimReset,
    /// Opens the client's own sign-in in a pane.
    SignIn,
    MakeActive,
    /// Opens a sign-in in its own Antigravity folder.
    SignInPrivately,
    /// Prefer this ready Antigravity login for new sessions.
    SetDefault,
    /// Use the instructions and tools of the first login, and let sessions come and go.
    Share,
    /// Have its own again. No session comes here or leaves by itself.
    KeepSeparate,
    /// `anyway` removes it while sessions still use it.
    Remove {
        anyway: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiskAction {
    Watch {
        directory: String,
        reserve_bytes: u64,
        recover_bytes: u64,
    },
    Pause,
    Status,
}

/// A watch is local to one machine. Its directory never enters a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskReport {
    pub directory: String,
    pub reserve_bytes: u64,
    pub recover_bytes: u64,
    pub low_since_ms: Option<u64>,
    pub sampled_at_ms: Option<u64>,
    pub update_pending: bool,
    pub available_bytes: Option<u64>,
}

/// The same person-only actions as the local session input API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionInput {
    Read { session: String },
    Send { input: Box<SendInput> },
    Check { key: InputKey, cancel: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum HomeRequest {
    Replies {
        action: replies::Action,
    },
    Compare {
        need: String,
        seen: String,
    },
    RequestInfo {
        need: String,
        seen: String,
        text: AnswerDraft,
    },
    Input {
        action: SessionInput,
    },
    Reclaim {
        action: crate::reclaim::Action,
    },
    /// Only the person on this host can set or inspect a disk watch.
    DiskWatch {
        action: DiskAction,
    },
    /// Starts a session or a mission. The same `key` never starts two.
    Start {
        key: String,
        prompt: String,
        choice: Choice,
        /// Keep the limits of a closed session whose request came back to the prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The default, while `choice` stands in for it as [`Choices::instead`] said. The session
        /// goes back to it later. When something else would start by then, nothing does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instead_of: Option<Choice>,
    },
    /// A separate request so an older daemon cannot skip the checkout check on retry.
    StartInProject {
        key: String,
        prompt: String,
        choice: Choice,
        project: Box<ProjectMatch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instead_of: Option<Choice>,
    },
    /// A person reviewed a paid start on this screen. Without a review,
    /// only check whether the same start reached the daemon before a restart.
    StartOpenRouter {
        key: String,
        prompt: String,
        choice: Choice,
        project: Option<Box<ProjectMatch>>,
        review: Option<OpenRouterReview>,
    },
    /// Brings a session's pane forward, or reopens a closed session.
    Open {
        /// The ID of a session, or of a mission, which stands for its chat.
        session: String,
        /// The Rex block that shows this screen, so Rex switches the right window.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The question of this session that the person came to answer. It stands below the
        /// client ([`crate::below`]), and what they type there goes to it first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        need: Option<String>,
    },
    /// Close the idle session's pane without switching to Rex. [sessions.open]
    ArchivePane {
        session: String,
        seen: u64,
    },
    Answer {
        need: String,
        seen: String,
        given: Given,
    },
    /// [queue.person-answers] Only the screen that opens the editor gets the draft.
    ReadAnswer {
        need: String,
        seen: String,
    },
    /// Moves an item to the end of the queue.
    Later {
        need: String,
    },
    /// Change only the state the person saw on this screen.
    SetWake {
        from: WakeMode,
        to: WakeMode,
    },
    SetDefault {
        choice: Choice,
    },
    ChangeDefault {
        revision: String,
        edit: DefaultEdit,
    },
    Mission {
        id: String,
        act: MissionAct,
    },
    Login {
        id: String,
        act: LoginAct,
    },
    /// Opens the sign-in that adds a login for this client.
    AddLogin {
        client: Client,
    },
    /// Move only the finished session that the person saw to Closed.
    ArchiveSession {
        session: String,
        updated: Secs,
    },
    /// Searches closed sessions. The screen already holds the open ones.
    FindClosed {
        words: String,
    },
    /// Turns what Vapor does by itself on or off. Those that aren't named stay as they are.
    Set {
        to: BTreeMap<Setting, bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<Quality>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_model: Option<LocalChoice>,
        /// The person saw the whole list, so nobody asks again.
        #[serde(default, skip_serializing_if = "is_false")]
        confirm: bool,
    },
    /// The sessions that are in view, open or closed. It replaces the last one, and an empty one
    /// stops the reading.
    ///
    /// The daemon forgets it with the feed, so a screen sends it again after each
    /// [`HomeEvent::All`]. An earlier daemon refuses it, which a screen needn't mention.
    Look {
        /// Sessions with a local draft or submission. No draft text leaves the screen.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        drafts: Vec<String>,
        /// Only the first session gets the full text of its latest exchange.
        #[serde(default, skip_serializing_if = "is_false")]
        detail: bool,
        /// Their tile or preview is in view. The feed has a [`Recent`] and a [`Now`] for each.
        sessions: Vec<String>,
        /// Only their row is in view. The feed has a [`Now`] for each. An earlier daemon passes
        /// over them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<String>,
    },
    /// Ask the foreground Rex app to return to this screen if the person is idle.
    /// A refusal leaves the request in the queue.
    ShowNeed {
        group: String,
        block: String,
        need: String,
        seen: String,
    },
    /// Makes sure that Vapor's own screen is open in Rex.
    Show {
        /// The Rex block that asks. The app that shows it goes to the screen. Without one no
        /// app moves, because Rex's own key brings the screen forward.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The folder of the shell that asks, for the next prompt. The person's own home folder
        /// is none, and neither is Rex's key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        /// The person typed `vapor` in another terminal, so the apps on this computer go to the
        /// screen. An earlier daemon passes over it.
        #[serde(default, skip_serializing_if = "is_false")]
        front: bool,
    },
    /// Opens what the person typed in another terminal: the same command, in a tab of its own,
    /// and the apps on this computer go there. An earlier daemon refuses it.
    Run {
        client: Client,
        /// The words after the client's name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        folder: String,
    },
}

/// Why nothing happened, or not all of it. `HomeReply::Refused` carries the words to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Someone answered first, or the session or mission is gone.
    Gone,
    /// The prompt changed after the person read it.
    Changed,
    UsedUp,
    SignedOut,
    /// Rex isn't running, isn't installed, or didn't answer.
    Rex,
    /// Rex switches groups only with Remote Control turned on.
    RemoteControl,
    /// Sessions still use this login. Asking again with `anyway` removes it.
    InUse,
    /// It works, but Vapor can't save it for the next start.
    Unsaved,
    Failed,
}

/// A terminal draft must stay out of diagnostic output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerDraft(pub String);

impl std::fmt::Debug for AnswerDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AnswerDraft")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum HomeReply {
    Replies {
        page: Box<replies::Page>,
    },
    Reply {
        item: Box<replies::Item>,
    },
    Marked {
        revision: u64,
        read: bool,
    },
    Comparison {
        images: Box<Comparison>,
    },
    /// A copy requested from the private question editor in the session.
    PaneDraft {
        text: AnswerDraft,
        picks: Vec<usize>,
    },
    AnswerDraft {
        text: AnswerDraft,
        /// Rows and columns available for the client's echo.
        room: (usize, usize),
    },
    Input {
        offer: Box<Availability>,
    },
    Delivery {
        receipt: Receipt,
    },
    Reclaim {
        report: Box<crate::reclaim::Report>,
    },
    DiskWatch {
        watch: Option<DiskReport>,
    },
    Done,
    /// The old request may already have run. Only a fresh Enter can send it again.
    Draft {
        prompt: String,
        choice: Choice,
    },
    /// The ID of the session, or of the mission.
    Started {
        id: String,
    },
    Found {
        sessions: Vec<Session>,
        chapters: Vec<Chapter>,
    },
    /// Vapor's screen, or what the person typed, is open in this Rex group.
    Shown {
        group: String,
        /// Why Rex still shows another group, in words for the person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        say: Option<String>,
    },
    Refused {
        why: Refusal,
        say: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    // [usage.login] An idle login can have open sessions and no agents at work.
    #[test]
    fn working_agents_are_independent_of_open_sessions() {
        let old = serde_json::json!({
            "id":"a","client":"codex","name":"Work","state":{"is":"ready"},
            "windows":[],"sessions":2
        });
        let mut login: Login = serde_json::from_value(old).unwrap();
        assert_eq!(login.agents(), 2);
        assert!(
            serde_json::to_value(&login)
                .unwrap()
                .get("agents")
                .is_none()
        );
        for n in [0, 1, 4] {
            login.agents = Some(n);
            let wire = serde_json::to_value(&login).unwrap();
            let read: Login = serde_json::from_value(wire).unwrap();
            assert_eq!((read.agents(), read.sessions), (n, 2));
        }
    }

    // [screen.restart] A screen may reconnect before the other end updates.
    #[test]
    fn old_view_attachments_cannot_block_the_feed_or_enable_edits() {
        let mut old = serde_json::to_value(Home::empty()).unwrap();
        old["views"] = serde_json::json!([{"unreadable": true}]);
        let mut home: Home = serde_json::from_value(old).unwrap();
        let mut next = home.clone();
        next.recently_closed = 3;
        let mut delta = serde_json::to_value(home.change_to(&next).unwrap()).unwrap();
        delta["views"] = serde_json::json!([null]);
        home.apply(serde_json::from_value(delta).unwrap()).unwrap();
        assert_eq!(home.recently_closed, 3);
        assert!(serde_json::to_value(home).unwrap().get("views").is_none());
        let request = serde_json::json!({
            "do": "view", "subject": {"session": "s"}, "edit": [1, "accept"]
        });
        assert!(serde_json::from_value::<HomeRequest>(request).is_err());
    }

    // [usage.line] The screen can reconnect to a daemon that sends only samples.
    #[test]
    fn a_curve_without_refill_times_round_trips() {
        let old = serde_json::json!({"read": 3600, "step": 3600, "past": [100], "ahead": [0, 900]});
        let mut curve: Curve = serde_json::from_value(old.clone()).unwrap();
        assert!(curve.refills.is_empty());
        assert_eq!(serde_json::to_value(&curve).unwrap(), old);
        curve.refills.push(Refill {
            at: 8100,
            before: 0,
            after: 1000,
        });
        let value = serde_json::to_value(&curve).unwrap();
        assert_eq!(serde_json::from_value::<Curve>(value).unwrap(), curve);
    }

    // [sessions.live] [missions.fuel] A chart can change between answers,
    // then go away. Earlier services send no charts.
    #[test]
    fn fuel_history_changes_and_clears_independently_of_the_text() {
        let mut screen = Home::empty();
        let old = serde_json::to_value(&screen).unwrap();
        assert!(old.get("fuel").is_none());
        let mut next: Home = serde_json::from_value(old).unwrap();
        next.fuel.push(FuelHistory {
            subject: crate::work::Subject::Session("s".into()),
            start: 17,
            step: 60,
            microfuel: vec![231_000, 0, 322_000],
            partial: true,
            events: vec![(47, FuelEvent::Switched), (67, FuelEvent::NeedsYou)],
        });
        let change = screen.change_to(&next).unwrap();
        let bytes = serde_json::to_vec(&change).unwrap();
        screen
            .apply(serde_json::from_slice(&bytes).unwrap())
            .unwrap();
        assert_eq!(screen.fuel, next.fuel);
        assert!(screen.change_to(&next).is_none());
        next.fuel.clear();
        screen.apply(screen.change_to(&next).unwrap()).unwrap();
        assert!(screen.fuel.is_empty());
    }

    // The daemon and the screen can be of two releases for a while.
    #[test]
    fn an_item_reads_and_looks_as_before_without_the_newer_fields() {
        let old = serde_json::json!({
            "id": "n1",
            "kind": "permission",
            "from": "Rotate the keys",
            "text": "Run make keys",
            "reply": {
                "with": "one",
                "answers": [{"id": "allow_once", "label": "Allow once"}],
            },
            "since": 1,
            "seen": "1",
        });
        let need: Need = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(
            (need.held.as_ref(), need.care, need.until, need.failed),
            (None, false, None, false)
        );
        assert!(matches!(&need.reply, Reply::One { answers } if !answers[0].opens));
        assert_eq!(serde_json::to_value(&need).unwrap(), old);
    }

    #[test]
    fn a_model_name_cannot_add_terminal_commands_markup_or_a_price() {
        let read = |name: &str| {
            serde_json::from_value::<Model>(serde_json::json!({
                "family": "deepseek", "room": "ready", "name": name
            }))
            .unwrap()
        };
        for name in [
            "",
            "   ",
            "A\nB",
            "A\tB",
            "\x1b[31mFree",
            "\u{9b}2J",
            "ABC\u{202e}123",
            "A\u{200b}B",
            "**Free**",
            "<b>Free</b>",
            "[Free](link)",
            "DeepSeek$",
        ] {
            let model = read(name);
            assert_eq!(model.name, None, "{name:?}");
            assert_eq!(model.name(), "DeepSeek");
            assert_eq!(model.cost(), Cost::PerRequest);
        }
        let wide = "界".repeat(20);
        assert_eq!(read(&wide).name(), wide);
        let longer = read(&format!("A{wide}"));
        assert_eq!(longer.name(), format!("A{}…", "界".repeat(19)));
        assert_eq!(read(longer.name()), longer);
    }

    #[test]
    fn screens_and_daemons_can_update_in_either_order() {
        #[derive(Deserialize)]
        struct OldModel {
            family: Family,
            release: Option<String>,
            room: Room,
        }

        let old = r#"{"family":"deepseek","release":"deepseek/example","room":"ready"}"#;
        let mut model: Model = serde_json::from_str(old).unwrap();
        assert_eq!(model.name(), "DeepSeek");
        assert_eq!(model.cost(), Cost::PerRequest);

        model.name = Some("DeepSeek V3.2".into());
        model.cost = Some(Cost::PerRequest);
        let new = serde_json::to_string(&model).unwrap();
        let old_screen: OldModel = serde_json::from_str(&new).unwrap();
        assert_eq!(old_screen.family, Family::DeepSeek);
        assert_eq!(old_screen.release.as_deref(), Some("deepseek/example"));
        assert_eq!(old_screen.room, Room::Ready);
        let screen: Model = serde_json::from_str(&new).unwrap();
        assert_eq!(screen, model);
        assert_eq!(screen.name(), "DeepSeek V3.2");
    }

    fn session(id: &str, title: &str) -> Session {
        Session {
            id: id.into(),
            title: title.into(),
            client: Client::Claude,
            family: Some(Family::Opus),
            effort: Some(Effort::High),
            folder: "/src/api".into(),
            state: SessionState::Working,
            place: Place::Rex {
                group: "g".into(),
                tab: "t".into(),
                order: 0,
            },
            started: 1,
            updated: 2,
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
        }
    }

    // [sessions.count] [sessions.chapters]
    #[test]
    fn session_positions_ignore_output_and_title_guesses() {
        let mut s = session("a", "Fix the build");
        s.repository = Some("Orchard".into());
        let mut other = s.clone();
        other.id = "b".into();
        other.repository = Some("orchard".into());
        s.updated = 100;
        s.title = "[../bad] New summary for Library".into();
        assert!(s.list_key() < other.list_key());
        s.title = "[Web] New summary".into();
        assert!(s.list_key() > other.list_key());
        s.state = SessionState::Done;
        assert!(s.list_key() < other.list_key());
        other.state = SessionState::NeedsYou;
        assert!(s.list_key() > other.list_key());
        s.turn_end = Some(TurnEnd::Checking);
        assert_eq!(s.section(), SessionSection::Working);
        s.turn_end = Some(TurnEnd::Input);
        assert_eq!(s.section(), SessionSection::Idle);
        s.state = SessionState::WaitingForUsage { until: None };
        assert_eq!(s.section(), SessionSection::Working);
        s.repository = None;
        s.title.clear();
        assert_eq!(s.list_key().1, "api");
    }

    // [sessions.count] [sessions.open] [sessions.live] The state on the wire
    // describes a turn. The list also distinguishes a watch and a saved result.
    #[test]
    fn a_watch_and_a_saved_result_sort_separately_from_an_idle_prompt() {
        let mut s = session("a", "Update the build");
        s.state = SessionState::Done;
        assert_eq!(s.section(), SessionSection::Idle);
        assert!(!s.finished());
        let idle = s.clone();
        s.turn_end = Some(TurnEnd::Landing);
        assert_eq!(s.section(), SessionSection::Landing);
        assert!(idle.list_key() < s.list_key());
        let landing = s.clone();
        s.state = SessionState::Working;
        assert!(landing.list_key() < s.list_key());
        s.state = SessionState::NeedsYou;
        assert_eq!(s.section(), SessionSection::NeedsYou);
        let mut done = idle.clone();
        done.place = Place::Nowhere;
        assert!(done.finished());
        assert_eq!(done.section(), SessionSection::Done);
        assert!(s.list_key() < done.list_key() && done.list_key() < idle.list_key());
        done.state = SessionState::Closed;
        assert!(!done.finished());
        assert_eq!(done.section(), SessionSection::Closed);
    }

    fn chapter(session: &str, number: u32, title: &str) -> Chapter {
        Chapter {
            session: session.into(),
            number,
            title: title.into(),
            summary: "What happened.".into(),
            at: 3,
        }
    }

    #[test]
    fn update_notices_travel_in_both_directions_without_a_feed_upgrade() {
        // [screen.restart] An older service sends neither field.
        let mut home = Home::empty();
        let old = serde_json::to_value(&home).unwrap();
        assert!(old.get("update").is_none());
        for status in [
            serde_json::json!({"available":{"version":"1.2.3","command":"vapor update"}}),
            serde_json::json!({"installed":{"version":"1.2.3"}}),
            serde_json::json!("quiet"),
        ] {
            let mut with = old.clone();
            with["update"] = status.clone();
            let next: Home = serde_json::from_value(with).unwrap();
            let change = home.change_to(&next).expect("the update alone changed");
            let json = serde_json::to_value(change).unwrap();
            assert_eq!(json["update"], status);
            home.apply(serde_json::from_value(json).unwrap()).unwrap();
            assert!(home.change_to(&next).is_none());
        }
        assert!(serde_json::to_value(home).unwrap().get("update").is_none());
    }

    #[test]
    fn a_change_turns_one_screen_into_the_next() {
        let mut old = Home::empty();
        old.sessions = vec![session("a", "One"), session("b", "Two")];
        old.chapters = vec![chapter("a", 1, "Start"), chapter("b", 1, "Start")];
        let mut next = old.clone();
        next.rex = Rex::Connected;
        next.closed = 7;
        next.wake = Wake {
            mode: WakeMode::Unlocked,
            support: WakeSupport::Display,
        };
        next.recently_closed = 3;
        next.settings.confirmed = false;
        next.sessions = vec![session("a", "Renamed"), session("c", "Three")];
        next.chapters = vec![chapter("a", 1, "Start"), chapter("a", 2, "More")];

        let change = old.change_to(&next).expect("something changed");
        assert_eq!(change.gone, ["b"]);
        assert_eq!(change.sessions.len(), 2);
        assert_eq!(change.chapters, [chapter("a", 2, "More")]);
        assert!(change.usage.is_none());

        let line = serde_json::to_string(&HomeEvent::Change(Box::new(change))).unwrap();
        assert!(
            !line.contains("usage"),
            "an unchanged part must not travel: {line}"
        );
        let HomeEvent::Change(change) = serde_json::from_str(&line).unwrap() else {
            panic!()
        };
        old.apply(*change).unwrap();
        next.version = 1;
        assert_eq!(old, next);
        assert!(old.change_to(&next).is_none());
    }

    // [work.request] An omitted list keeps the work. An empty list removes it.
    #[test]
    fn work_alone_can_change_a_screen_in_either_direction() {
        let mut home = Home::empty();
        let empty = serde_json::to_value(&home).unwrap();
        assert!(empty.get("work").is_none());
        assert_eq!(serde_json::from_value::<Home>(empty).unwrap(), home);
        let mut next = home.clone();
        next.work.push(crate::work::Card {
            id: 1,
            owner: crate::work::Subject::Session("a".into()),
            title: "Prepare release".into(),
            status: "Waiting".into(),
            next: "Review changes".into(),
        });
        home.apply(home.change_to(&next).unwrap()).unwrap();
        assert_eq!(home.work, next.work);
        next.rex = Rex::Connected;
        let change = home.change_to(&next).unwrap();
        assert!(change.work.is_none());
        home.apply(change).unwrap();
        assert_eq!(home.work, next.work);
        next.work.clear();
        let change = home.change_to(&next).unwrap();
        let change = serde_json::to_value(change).unwrap();
        assert_eq!(change["work"], serde_json::json!([]));
        home.apply(serde_json::from_value(change).unwrap()).unwrap();
        assert!(home.work.is_empty());
        assert!(home.change_to(&next).is_none());
    }

    #[test]
    fn a_missing_change_is_noticed_and_changes_nothing() {
        let mut home = Home::empty();
        let before = home.clone();
        let late = HomeChange {
            version: 2,
            rex: Some(Rex::Connected),
            ..Default::default()
        };
        assert_eq!(home.apply(late), Err(Missed));
        assert_eq!(home, before);
    }

    #[test]
    fn requests_keep_their_wire_names() {
        let start = HomeRequest::Start {
            from: None,
            key: "k".into(),
            prompt: "Fix it".into(),
            choice: Choice {
                openrouter_model: None,
                target: Target::Model(Family::DeepSeek),
                effort: None,
                ultra: false,
                folder: Some("/src/api".into()),
                login: None,
            },
            instead_of: None,
        };
        let line = r#"{"do":"start","key":"k","prompt":"Fix it","choice":{"target":{"model":"deepseek"},"folder":"/src/api"}}"#;
        assert_eq!(serde_json::to_string(&start).unwrap(), line);
        // An earlier version saved choices like this one, without a login.
        assert_eq!(serde_json::from_str::<HomeRequest>(line).unwrap(), start);
        let mut wanted = start;
        if let HomeRequest::Start { instead_of, .. } = &mut wanted {
            *instead_of = Some(Choice {
                target: Target::Model(Family::Opus),
                ..Home::empty().choices.default
            });
        }
        let default = r#","instead_of":{"target":{"model":"opus"},"effort":"max"}}"#;
        let line = format!("{}{default}", line.strip_suffix('}').unwrap());
        assert_eq!(serde_json::to_string(&wanted).unwrap(), line);
        assert_eq!(serde_json::from_str::<HomeRequest>(&line).unwrap(), wanted);
        let answer = HomeRequest::Answer {
            need: "n".into(),
            seen: "s".into(),
            given: Given::One("allow_once".into()),
        };
        assert_eq!(
            serde_json::to_string(&answer).unwrap(),
            r#"{"do":"answer","need":"n","seen":"s","given":{"one":"allow_once"}}"#
        );
        let set = HomeRequest::Set {
            to: BTreeMap::from([(Setting::SwitchLogins, true), (Setting::ClaimResets, false)]),
            quality: None,
            local_model: None,
            confirm: true,
        };
        let line =
            r#"{"do":"set","to":{"claim-resets":false,"switch-logins":true},"confirm":true}"#;
        assert_eq!(serde_json::to_string(&set).unwrap(), line);
        assert_eq!(serde_json::from_str::<HomeRequest>(line).unwrap(), set);
        let set = HomeRequest::Set {
            to: BTreeMap::new(),
            quality: Some(Quality::Balanced),
            local_model: None,
            confirm: false,
        };
        let line = r#"{"do":"set","to":{},"quality":"balanced"}"#;
        assert_eq!(serde_json::to_string(&set).unwrap(), line);
        let set_local = HomeRequest::Set {
            to: BTreeMap::new(),
            quality: None,
            local_model: Some(LocalChoice::Use("muse-glimmer-1.5:30b".into())),
            confirm: false,
        };
        let line_local =
            r#"{"do":"set","to":{},"local_model":{"set":"use","model":"muse-glimmer-1.5:30b"}}"#;
        assert_eq!(serde_json::to_string(&set_local).unwrap(), line_local);
        assert_eq!(
            serde_json::from_str::<HomeRequest>(line_local).unwrap(),
            set_local
        );
        let run = HomeRequest::Run {
            client: Client::OpenCode,
            args: vec!["--model".into(), "a/b".into()],
            folder: "/src/api".into(),
        };
        let line =
            r#"{"do":"run","client":"opencode","args":["--model","a/b"],"folder":"/src/api"}"#;
        assert_eq!(serde_json::to_string(&run).unwrap(), line);
        assert_eq!(serde_json::from_str::<HomeRequest>(line).unwrap(), run);
        // An earlier screen names no app, and an earlier daemon sees nothing new without one.
        let show = |front| HomeRequest::Show {
            from: None,
            folder: None,
            front,
        };
        for (line, front) in [
            (r#"{"do":"show"}"#, false),
            (r#"{"do":"show","front":true}"#, true),
        ] {
            assert_eq!(serde_json::to_string(&show(front)).unwrap(), line);
            assert_eq!(
                serde_json::from_str::<HomeRequest>(line).unwrap(),
                show(front)
            );
        }
        let check = HomeRequest::Mission {
            id: "m".into(),
            act: MissionAct::CheckNow,
        };
        let line = r#"{"do":"mission","id":"m","act":"check_now"}"#;
        assert_eq!(serde_json::to_string(&check).unwrap(), line);
    }

    #[test]
    fn what_a_session_did_travels_by_itself_and_leaves_with_it() {
        let wire: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/home-recent-v1.json")).unwrap();
        let look: HomeRequest = serde_json::from_value(wire["look"].clone()).unwrap();
        let sessions = vec!["s0".into(), "s13".into()];
        let rows = vec!["s5".into()];
        assert_eq!(
            look,
            HomeRequest::Look {
                drafts: Vec::new(),
                sessions,
                rows,
                detail: false
            }
        );
        assert_eq!(serde_json::to_value(&look).unwrap(), wire["look"]);
        let event: HomeEvent = serde_json::from_value(wire["event"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&event).unwrap(), wire["event"]);

        let mut home = Home::empty();
        home.version = 1;
        home.sessions = vec![session("s0", "Fix the flaky upload test")];
        let HomeEvent::Change(change) = event else {
            panic!()
        };
        home.apply(*change).unwrap();
        let first = home.recent("s0").unwrap();
        let mut step = first.moments.last().unwrap().clone();
        assert!(!step.open);
        step.open = true;
        let marked = serde_json::to_value(&step).unwrap();
        assert_eq!(marked["open"], true);
        assert_eq!(serde_json::from_value::<Moment>(marked).unwrap(), step);
        for kind in [
            MomentKind::Asked,
            MomentKind::Said,
            MomentKind::Ran,
            MomentKind::Read,
            MomentKind::Edited,
            MomentKind::Used,
        ] {
            assert!(first.moments.iter().any(|m| m.kind == kind), "{kind:?}");
        }

        // Only the words that changed travel, and they replace the last ones.
        let mut next = home.clone();
        next.recent[0].seq += 1;
        next.recent[0].moments.pop();
        let change = home.change_to(&next).expect("something changed");
        assert_eq!(change.recent, next.recent[..1]);
        home.apply(change).unwrap();
        next.version += 1;
        assert_eq!(home, next);

        // A closed session isn't in the list, and keeps its words until the feed ends.
        next.sessions.clear();
        next.recent.remove(0);
        home.apply(home.change_to(&next).unwrap()).unwrap();
        assert!(home.recent("s0").is_none() && home.recent("s13").is_some());
    }

    #[test]
    fn what_a_session_is_doing_travels_apart_from_what_it_did() {
        let wire: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/home-recent-v1.json")).unwrap();
        let event: HomeEvent = serde_json::from_value(wire["live"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&event).unwrap(), wire["live"]);
        let HomeEvent::Change(change) = event else {
            panic!()
        };
        let mut home = Home::empty();
        home.sessions = vec![session("s0", "Fix the flaky upload test")];
        home.apply(*change).unwrap();
        let pull = |state, passed| Live::Pull {
            repo: None,
            number: 596,
            state,
            passed,
            checks: 7,
        };
        let lines = [
            Live::Steps {
                name: "review-sdk-plan".into(),
                done: 4,
                of: 8,
            },
            pull(PullState::Checking, 2),
            Live::Doing("Editing usage.rs".into()),
            Live::Beside(12),
        ];
        assert_eq!(home.live("s0"), lines);
        let moves = [Live::Changing(Changing::Login("claude:work".into()))];
        assert_eq!(home.live("s5"), moves);
        assert_eq!(home.live("s6"), [Live::Changing(Changing::Compacting)]);
        assert_eq!(home.live("s7"), [Live::Changing(Changing::Reopening)]);
        assert_eq!(home.live("s8"), []);

        // A line replaces the last one whole, and an empty one takes it away.
        let mut next = home.clone();
        next.live[0].live = vec![pull(PullState::Merged, 7)];
        next.live[1].live.clear();
        let change = home.change_to(&next).unwrap();
        assert_eq!(change.live, next.live[..2]);
        home.apply(change).unwrap();
        assert_eq!(home.live("s0"), [pull(PullState::Merged, 7)]);
        assert_eq!((home.live("s5"), home.live.len()), (&[][..], 3));

        // It leaves with its session.
        next = home.clone();
        next.sessions.clear();
        home.apply(home.change_to(&next).unwrap()).unwrap();
        assert_eq!(home.live("s0"), []);
    }

    /// An open screen stays with its old program when Vapor is updated.
    #[test]
    fn a_screen_passes_over_what_only_a_newer_daemon_knows() {
        let newer = serde_json::json!({"id": "s0", "live": [
            {"changing": "sleeping"},
            {"pull": {"number": 7, "state": "in_a_queue", "passed": 1, "checks": 2}},
            "resting",
            {"doing": "cargo test"},
        ]});
        let now: Now = serde_json::from_value(newer).unwrap();
        assert_eq!(now.live, [Live::Doing("cargo test".into())]);
    }

    #[test]
    fn a_mission_from_an_earlier_daemon_reads_and_one_without_fuel_says_nothing_of_it() {
        let earlier = r#"{"id":"m","title":"Docs","brief":"Write them.","folder":"/src/api","state":"resting","updated":9}"#;
        let mut mission: Mission = serde_json::from_str(earlier).unwrap();
        assert_eq!(mission.code, "");
        assert_eq!(
            (mission.fuel, mission.limit, mission.every),
            (None, None, None)
        );
        assert!(mission.models.is_empty());
        assert_eq!(serde_json::to_string(&mission).unwrap(), earlier);

        // Every change sends all missions, so what a mission used has to stay short.
        mission.fuel = Some(MissionFuel {
            week: 1_840,
            all: 12_690,
            ..MissionFuel::default()
        });
        mission.code = "api".into();
        let line = serde_json::to_string(&mission).unwrap();
        let added = r#","code":"api","fuel":{"week":1840,"all":12690}"#;
        assert_eq!(line.len(), earlier.len() + added.len());
        assert!(line.contains(added), "{line}");
        assert_eq!(serde_json::from_str::<Mission>(&line).unwrap(), mission);
        mission.fuel.as_mut().unwrap().gap = Some(Gap::Week);
        let line = serde_json::to_string(&mission).unwrap();
        assert!(line.contains(r#","gap":"week"}"#), "{line}");
        assert!(line.len() <= earlier.len() + 60, "{line}");
        assert_eq!(serde_json::from_str::<Mission>(&line).unwrap(), mission);
    }

    #[test]
    fn a_screen_passes_over_what_a_newer_daemon_adds() {
        let line = r#"{"change":{"version":1,"later":[{"session":"a","seq":1}],"gone":["b"]}}"#;
        let HomeEvent::Change(change) = serde_json::from_str(line).unwrap() else {
            panic!()
        };
        let mut home = Home::empty();
        home.sessions = vec![session("a", "One"), session("b", "Two")];
        home.apply(*change).unwrap();
        assert_eq!((home.version, home.sessions.len()), (1, 1));
    }

    #[test]
    fn changing_switching_wire_shape_is_stable() {
        let now = Now {
            id: "s0".into(),
            live: vec![Live::Changing(Changing::Switching)],
        };
        let encoded = serde_json::to_value(&now).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"id": "s0", "live": [{"changing": "switching"}]})
        );
        assert_eq!(serde_json::from_value::<Now>(encoded).unwrap(), now);
    }

    // [prompt.default] A saved order from a three-client release keeps its priorities.
    #[test]
    fn subscription_order_adds_grok_last_to_earlier_settings() {
        let read = |raw| serde_json::from_str::<SubscriptionOrder>(raw);
        let old = read(r#"["claude","antigravity","codex"]"#).unwrap();
        assert_eq!(
            old.clients().map(Client::name).as_slice(),
            ["Claude", "Antigravity", "Codex", "Grok"]
        );
        assert!(read(r#"["grok","codex","claude","antigravity"]"#).is_ok());
        assert!(read(r#"["grok","codex","claude"]"#).is_err());
        assert!(read(r#"["claude","codex","codex","grok"]"#).is_err());
        assert!(read(r#"["grok","codex","claude","opencode"]"#).is_err());
    }

    #[test]
    fn every_client_has_a_family() {
        for client in Client::ALL {
            assert!(Family::ALL.iter().any(|f| f.client() == client));
        }
    }
}
