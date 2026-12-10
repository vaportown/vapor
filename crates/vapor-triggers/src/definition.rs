// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A trigger's definition as a person writes it, and the checks it passes before the
//! daemon stores it.
//!
//! ```json
//! {
//!   "name": "build-finished",
//!   "on": [{ "id": "ended", "event": "session.ended",
//!            "match": { "data": { "exit_code": [0] } } }],
//!   "overlap": "coalesce",
//!   "do": [{ "emit": "build-finished" }, { "notify": "A build finished" }]
//! }
//! ```
//!
//! Parts of the design that are not built yet (schedules, checks, webhooks,
//! conditions, flow control, mission triggers, and the `wake`, `call`, `send`, and
//! `answer` actions) are refused by name, so a definition is never
//! stored with a part the daemon would ignore.

use serde_json::{Map, Value, json};
use vapor_events::Trust;
use vapor_events::registry::{FAMILIES, OPEN_FAMILIES, V1_ALIASES, lookup, open_family};

use crate::pattern;

/// The most sources and the most actions one trigger may name.
pub const MAX_SOURCES: usize = 8;
pub const MAX_ACTIONS: usize = 8;
/// The largest `data` an `emit` action may carry, in bytes of compact JSON.
pub const MAX_EMIT_DATA: usize = 4096;
/// The longest `notify` title, in characters.
pub const MAX_TITLE: usize = 200;
/// The most firings `parallel` may let run together.
pub const MAX_PARALLEL: u32 = 64;
/// The most arguments a `run` command has, its program included.
pub const MAX_ARGS: usize = 32;
/// The longest one argument of a `run` command may be, in bytes.
pub const MAX_ARG_BYTES: usize = 1024;
/// The longest a `run` command may be in all, in bytes of its arguments.
pub const MAX_ARGV_BYTES: usize = 4096;
/// How long a `run` command may take when its action names no timeout.
pub const DEFAULT_RUN_SECS: u32 = 60;
/// The longest timeout a `run` action may name.
pub const MAX_RUN_SECS: u32 = 600;
/// The longest prompt a `start` action may hold, in bytes.
pub const MAX_PROMPT_BYTES: usize = 8192;
/// The longest project folder a `start` action may name, in bytes.
pub const MAX_PROJECT_BYTES: usize = 1024;
/// The surfaces a `deliver` action may name. `present` is wherever the person is.
pub const SURFACES: &[&str] = &["present", "mac", "tui", "ios"];
/// The providers a `start` action may name; routing picks one when it names none.
pub const PROVIDERS: &[&str] = &["claude", "codex", "agy"];

/// What a firing does while an earlier firing of the same trigger has not finished
/// its actions.
// spec[impl trigger.overlap.policy]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overlap {
    /// Merge into the unfinished firing that has not started its command, which
    /// reports how many it merged; when every unfinished firing has started, the
    /// event becomes the one firing that waits for them.
    #[default]
    Coalesce,
    /// Record a suppressed firing with the reason, and do nothing else.
    Skip,
    /// Fire while fewer than this many are unfinished; past it, merge as
    /// `Coalesce` does. Up to this many commands of the trigger run at once.
    Parallel(u32),
}

impl Overlap {
    fn parse(value: &Value, limit: Option<&Value>) -> Result<Self, String> {
        let name = value
            .as_str()
            .ok_or("overlap is one of \"coalesce\", \"skip\", or \"parallel\"")?;
        let overlap = match name {
            "coalesce" => Self::Coalesce,
            "skip" => Self::Skip,
            "parallel" => {
                let n = limit
                    .and_then(Value::as_u64)
                    .filter(|n| (1..=u64::from(MAX_PARALLEL)).contains(n))
                    .ok_or("overlap \"parallel\" needs \"parallel\": a number from 1 to 64")?;
                return Ok(Self::Parallel(n as u32));
            }
            "queue" | "replace" | "steer" => {
                return Err(format!("overlap \"{name}\" is not built yet"));
            }
            other => return Err(format!("unknown overlap {other:?}")),
        };
        if limit.is_some() {
            return Err("\"parallel\" goes only with overlap \"parallel\"".into());
        }
        Ok(overlap)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coalesce => "coalesce",
            Self::Skip => "skip",
            Self::Parallel(_) => "parallel",
        }
    }
}

/// The event types one source selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Types {
    /// Exact registered names. A former name resolves to the names it stands for.
    Exact(Vec<&'static str>),
    /// Every type under a prefix, written `session.*` and kept as `session.`.
    Prefix(String),
    /// One type of an open family, such as `user.deploy-done`.
    Open(String),
}

impl Types {
    /// Resolves a source's `event` value, or says why it names no event type.
    // spec[impl trigger.match.unknown-type]
    pub fn parse(value: &str) -> Result<Self, String> {
        if let Some(stem) = value.strip_suffix(".*") {
            let prefix = format!("{stem}.");
            let known = !stem.is_empty()
                && (FAMILIES
                    .iter()
                    .flat_map(|f| f.types)
                    .any(|t| t.name.starts_with(&prefix))
                    || OPEN_FAMILIES.iter().any(|f| prefix.starts_with(f.prefix)));
            return if known {
                Ok(Self::Prefix(prefix))
            } else {
                Err(format!(
                    "no event type starts with {prefix}; run `vapor event types` to list them"
                ))
            };
        }
        if let Some((_, spec)) = lookup(value) {
            return Ok(Self::Exact(vec![spec.name]));
        }
        if let Some((_, targets)) = V1_ALIASES.iter().find(|(alias, _)| *alias == value) {
            return Ok(Self::Exact(targets.to_vec()));
        }
        if open_family(value).is_some() {
            return Ok(Self::Open(value.to_owned()));
        }
        Err(format!(
            "{value:?} is not an event type, a former name of one, or a user.<name> type; run `vapor event types` to list them"
        ))
    }

    pub fn covers(&self, event_type: &str) -> bool {
        match self {
            Self::Exact(names) => names.contains(&event_type),
            Self::Prefix(prefix) => event_type.starts_with(prefix.as_str()),
            Self::Open(name) => event_type == name,
        }
    }
}

/// Equality on envelope fields and a pattern over `data`. Every part that is given
/// must match; a list matches when any of its values does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub subject: Vec<String>,
    pub source: Vec<String>,
    pub session: Vec<String>,
    pub mission: Vec<String>,
    pub harness: Vec<String>,
    pub project: Vec<String>,
    /// Trust marks to accept. A `legacy` event matches only when this names `legacy`.
    pub trust: Vec<Trust>,
    pub data: Option<Value>,
}

const ENVELOPE_FIELDS: &[&str] = &[
    "subject", "source", "session", "mission", "harness", "project",
];

impl Filter {
    fn parse(value: &Value) -> Result<Self, String> {
        let map = value
            .as_object()
            .ok_or("match is an object of envelope fields and a data pattern")?;
        let mut filter = Self::default();
        for (key, item) in map {
            match key.as_str() {
                "data" => {
                    pattern::check(item)?;
                    filter.data = Some(item.clone());
                }
                "trust" => {
                    for mark in strings(item, "match.trust")? {
                        filter.trust.push(Trust::parse(&mark).ok_or(
                            "match.trust takes internal, declared, detected, external, or legacy",
                        )?);
                    }
                }
                field if ENVELOPE_FIELDS.contains(&field) => {
                    let values = strings(item, field)?;
                    *filter.field_mut(field) = values;
                }
                other => return Err(format!("unknown match field {other:?}")),
            }
        }
        Ok(filter)
    }

    fn field_mut(&mut self, name: &str) -> &mut Vec<String> {
        match name {
            "subject" => &mut self.subject,
            "source" => &mut self.source,
            "session" => &mut self.session,
            "mission" => &mut self.mission,
            "harness" => &mut self.harness,
            _ => &mut self.project,
        }
    }

    fn field(&self, name: &str) -> &[String] {
        match name {
            "subject" => &self.subject,
            "source" => &self.source,
            "session" => &self.session,
            "mission" => &self.mission,
            "harness" => &self.harness,
            _ => &self.project,
        }
    }

    fn to_json(&self) -> Value {
        let mut map = Map::new();
        for field in ENVELOPE_FIELDS {
            let values = self.field(field);
            if !values.is_empty() {
                map.insert((*field).into(), json!(values));
            }
        }
        if !self.trust.is_empty() {
            let marks: Vec<&str> = self.trust.iter().map(|t| t.as_str()).collect();
            map.insert("trust".into(), json!(marks));
        }
        if let Some(data) = &self.data {
            map.insert("data".into(), data.clone());
        }
        Value::Object(map)
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One key of a JSON object. Kept out of line: every lookup in a definition goes
/// through it, and inlining the map search at each one costs binary size.
#[inline(never)]
pub fn field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key)
}

/// An error about the part of a definition at `at`, such as `on[0]`.
#[cold]
#[inline(never)]
fn fail(at: &str, message: &str) -> String {
    format!("{at}: {message}")
}

fn strings(value: &Value, at: &str) -> Result<Vec<String>, String> {
    let list = value
        .as_array()
        .filter(|list| !list.is_empty() && list.len() <= 64)
        .ok_or_else(|| fail(at, "is a list of 1 to 64 strings"))?;
    list.iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned)
                .ok_or_else(|| fail(at, "holds strings of 1 to 256 bytes"))
        })
        .collect()
}

/// One event source: the types it selects and what else an event must match.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// Names the source in each firing it causes.
    pub id: String,
    /// The `event` value as written.
    pub event: String,
    pub types: Types,
    pub filter: Filter,
}

/// One step of a trigger's action list.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Record a `user.<name>` event with this data, which other triggers can
    /// match. `event_type` is the full type, `user.` included.
    Emit {
        event_type: String,
        data: Option<Value>,
    },
    /// Record a notification with this title on the firing. Notification records
    /// and their delivery come later; until then the firing holds it.
    Notify { title: String },
    /// Show the notification the event is about on these surfaces: one delivery
    /// row per surface for the record's round. Valid only on `notification.*`
    /// events.
    Deliver { surfaces: Vec<String> },
    /// Run a command in the plugin sandbox with the event on standard input.
    Run {
        /// The program and its arguments, never a shell string.
        argv: Vec<String>,
        /// How long the command may take before it is stopped.
        timeout_secs: u32,
        /// Whether the daemon may run the command again when it cannot tell whether
        /// an earlier attempt finished.
        safe_to_repeat: bool,
    },
    /// Start a session through the daemon's dispatch path, with the person's
    /// authority. The prompt is the definition's own text: nothing from the event
    /// is ever placed in it.
    Start {
        /// The prompt, as written.
        prompt: String,
        /// The absolute path of the folder the session starts in.
        project: String,
        /// One of [`PROVIDERS`], or `None` for routing's choice.
        provider: Option<String>,
    },
}

const LATER_ACTIONS: &[&str] = &["wake", "call", "send", "answer"];

/// Keys of a `start` action that are not built, and what to say about each.
const LATER_START_KEYS: &[(&str, &str)] = &[
    (
        "harness",
        "choosing a harness is not built yet; routing picks it",
    ),
    (
        "model",
        "choosing a model is not built yet; routing picks it",
    ),
    (
        "include_payload",
        "an event's content never reaches a started session's prompt",
    ),
];

/// Checks a `start` action's body: a fixed prompt, an absolute project folder
/// written in its plain form, and an optional provider.
fn parse_start(value: &Value, at: &str) -> Result<Action, String> {
    let map = value.as_object().ok_or_else(|| {
        fail(
            at,
            "start is an object such as {\"prompt\": \"...\", \"project\": \"/path\"}",
        )
    })?;
    for (key, why) in LATER_START_KEYS {
        if field(map, key).is_some() {
            return Err(fail(at, &format!("start.{key}: {why}")));
        }
    }
    if let Some(extra) = map
        .keys()
        .find(|k| !matches!(k.as_str(), "prompt" | "project" | "provider"))
    {
        return Err(fail(at, &format!("start takes no key {extra:?}")));
    }
    // Newlines and tabs only: an escape sequence in a prompt would reach the
    // session's terminal as input.
    let prompt = field(map, "prompt")
        .and_then(Value::as_str)
        .filter(|p| {
            !p.trim().is_empty() && !p.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
        })
        .ok_or_else(|| {
            fail(
                at,
                "start.prompt is text with no control characters but newlines and tabs",
            )
        })?;
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(fail(at, "start.prompt is at most 8192 bytes"));
    }
    // Kept free so a later version can add placeholders without changing what an
    // existing prompt says.
    if prompt.contains("{{") {
        return Err(fail(
            at,
            "start.prompt placeholders are not built yet: the prompt is used as written, so leave out {{",
        ));
    }
    let project = field(map, "project")
        .and_then(Value::as_str)
        .filter(|p| is_plain_absolute(p))
        .ok_or_else(|| {
            fail(
                at,
                "start.project is a folder's absolute path with no ., .., empty part, or trailing /",
            )
        })?;
    if project.len() > MAX_PROJECT_BYTES {
        return Err(fail(at, "start.project is at most 1024 bytes"));
    }
    let provider = match field(map, "provider") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .filter(|p| PROVIDERS.contains(p))
                .ok_or_else(|| fail(at, "start.provider is claude, codex, or agy"))?
                .to_owned(),
        ),
    };
    Ok(Action::Start {
        prompt: prompt.to_owned(),
        project: project.to_owned(),
        provider,
    })
}

/// An absolute path in its plain form: it starts at `/`, and no part is empty,
/// `.`, or `..`, so it names one folder without resolving anything. Links are
/// checked when the action runs.
fn is_plain_absolute(path: &str) -> bool {
    path == "/"
        || path
            .strip_prefix('/')
            .is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
            && !path.chars().any(char::is_control)
}

/// Checks a `run` action's command: an argument list within the limits, with no
/// control characters, so it is shown and passed exactly as written.
fn parse_argv(value: &Value, at: &str) -> Result<Vec<String>, String> {
    let list = value.as_array().ok_or_else(|| {
        fail(
            at,
            "run is a list of the program and its arguments, such as [\"./notify.sh\", \"--quiet\"], never a shell string",
        )
    })?;
    if list.is_empty() || list.len() > MAX_ARGS {
        return Err(fail(at, "run is a list of 1 to 32 arguments"));
    }
    let mut argv = Vec::with_capacity(list.len());
    for item in list {
        let arg = item
            .as_str()
            .filter(|a| !a.chars().any(char::is_control))
            .ok_or_else(|| {
                fail(
                    at,
                    "each run argument is a string with no control characters",
                )
            })?;
        if arg.len() > MAX_ARG_BYTES {
            return Err(fail(at, "each run argument is at most 1024 bytes"));
        }
        argv.push(arg.to_owned());
    }
    if argv[0].is_empty() {
        return Err(fail(at, "run names a program first"));
    }
    // A program name read as an option by whatever starts it could change how it
    // starts, the sandbox included: name a program in the folder as `./-x`.
    if argv[0].starts_with('-') {
        return Err(fail(
            at,
            "run's program does not begin with '-'; name one in the trigger's folder as ./-name",
        ));
    }
    if argv.iter().map(String::len).sum::<usize>() > MAX_ARGV_BYTES {
        return Err(fail(at, "a run command is at most 4096 bytes of arguments"));
    }
    Ok(argv)
}

impl Action {
    fn parse(value: &Value, at: &str) -> Result<Self, String> {
        let map = value
            .as_object()
            .ok_or_else(|| fail(at, "is an object such as {\"emit\": \"name\"}"))?;
        if let Some(kind) = LATER_ACTIONS.iter().find(|k| field(map, k).is_some()) {
            return Err(format!(
                "{at}: the {kind} action is not built yet; this daemon runs emit, notify, deliver, run, and start"
            ));
        }
        if let Some(start) = field(map, "start") {
            // The daemon knows whether it started a session, so a start is never
            // repeated and never left unknown.
            if field(map, "safe_to_repeat").is_some() {
                return Err(fail(
                    at,
                    "safe_to_repeat is for run: the daemon knows whether it started a session, so a start never runs twice",
                ));
            }
            if let Some(extra) = map.keys().find(|k| k.as_str() != "start") {
                return Err(fail(at, &format!("unknown key {extra:?}")));
            }
            return parse_start(start, at);
        }
        if let Some(surfaces) = field(map, "deliver") {
            if let Some(extra) = map.keys().find(|k| k.as_str() != "deliver") {
                return Err(fail(at, &format!("unknown key {extra:?}")));
            }
            let surfaces = strings(surfaces, at)
                .ok()
                .filter(|list| {
                    list.len() <= SURFACES.len()
                        && list
                            .iter()
                            .enumerate()
                            .all(|(i, s)| SURFACES.contains(&s.as_str()) && !list[..i].contains(s))
                })
                .ok_or_else(|| {
                    fail(
                        at,
                        "deliver is a list of surfaces, each once: present, mac, tui, or ios",
                    )
                })?;
            return Ok(Self::Deliver { surfaces });
        }
        let allowed: &[&str] = if field(map, "emit").is_some() {
            &["emit", "data"]
        } else if field(map, "notify").is_some() {
            &["notify"]
        } else if field(map, "run").is_some() {
            &["run", "timeout_secs", "safe_to_repeat"]
        } else {
            return Err(fail(
                at,
                "names no action; use emit, notify, deliver, run, or start",
            ));
        };
        if let Some(extra) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(fail(at, &format!("unknown key {extra:?}")));
        }
        if let Some(command) = field(map, "run") {
            let argv = parse_argv(command, at)?;
            let timeout_secs = match field(map, "timeout_secs") {
                None => DEFAULT_RUN_SECS,
                Some(value) => value
                    .as_u64()
                    .filter(|n| (1..=u64::from(MAX_RUN_SECS)).contains(n))
                    .ok_or_else(|| fail(at, "timeout_secs is a whole number from 1 to 600"))?
                    as u32,
            };
            let safe_to_repeat = match field(map, "safe_to_repeat") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(fail(at, "safe_to_repeat is true or false")),
            };
            return Ok(Self::Run {
                argv,
                timeout_secs,
                safe_to_repeat,
            });
        }
        if let Some(name) = field(map, "emit") {
            // `deploy-done` and `user.deploy-done` name the same event.
            let event_type = name
                .as_str()
                .map(|n| format!("user.{}", n.strip_prefix("user.").unwrap_or(n)))
                .filter(|t| open_family(t).is_some())
                .ok_or_else(|| {
                    fail(
                        at,
                        "emit names a user.<name> event: segments of a-z, 0-9, -, and _ joined by dots",
                    )
                })?;
            let data = match field(map, "data") {
                None => None,
                Some(Value::Object(data)) => {
                    let size = serde_json::to_vec(data).map_or(usize::MAX, |b| b.len());
                    if size > MAX_EMIT_DATA {
                        return Err(fail(at, "emit data is at most 4096 bytes"));
                    }
                    Some(Value::Object(data.clone()))
                }
                Some(_) => return Err(fail(at, "emit data is an object")),
            };
            return Ok(Self::Emit { event_type, data });
        }
        let title = map["notify"]
            .as_str()
            .filter(|t| {
                !t.trim().is_empty()
                    && t.chars().count() <= MAX_TITLE
                    && !t.chars().any(char::is_control)
            })
            .ok_or_else(|| fail(at, "notify is a title of 1 to 200 characters on one line"))?;
        Ok(Self::Notify {
            title: title.to_owned(),
        })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Emit { .. } => "emit",
            Self::Notify { .. } => "notify",
            Self::Deliver { .. } => "deliver",
            Self::Run { .. } => "run",
            Self::Start { .. } => "start",
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Emit {
                event_type,
                data: Some(data),
            } => json!({ "emit": event_type, "data": data }),
            Self::Emit {
                event_type,
                data: None,
            } => json!({ "emit": event_type }),
            Self::Notify { title } => json!({ "notify": title }),
            Self::Deliver { surfaces } => json!({ "deliver": surfaces }),
            Self::Run {
                argv,
                timeout_secs,
                safe_to_repeat,
            } => {
                let mut out = json!({ "run": argv, "timeout_secs": timeout_secs });
                if *safe_to_repeat {
                    out["safe_to_repeat"] = json!(true);
                }
                out
            }
            Self::Start {
                prompt,
                project,
                provider,
            } => {
                let mut start = json!({ "prompt": prompt, "project": project });
                if let Some(provider) = provider {
                    start["provider"] = json!(provider);
                }
                json!({ "start": start })
            }
        }
    }
}

/// Trigger and emit names: 1 to 64 of lowercase ASCII letters, digits, `-`, `_`,
/// and `.`, starting with a letter or digit.
pub fn is_name(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

/// A checked trigger definition.
// spec[impl trigger.definition+2]
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub name: String,
    /// One or more sources. Any one of them fires the trigger.
    pub on: Vec<Source>,
    /// One policy for firings that overlap.
    pub overlap: Overlap,
    /// One or more actions, run in order.
    pub actions: Vec<Action>,
    /// Whether the trigger may fire on events its own actions caused.
    pub reentrant: bool,
}

/// Top-level keys of parts that are not built yet, and what to say about each.
const LATER_KEYS: &[(&str, &str)] = &[
    ("mission", "mission triggers are not built yet"),
    ("when", "conditions are not built yet"),
    (
        "flow",
        "flow control (debounce, rate, max_age) is not built yet",
    ),
    (
        "catch_up",
        "catch-up belongs to schedules, which are not built yet",
    ),
    ("expires", "expiry is not built yet"),
    ("fires_left", "fire limits are not built yet"),
    (
        "include_payload",
        "payloads belong to webhooks, which are not built yet",
    ),
];

impl Definition {
    /// Checks a definition and returns it, or says what is wrong with it.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let map = value
            .as_object()
            .ok_or("a trigger definition is a JSON object")?;
        if field(map, "owner").is_some() {
            // spec[impl trigger.owner.from-token]
            return Err("owner is not part of a definition: it comes from the token that writes the trigger".into());
        }
        for (key, why) in LATER_KEYS {
            if field(map, key).is_some() {
                return Err(format!("{key}: {why}"));
            }
        }
        const KNOWN: &[&str] = &["name", "on", "overlap", "parallel", "do", "reentrant"];
        if let Some(extra) = map.keys().find(|k| !KNOWN.contains(&k.as_str())) {
            return Err(format!("unknown key {extra:?}"));
        }
        let name = map
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| is_name(n))
            .ok_or("name is 1 to 64 of a-z, 0-9, -, _, and ., starting with a letter or digit")?
            .to_owned();
        let sources = map
            .get("on")
            .and_then(Value::as_array)
            .filter(|l| (1..=MAX_SOURCES).contains(&l.len()))
            .ok_or("on is a list of 1 to 8 sources")?;
        let mut on: Vec<Source> = Vec::with_capacity(sources.len());
        for (i, source) in sources.iter().enumerate() {
            let parsed = parse_source(source, &format!("on[{i}]"))?;
            if on.iter().any(|s| s.id == parsed.id) {
                return Err(format!("on[{i}]: two sources are named {:?}", parsed.id));
            }
            on.push(parsed);
        }
        let overlap = match field(map, "overlap") {
            Some(value) => Overlap::parse(value, field(map, "parallel"))?,
            None if field(map, "parallel").is_some() => {
                return Err("\"parallel\" goes only with overlap \"parallel\"".into());
            }
            None => Overlap::default(),
        };
        let actions = map
            .get("do")
            .and_then(Value::as_array)
            .filter(|l| (1..=MAX_ACTIONS).contains(&l.len()))
            .ok_or("do is a list of 1 to 8 actions")?
            .iter()
            .enumerate()
            .map(|(i, a)| Action::parse(a, &format!("do[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        let reentrant = match field(map, "reentrant") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("reentrant is true or false".into()),
        };
        // A firing starts at most one session, and a session's own events never
        // fire the trigger that started it, so no trigger starts sessions in a loop.
        let starts = actions
            .iter()
            .filter(|a| matches!(a, Action::Start { .. }))
            .count();
        if starts > 1 {
            return Err(format!(
                "do holds {starts} start actions; a trigger starts at most one session"
            ));
        }
        // A delivery shows the notification an event is about, so every source
        // listens for notification events.
        if actions.iter().any(|a| matches!(a, Action::Deliver { .. }))
            && let Some(source) = on.iter().find(|s| !s.event.starts_with("notification."))
        {
            return Err(format!(
                "deliver acts on notification events; source {:?} listens for {}",
                source.id, source.event
            ));
        }
        if reentrant && starts > 0 {
            return Err(
                "reentrant cannot be true on a trigger that starts a session, so it never fires on its own sessions"
                    .into(),
            );
        }
        Ok(Self {
            name,
            on,
            overlap,
            actions,
            reentrant,
        })
    }

    /// Whether an action runs off the evaluator's pass: a command, or a session
    /// start. Such a trigger's firings stay unfinished while that action waits or
    /// runs, so its overlap policy decides what later events do.
    pub fn runs(&self) -> bool {
        self.actions
            .iter()
            .any(|a| matches!(a, Action::Run { .. } | Action::Start { .. }))
    }

    /// Whether an action acts with the person's authority each time the trigger
    /// fires: it runs a command or starts a session. Only the person writes,
    /// enables, or fires such a trigger.
    pub fn acts_as_person(&self) -> bool {
        self.actions
            .iter()
            .any(|a| matches!(a, Action::Run { .. } | Action::Start { .. }))
    }

    /// Whether an action starts a session.
    pub fn starts(&self) -> bool {
        self.actions
            .iter()
            .any(|a| matches!(a, Action::Start { .. }))
    }

    /// The commands the trigger runs, in action order.
    pub fn commands(&self) -> Vec<&[String]> {
        self.actions
            .iter()
            .filter_map(|a| match a {
                Action::Run { argv, .. } => Some(argv.as_slice()),
                _ => None,
            })
            .collect()
    }

    /// The definition as it is stored and shown: every part written out, defaults
    /// included.
    pub fn to_json(&self) -> Value {
        let on: Vec<Value> = self
            .on
            .iter()
            .map(|s| {
                let mut source = json!({ "id": s.id, "event": s.event });
                if !s.filter.is_empty() {
                    source["match"] = s.filter.to_json();
                }
                source
            })
            .collect();
        let mut out = json!({
            "name": self.name,
            "on": on,
            "overlap": self.overlap.as_str(),
            "do": self.actions.iter().map(Action::to_json).collect::<Vec<_>>(),
        });
        if let Overlap::Parallel(n) = self.overlap {
            out["parallel"] = json!(n);
        }
        if self.reentrant {
            out["reentrant"] = json!(true);
        }
        out
    }
}

fn parse_source(value: &Value, at: &str) -> Result<Source, String> {
    let map = value
        .as_object()
        .ok_or_else(|| fail(at, "is an object such as {\"event\": \"session.ended\"}"))?;
    for (key, what) in [
        ("schedule", "schedule"),
        ("check", "check"),
        ("endpoint", "webhook"),
    ] {
        if field(map, key).is_some() {
            return Err(fail(
                at,
                &format!("{what} sources are not built yet; this daemon runs event sources"),
            ));
        }
    }
    if let Some(extra) = map
        .keys()
        .find(|k| !matches!(k.as_str(), "id" | "event" | "match"))
    {
        return Err(fail(at, &format!("unknown key {extra:?}")));
    }
    let event = map
        .get("event")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                at,
                "event names an event type, such as session.ended or session.*",
            )
        })?
        .to_owned();
    let types = Types::parse(&event).map_err(|e| fail(at, &e))?;
    let id = match field(map, "id") {
        None => event.trim_end_matches(".*").to_owned(),
        Some(id) => id
            .as_str()
            .filter(|id| is_name(id))
            .ok_or_else(|| fail(at, "id is 1 to 64 of a-z, 0-9, -, _, and ."))?
            .to_owned(),
    };
    let filter = match field(map, "match") {
        None => Filter::default(),
        Some(m) => Filter::parse(m).map_err(|e| fail(at, &e))?,
    };
    Ok(Source {
        id,
        event,
        types,
        filter,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(value: Value) -> Result<Definition, String> {
        Definition::parse(&value)
    }

    // spec[verify trigger.definition+2]
    #[test]
    fn a_definition_binds_sources_to_actions_with_one_overlap_policy() {
        let parsed = def(json!({
            "name": "build-finished",
            "on": [
                {"id": "ended", "event": "session.ended", "match": {"data": {"exit_code": [0]}}},
                {"event": "harness.*"}
            ],
            "do": [{"emit": "build.finished", "data": {"n": 1}}, {"notify": "A build finished"}]
        }))
        .unwrap();
        assert_eq!(parsed.on.len(), 2);
        assert_eq!(parsed.on[1].id, "harness");
        assert_eq!(parsed.on[1].types, Types::Prefix("harness.".into()));
        assert_eq!(parsed.actions.len(), 2);
        assert_eq!(
            parsed.actions[0],
            Action::Emit {
                event_type: "user.build.finished".into(),
                data: Some(json!({"n": 1}))
            }
        );
        // spec[verify trigger.overlap.policy]
        assert_eq!(
            parsed.overlap,
            Overlap::Coalesce,
            "coalesce unless the person chose another"
        );
        // What is stored reads back as the same definition.
        assert_eq!(def(parsed.to_json()).unwrap(), parsed);
        let parallel = def(json!({
            "name": "p", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}],
            "overlap": "parallel", "parallel": 3
        }))
        .unwrap();
        assert_eq!(parallel.overlap, Overlap::Parallel(3));
        assert_eq!(def(parallel.to_json()).unwrap(), parallel);
        for missing in [
            json!({"name": "x", "on": [], "do": [{"notify": "x"}]}),
            json!({"name": "x", "on": [{"event": "session.ended"}], "do": []}),
            json!({"name": "x", "on": [{"event": "session.ended"}]}),
            json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}], "overlap": "skip", "parallel": 2}),
        ] {
            assert!(def(missing.clone()).is_err(), "{missing} must be refused");
        }
    }

    // spec[verify trigger.match.unknown-type]
    #[test]
    fn an_unknown_event_type_is_refused_and_a_former_name_or_user_name_resolves() {
        let err = def(
            json!({"name": "x", "on": [{"event": "session.exploded"}], "do": [{"notify": "x"}]}),
        )
        .unwrap_err();
        assert!(err.contains("not an event type"), "{err}");
        let err = Types::parse("nothing.*").unwrap_err();
        assert!(err.contains("no event type starts with nothing."), "{err}");
        assert_eq!(
            Types::parse("session_ended").unwrap(),
            Types::Exact(vec!["session.ended"])
        );
        assert!(
            Types::parse("task_lifecycle")
                .unwrap()
                .covers("session.titled")
        );
        // Any well-formed user.<name> is a type; a mistyped built-in name is not.
        let user = Types::parse("user.deploy-done").unwrap();
        assert!(user.covers("user.deploy-done") && !user.covers("user.deploy"));
        assert_eq!(
            Types::parse("user.*").unwrap(),
            Types::Prefix("user.".into())
        );
        for refused in ["sesion.ended", "user.", "user.Deploy", "user..x"] {
            assert!(Types::parse(refused).is_err(), "{refused}");
        }
        for bad in ["", "user.", "a..b", "Big"] {
            let action =
                json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"emit": bad}]});
            assert!(def(action).is_err(), "emit {bad:?}");
        }
    }

    #[test]
    fn parts_not_built_yet_are_refused_by_name() {
        let base = |extra: (&str, Value)| {
            let mut v =
                json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}]});
            v[extra.0] = extra.1;
            def(v).unwrap_err()
        };
        assert!(base(("when", json!({"hours": "22:00-07:00"}))).contains("not built yet"));
        assert!(base(("mission", json!("deps"))).contains("not built yet"));
        assert!(base(("owner", json!("core"))).contains("comes from the token"));
        assert!(base(("colour", json!(1))).contains("unknown key"));
        for action in ["wake", "call", "send"] {
            let err = def(
                json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{ action: "./x" }]}),
            )
            .unwrap_err();
            assert!(
                err.contains(&format!("the {action} action is not built yet")),
                "{err}"
            );
        }
        let err = def(
            json!({"name": "x", "on": [{"schedule": {"every": "1d"}}], "do": [{"notify": "x"}]}),
        )
        .unwrap_err();
        assert!(err.contains("schedule sources are not built yet"), "{err}");
        for overlap in ["queue", "replace", "steer"] {
            let err = def(json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}], "overlap": overlap}))
                .unwrap_err();
            assert!(err.contains("not built yet"), "{err}");
        }
    }

    fn run_action(action: Value) -> Result<Definition, String> {
        def(json!({"name": "r", "on": [{"event": "session.ended"}], "do": [action]}))
    }

    // spec[ref trigger.action.kinds+2]
    #[test]
    fn a_run_action_is_an_argument_list_within_its_limits() {
        let parsed = run_action(json!({"run": ["./notify.sh", "--quiet"]})).unwrap();
        assert_eq!(
            parsed.actions[0],
            Action::Run {
                argv: vec!["./notify.sh".into(), "--quiet".into()],
                timeout_secs: DEFAULT_RUN_SECS,
                safe_to_repeat: false,
            }
        );
        assert!(parsed.runs());
        assert_eq!(
            parsed.commands(),
            vec![&["./notify.sh".to_owned(), "--quiet".to_owned()][..]]
        );
        assert_eq!(
            def(parsed.to_json()).unwrap(),
            parsed,
            "it reads back the same"
        );
        let marked =
            run_action(json!({"run": ["x"], "timeout_secs": 600, "safe_to_repeat": true})).unwrap();
        assert_eq!(def(marked.to_json()).unwrap(), marked);
        assert!(matches!(
            marked.actions[0],
            Action::Run {
                timeout_secs: 600,
                safe_to_repeat: true,
                ..
            }
        ));
        // Each limit is refused with a message that names it.
        let refused = |action: Value| run_action(action).unwrap_err();
        for (action, says) in [
            (json!({"run": "./x.sh --flag"}), "never a shell string"),
            (json!({"run": []}), "1 to 32 arguments"),
            (json!({"run": vec!["a"; MAX_ARGS + 1]}), "1 to 32 arguments"),
            (json!({"run": [""]}), "names a program first"),
            (json!({"run": ["-D", "x"]}), "does not begin with '-'"),
            (json!({"run": ["-p"]}), "does not begin with '-'"),
            (json!({"run": ["a", 1]}), "no control characters"),
            (json!({"run": ["a\u{1b}[2J"]}), "no control characters"),
            (json!({"run": ["a\nb"]}), "no control characters"),
            (
                json!({"run": ["x".repeat(MAX_ARG_BYTES + 1)]}),
                "at most 1024 bytes",
            ),
            (
                json!({"run": vec!["x".repeat(1000); 5]}),
                "at most 4096 bytes",
            ),
            (json!({"run": ["x"], "timeout_secs": 0}), "1 to 600"),
            (
                json!({"run": ["x"], "timeout_secs": MAX_RUN_SECS + 1}),
                "1 to 600",
            ),
            (
                json!({"run": ["x"], "safe_to_repeat": "yes"}),
                "true or false",
            ),
            (json!({"run": ["x"], "shell": true}), "unknown key"),
        ] {
            let err = refused(action.clone());
            assert!(err.contains(says), "{action}: {err}");
        }
        let plain = run_action(json!({"notify": "x"})).unwrap();
        assert!(!plain.runs() && plain.commands().is_empty());
    }

    // A start action holds a fixed prompt, a plain absolute folder, and an optional
    // provider; every limit is refused with a message that names it, and so are the
    // keys this version does not build.
    // spec[ref trigger.action.kinds+2]
    #[test]
    fn a_start_action_is_a_fixed_prompt_and_a_plain_folder_within_its_limits() {
        let parsed = run_action(json!({"start": {"prompt": "Review the diff.\n\tThen stop.", "project": "/work/app", "provider": "codex"}})).unwrap();
        assert_eq!(
            parsed.actions[0],
            Action::Start {
                prompt: "Review the diff.\n\tThen stop.".into(),
                project: "/work/app".into(),
                provider: Some("codex".into()),
            }
        );
        assert!(parsed.runs() && parsed.acts_as_person() && parsed.starts());
        assert!(parsed.commands().is_empty());
        assert_eq!(
            def(parsed.to_json()).unwrap(),
            parsed,
            "it reads back the same"
        );
        let routed = run_action(json!({"start": {"prompt": "x", "project": "/"}})).unwrap();
        assert_eq!(def(routed.to_json()).unwrap(), routed);
        let refused = |action: Value| run_action(action).unwrap_err();
        let start = |body: Value| json!({ "start": body });
        for (action, says) in [
            (json!({"start": "/work"}), "start is an object"),
            (start(json!({"project": "/w"})), "start.prompt is text"),
            (
                start(json!({"prompt": " \n ", "project": "/w"})),
                "start.prompt is text",
            ),
            (
                start(json!({"prompt": "a\u{1b}[2J", "project": "/w"})),
                "no control characters",
            ),
            (
                start(json!({"prompt": "a\rb", "project": "/w"})),
                "no control characters",
            ),
            (
                start(json!({"prompt": "x".repeat(MAX_PROMPT_BYTES + 1), "project": "/w"})),
                "at most 8192 bytes",
            ),
            (
                start(json!({"prompt": "say {{event.title}}", "project": "/w"})),
                "placeholders are not built yet",
            ),
            (start(json!({"prompt": "x"})), "absolute path"),
            (
                start(json!({"prompt": "x", "project": "work/app"})),
                "absolute path",
            ),
            (
                start(json!({"prompt": "x", "project": "/work/../etc"})),
                "absolute path",
            ),
            (
                start(json!({"prompt": "x", "project": "/work/./app"})),
                "absolute path",
            ),
            (
                start(json!({"prompt": "x", "project": "/work//app"})),
                "absolute path",
            ),
            (
                start(json!({"prompt": "x", "project": "/work/app/"})),
                "absolute path",
            ),
            (
                start(json!({"prompt": "x", "project": "/work\napp"})),
                "absolute path",
            ),
            (
                start(
                    json!({"prompt": "x", "project": format!("/{}", "x".repeat(MAX_PROJECT_BYTES))}),
                ),
                "at most 1024 bytes",
            ),
            (
                start(json!({"prompt": "x", "project": "/w", "provider": "gpt"})),
                "claude, codex, or agy",
            ),
            (
                start(json!({"prompt": "x", "project": "/w", "harness": "claude:work"})),
                "start.harness: choosing a harness is not built yet",
            ),
            (
                start(json!({"prompt": "x", "project": "/w", "model": "opus"})),
                "start.model: choosing a model is not built yet",
            ),
            (
                start(json!({"prompt": "x", "project": "/w", "include_payload": true})),
                "never reaches",
            ),
            (
                start(json!({"prompt": "x", "project": "/w", "cwd": "/w"})),
                "start takes no key \"cwd\"",
            ),
            (
                json!({"start": {"prompt": "x", "project": "/w"}, "safe_to_repeat": true}),
                "never runs twice",
            ),
            (
                json!({"start": {"prompt": "x", "project": "/w"}, "timeout_secs": 5}),
                "unknown key",
            ),
        ] {
            let err = refused(action.clone());
            assert!(err.contains(says), "{action}: {err}");
        }
    }

    // One firing starts at most one session, and a trigger that starts one never
    // fires on that session's own events.
    #[test]
    fn a_trigger_starts_at_most_one_session_and_is_never_reentrant() {
        let start = json!({"start": {"prompt": "x", "project": "/w"}});
        let twice = def(json!({"name": "x", "on": [{"event": "session.ended"}],
            "do": [start.clone(), {"emit": "x.y"}, start.clone()]}))
        .unwrap_err();
        assert!(twice.contains("do holds 2 start actions"), "{twice}");
        let reentrant = def(json!({"name": "x", "on": [{"event": "session.ended"}],
            "do": [start.clone()], "reentrant": true}))
        .unwrap_err();
        assert!(
            reentrant.contains("reentrant cannot be true"),
            "{reentrant}"
        );
        def(json!({"name": "x", "on": [{"event": "session.ended"}], "do": [start, {"emit": "x.y"}]}))
            .unwrap();
        def(json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"emit": "x.y"}], "reentrant": true}))
            .unwrap();
    }

    #[test]
    fn names_titles_and_sources_are_checked() {
        for bad in ["", "Upper", "-lead", "has space", &"x".repeat(65)] {
            assert!(!is_name(bad), "{bad:?}");
        }
        assert!(is_name("deps-nightly.v2"));
        let long = "t".repeat(MAX_TITLE + 1);
        assert!(
            def(json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"notify": long}]}))
                .is_err()
        );
        assert!(
            def(
                json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"notify": "a\nb"}]})
            )
            .is_err()
        );
        let dup = json!({"name": "x", "on": [{"event": "session.ended"}, {"event": "session.ended"}], "do": [{"notify": "x"}]});
        assert!(def(dup).unwrap_err().contains("two sources"));
        let trust = json!({"name": "x", "on": [{"event": "session.ended", "match": {"trust": ["sure"]}}], "do": [{"notify": "x"}]});
        assert!(def(trust).unwrap_err().contains("match.trust takes"));
        let big = json!({"name": "x", "on": [{"event": "session.ended"}], "do": [{"emit": "e", "data": {"x": "y".repeat(MAX_EMIT_DATA)}}]});
        assert!(def(big).unwrap_err().contains("at most"));
    }

    #[test]
    fn deliver_names_surfaces_and_acts_only_on_notification_events() {
        let on = |event: &str, action: Value| {
            def(json!({"name": "d", "on": [{"event": event}], "do": [action]}))
        };
        let ok = on(
            "notification.opened",
            json!({"deliver": ["present", "mac"]}),
        )
        .unwrap();
        assert_eq!(
            ok.actions,
            vec![Action::Deliver {
                surfaces: vec!["present".into(), "mac".into()]
            }]
        );
        assert_eq!(Definition::parse(&ok.to_json()).unwrap(), ok);
        assert!(!ok.runs() && !ok.acts_as_person());
        assert!(on("notification.*", json!({"deliver": ["mac"]})).is_ok());
        for bad in [
            json!({"deliver": []}),
            json!({"deliver": ["pager"]}),
            json!({"deliver": ["mac", "mac"]}),
            json!({"deliver": "mac"}),
            json!({"deliver": ["mac"], "title": "x"}),
        ] {
            assert!(on("notification.opened", bad.clone()).is_err(), "{bad}");
        }
        let err = on("session.ended", json!({"deliver": ["mac"]})).unwrap_err();
        assert!(err.contains("notification events"), "{err}");
    }
}
