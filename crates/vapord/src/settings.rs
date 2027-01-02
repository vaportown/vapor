// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor does by itself, and where the person keeps each choice.

use crate::home::{self, No, Reply, models, sessions, usage};
use crate::state::{DaemonState, save_snapshot_atomic};
use serde_json::{Map, Value};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use vapor_core::strength;
use vapor_notify::{Need, Reason};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{HomeReply, ModelRow, Personal, Refusal, WakeMode};
use vapor_proto::settings::{
    LocalChoice, Quality, QualityRow, Row, Saved, Setting, Settings, SummaryReaders, Word,
};
use vapor_providers::judge::{ApprovalMode, ApprovalSettings};
use vapor_store::locks::Mutex;

#[derive(Debug, Default)]
pub(crate) struct Notes {
    writer: tokio::sync::Mutex<()>,
    pub(crate) hints_changed: tokio::sync::Notify,
    /// None before the first screen, empty after a successful read.
    reported: Mutex<Option<String>>,
}

fn disabled_by(setting: Setting, get: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    let name = match setting {
        Setting::ClaimResets => "VAPOR_AUTO_CLAIM_RESET",
        Setting::SwitchLogins => "VAPOR_AUTO_SWITCH_SLOT",
        Setting::RenewSignIns => "VAPOR_AUTO_RENEW_SIGN_IN",
        Setting::ApprovePermissions => "VAPOR_APPROVALS",
        Setting::Shepherd => "VAPOR_SHEPHERD",
        _ => return None,
    };
    let value = get(name)?;
    let on = if setting == Setting::ApprovePermissions {
        value.trim().is_empty() || ApprovalMode::parse(&value) == Some(ApprovalMode::Auto)
    } else {
        crate::auto_claim::enabled(Some(&value))
    };
    (!on).then(|| format!("{name} turns this off in the Vapor service."))
}

fn text(path: &Path) -> Result<Option<String>, String> {
    // A dangling link is a choice we can't read, not an absent file.
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        Ok(_) if !path.is_file() => Err("Check that it points to a regular file.".into()),
        Ok(_) => fs::read_to_string(path)
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

type Approvals = (bool, Map<String, Value>);

/// The queue keeps a record. A parser error can quote private text from the file.
fn json_error(error: serde_json::Error) -> String {
    let what = if error.is_data() {
        "setting value"
    } else {
        "JSON syntax"
    };
    format!(
        "Check the {what} at line {}, column {}.",
        error.line(),
        error.column()
    )
}

fn approvals(path: &Path) -> Result<Approvals, String> {
    let file = text(path)?;
    let fields = serde_json::from_str(file.as_deref().unwrap_or("{}")).map_err(json_error)?;
    let (settings, problems) = ApprovalSettings::resolve(file.as_deref().map(Ok), None);
    if !problems.is_empty() {
        return Err("Check the fields and use auto, review, or off for the mode.".into());
    }
    Ok((settings.mode == ApprovalMode::Auto, fields))
}

/// One read per file for the list, and only the file in question for a daemon decision.
struct Current<'a> {
    state: &'a DaemonState,
    env: fn(&str) -> Option<String>,
    saved: OnceCell<Result<Saved, String>>,
    approvals: OnceCell<Result<Approvals, String>>,
}

impl<'a> Current<'a> {
    fn new(state: &'a DaemonState) -> Self {
        Self {
            state,
            env: |name| std::env::var(name).ok(),
            saved: OnceCell::new(),
            approvals: OnceCell::new(),
        }
    }

    fn saved(&self) -> Result<&Saved, String> {
        self.saved
            .get_or_init(|| {
                let home = self.state.effective_home_dir();
                if cfg!(test) && home == crate::state::default_home_dir() {
                    return Ok(Saved::default());
                }
                text(&home.join(Saved::FILE))
                    .and_then(|file| match file {
                        Some(text) => serde_json::from_str(&text).map_err(json_error),
                        None => Ok(Saved::default()),
                    })
                    .map_err(|why| format!("Vapor couldn't read ~/{}. {why}", Saved::FILE))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn approvals(&self) -> Result<&Approvals, String> {
        self.approvals
            .get_or_init(|| {
                let home = self.state.effective_home_dir();
                if cfg!(test) && home == crate::state::default_home_dir() {
                    return Ok((true, Map::new()));
                }
                approvals(&ApprovalSettings::path(&home)).map_err(|why| {
                    format!("Vapor couldn't read ~/.config/vapor/approvals.json. {why}")
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn value(&self, setting: Setting) -> Result<(Option<bool>, Option<String>), String> {
        if let Some(why) = disabled_by(setting, self.env) {
            return Err(why);
        }
        self.stored(setting)
    }

    /// One warning covers every affected row. A dismissal holds until the problem changes.
    fn report(&self) {
        const KEY: &str = "settings-unreadable";
        let notes = &self.state.usage_notes().settings;
        let mut last = notes.reported.lock().unwrap_or_else(|e| e.into_inner());
        let why = [self.saved().err(), self.approvals().err()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        if last.as_ref() == Some(&why) {
            return;
        }
        let Ok(db) = self.state.vapor_store() else {
            return;
        };
        // Keep a dismissal across a daemon restart.
        if last.is_none()
            && !why.is_empty()
            && let Ok(Some(previous)) = db.newest_notification(KEY)
            && previous.content.body.as_ref() == Some(&why)
            && previous
                .life
                .resolution
                .is_some_and(|r| r.reason == Reason::Answered)
        {
            *last = Some(why);
            return;
        }
        if why.is_empty() {
            crate::claude_login::settle(self.state, KEY);
        } else {
            let title = "Vapor turned off the settings it couldn't read.".into();
            let mut item = crate::resets::item(None, title, why.clone(), None);
            item.need = Need::Error;
            crate::claude_login::tell(self.state, KEY, item);
        }
        // Try again on the next read if the store couldn't save the change.
        if let Ok(open) = db.unresolved_notification(KEY)
            && open.as_ref().and_then(|row| row.content.body.as_ref())
                == (!why.is_empty()).then_some(&why)
        {
            *last = Some(why);
        }
    }

    /// Summaries and Shepherd wait for first-run confirmation before starting.
    fn stored(&self, setting: Setting) -> Result<(Option<bool>, Option<String>), String> {
        let on = match setting {
            Setting::ApprovePermissions => self.approvals()?.0,
            Setting::QuestionHints => {
                let saved = self.saved()?;
                let on = saved.question_hints.unwrap_or_else(|| {
                    (self.env)("VAPOR_QUESTION_MODEL").as_deref() == Some("muse-glimmer-1.5")
                });
                let note = on
                    .then(|| {
                        saved
                            .local_model
                            .as_deref()
                            .filter(|m| vapor_providers::opencode::local::valid(m))
                            .map(|model| format!("Using {model} in local Ollama."))
                    })
                    .flatten();
                return Ok((Some(on), note));
            }
            Setting::LocalSummaries => {
                let saved = self.saved()?;
                let on = saved.local_summaries.unwrap_or(false);
                if !on {
                    return Ok((Some(false), None));
                }
                let Some(policy) = self.state.vapor_store().ok().and_then(|db| {
                    db.auto_summary_status(&self.state.host_id().0, DaemonState::now_secs())
                        .ok()
                }) else {
                    return Ok((Some(true), None));
                };
                if !policy.enabled {
                    return Ok((Some(true), None));
                }
                let note = if !policy
                    .fallbacks
                    .contains(&vapor_store::summaries::automatic::Fallback::Opencode)
                {
                    "Custom summary settings keep local Ollama inactive.".into()
                } else {
                    match saved
                        .local_model
                        .as_deref()
                        .filter(|m| vapor_providers::opencode::local::valid(m))
                    {
                        Some(model) => format!("Using {model} in local Ollama first."),
                        None => {
                            "Press L in Settings or run vapor local setup to pick a model.".into()
                        }
                    }
                };
                return Ok((Some(true), Some(note)));
            }
            Setting::SummarizeSessions => {
                let state = self.state;
                let unreadable = "Vapor couldn't read the summary setting in vapor.db.";
                let db = state.vapor_store().map_err(|_| unreadable)?;
                let (policy, issue) = db
                    .summary_setting(&state.host_id().0, DaemonState::now_secs())
                    .map_err(|_| unreadable)?;
                let on = (policy.revision() != 0).then_some(policy.enabled);
                let note = policy.enabled.then(|| match issue {
                    Some(reason) => summary_note(&reason),
                    None => summary_notice(&policy),
                });
                return Ok((on, note));
            }
            Setting::Shepherd => {
                let unreadable = "Vapor couldn't read the Shepherd mission in vapor.db.";
                let db = self.state.vapor_store().map_err(|_| unreadable)?;
                let missions = db.shepherd_missions().map_err(|_| unreadable)?;
                if missions.is_empty() {
                    return Ok((self.saved()?.shepherd_declined.then_some(false), None));
                }
                let active = missions
                    .iter()
                    .any(|m| m.status == vapor_proto::missions::Status::Active);
                return Ok((Some(active), None));
            }
            Setting::MissionScaling => {
                let saved = self.saved()?;
                return Ok((
                    saved.mission_scaling.or(saved.confirmed.map(|_| true)),
                    None,
                ));
            }
            Setting::OtherClients if !self.state.policy().allow_cross_provider => {
                return Err("The Vapor service only allows the same client.".into());
            }
            Setting::OtherClients => !self.state.usage_notes().same_client(),
            _ => return Ok((self.saved()?.is_on(setting), None)),
        };
        Ok((Some(on), None))
    }
}

fn summary_notice(policy: &vapor_store::summaries::automatic::Policy) -> String {
    if policy.allows_provider("grok") {
        if policy.daily_microfuel == u64::from(vapor_proto::home::SUMMARY_FUEL) * 1_000_000
            && policy.fallbacks == vapor_store::summaries::automatic::Fallback::SESSION_WRITERS
        {
            return SummaryReaders::IncludingGrokSessions.notice().into();
        }
        return format!("Includes Grok sessions. {}", summary_destinations(policy));
    }
    summary_destinations(policy)
}

fn summary_destinations(policy: &vapor_store::summaries::automatic::Policy) -> String {
    use vapor_store::summaries::automatic::Fallback;
    let cents = policy.daily_microfuel / 1_000_000;
    let unit = if cents == 1 { "cent" } else { "cents" };
    if policy.source == "claude" {
        return format!(
            "Text of Claude Code sessions goes to Claude, at most {cents} {unit} a day."
        );
    }
    if cents == u64::from(vapor_proto::home::SUMMARY_FUEL) {
        if policy.fallbacks.is_empty() {
            return SummaryReaders::Claude.notice().into();
        }
        if policy.fallbacks == Fallback::SESSION_WRITERS {
            return SummaryReaders::ClaudeCodexAntigravity.notice().into();
        }
        if policy.fallbacks == [Fallback::Opencode] {
            return format!(
                "Session text tries local Ollama first, then Claude, at most {cents} {unit} a day."
            );
        }
        if policy.fallbacks == Fallback::SESSION_WRITERS_WITH_LOCAL {
            return format!(
                "Session text tries local Ollama first, then Claude, Codex, or Antigravity, at most {cents} {unit} a day."
            );
        }
    }

    // Earlier versions let the person choose individual backups and a budget.
    let mut readers = String::from("Claude");
    for (index, fallback) in policy.fallbacks.iter().enumerate() {
        if policy.fallbacks.len() > 1 {
            readers.push(',');
        }
        readers.push_str(if index + 1 == policy.fallbacks.len() {
            " or "
        } else {
            " "
        });
        readers.push_str(match fallback {
            Fallback::Codex => "Codex",
            Fallback::Agy | Fallback::Helium => "Antigravity",
            Fallback::Opencode => "local OpenCode",
            Fallback::FlashZdr => "DeepSeek V4 Flash on Cohere via OpenRouter (paid, ZDR)",
        });
    }
    format!("Session text goes to {readers}, at most {cents} {unit} a day.")
}

fn summary_note(issue: &str) -> String {
    let reason = match issue {
        "budget" => "Too little of the daily budget remains.",
        "overrun" => "A summary cost more than its limit.",
        "estimate" => "The cost estimate is missing.",
        "turn-limit" => "The estimate exceeds the turn limit.",
        "price" => "Trail has no price for this model family.",
        "helium-price" => {
            "Trail has no price for Gemini Helium. Vapor can use another approved client or wait for a price."
        }
        "login" => "Vapor needs a ready Claude login.",
        "meter" => "Vapor needs a current usage reading.",
        "model" => "No login offers this model and effort.",
        "capacity" => "No idle login has enough usage left.",
        "agy-plan" => {
            "Vapor could not confirm an idle Antigravity login, its usage, and its Google AI Pro or Google AI Ultra plan."
        }
        "agy-profile" => {
            "Vapor could not confirm the default Antigravity login folder for summaries."
        }
        "agy-extensions" => {
            "Vapor could not rule out Antigravity plugins or hooks. Choose another summary client or check the login's settings."
        }
        "credits" => {
            "Vapor skips a Codex login that could spend paid credits, and no other login can write."
        }
        "unavailable" => "Vapor couldn't verify the last summary.",
        _ => "Vapor needs a completed turn.",
    };
    let retry = match issue {
        "budget" | "overrun" => "at 00:00 UTC",
        _ => "every minute",
    };
    format!("{reason} Vapor retries {retry}.")
}

pub(crate) fn is_on(state: &DaemonState, setting: Setting) -> bool {
    matches!(Current::new(state).value(setting), Ok((Some(true), _)))
}

/// A failed settings read must not silently disable a checkout's reserve.
pub(crate) fn shepherd_active(state: &DaemonState) -> Result<bool, String> {
    if is_disabled_by_env(Setting::Shepherd) {
        return Ok(false);
    }
    Current::new(state)
        .stored(Setting::Shepherd)
        .map(|(on, _)| on == Some(true))
}

pub(crate) fn local_model(state: &DaemonState) -> Option<String> {
    Current::new(state)
        .saved()
        .ok()
        .and_then(|s| s.local_model.clone())
        .filter(|m| vapor_providers::opencode::local::valid(m))
}

/// Reason when the daemon environment explicitly disables `setting`.
pub(crate) fn disabled_by_env_reason(setting: Setting) -> Option<String> {
    disabled_by(setting, |name| std::env::var(name).ok())
}

/// True when the daemon environment explicitly disables `setting`.
pub(crate) fn is_disabled_by_env(setting: Setting) -> bool {
    disabled_by_env_reason(setting).is_some()
}

pub(crate) fn report(state: &DaemonState) {
    Current::new(state).report();
}

/// A refusal in either file wins, including after an interrupted save.
pub(crate) fn restore_client_limit(state: &DaemonState) {
    let current = Current::new(state);
    let allowed = current
        .saved()
        .is_ok_and(|file| file.other_clients.unwrap_or(true));
    if !allowed {
        state.usage_notes().keep_same_client(true);
    }
}

#[cfg(test)]
pub(crate) fn read(state: &DaemonState) -> Settings {
    for_models(state, &models::read(state), &models::preferences(state))
}

/// Older versions stored the global effort in settings.json.
pub(crate) fn legacy_quality(state: &DaemonState) -> Option<Quality> {
    let current = Current::new(state);
    current.saved().ok().and_then(Saved::quality)
}

/// Keep awake and Keep unlocked, as the person left them.
pub(crate) fn wake(state: &DaemonState) -> WakeMode {
    let current = Current::new(state);
    current.saved().map_or(WakeMode::Automatic, Saved::wake)
}

pub(crate) fn for_models(state: &DaemonState, rows: &[ModelRow], personal: &Personal) -> Settings {
    list(&Current::new(state), rows, personal)
}

fn list(current: &Current<'_>, rows: &[ModelRow], personal: &Personal) -> Settings {
    let saved = personal
        .models
        .iter()
        .find(|model| Some(model.client()) == personal.home)
        .map(|&model| {
            let effort = personal
                .efforts
                .iter()
                .find_map(|(f, e)| (*f == model).then_some(*e));
            let mut start = Started::new(model, effort);
            start.ultra = personal.ultra.contains(&model).then_some(true);
            start
        });
    let value = personal.quality.unwrap_or_default();
    let (confirmed, later, fixed, local_model) = match current.saved() {
        Ok(file) => (
            file.confirmed.is_some(),
            personal.revision.is_empty() && matches!(file.model_quality, Some(Word::Later(_))),
            personal
                .error
                .as_ref()
                .or_else(|| personal.problems.values().next())
                .cloned(),
            file.local_model
                .clone()
                .filter(|m| vapor_providers::opencode::local::valid(m)),
        ),
        Err(why) => (false, false, Some(why), None),
    };
    let means = |quality| {
        let starts = rows.iter().filter_map(|row| {
            let model = personal
                .models
                .iter()
                .filter(|f| f.client() == row.client)
                .chain(strength::models(row.client))
                .find_map(|f| row.models.iter().find(|m| m.family == *f))?;
            let level = strength::initial(row.client, quality, &model.efforts);
            Some(Started::new(model.family, level))
        });
        strength::words(&starts.collect::<Vec<_>>())
    };
    let quality = QualityRow {
        value,
        fixed,
        best: means(Quality::Best),
        balanced: means(Quality::Balanced),
        saved: saved.map(|start| start.words()),
        note: later.then(|| LATER.to_owned()),
    };
    let rows = Setting::ALL
        .into_iter()
        .map(|setting| {
            let (on, note, fixed) = match current.value(setting) {
                Ok((on, note)) => (on.unwrap_or(!confirmed), note, None),
                Err(why) => (false, None, Some(why)),
            };
            Row {
                setting,
                on,
                note,
                fixed,
            }
        })
        .collect();
    Settings {
        confirmed,
        rows,
        quality: Some(quality),
        local_model,
    }
}

const LATER: &str = "This Vapor doesn't know the saved word, so it uses Best.";

fn failed(why: impl Into<String>) -> No {
    No::new(Refusal::Failed, why)
}

fn save(path: &Path, data: &impl serde::Serialize) -> Result<(), No> {
    save_snapshot_atomic(path, data).map_err(|error| {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        failed(format!("Vapor couldn't save {file}. {error}"))
    })
}

/// Reads the choice only once it can write, so the file ends with the last of two quick changes.
pub(crate) async fn save_wake(
    state: &DaemonState,
    chosen: impl FnOnce(&DaemonState) -> WakeMode + Send + 'static,
) -> Result<(), No> {
    #[cfg(test)]
    assert_ne!(state.effective_home_dir(), crate::state::default_home_dir());
    let _writer = state.usage_notes().settings.writer.lock().await;
    let state = state.clone();
    crate::blocking::run(move || {
        let current = Current::new(&state);
        let before = current.saved().map_err(failed)?;
        let mode = chosen(&state);
        let after = Saved {
            wake: (mode != WakeMode::Automatic).then_some(Word::Known(mode)),
            ..before.clone()
        };
        if after == *before {
            return Ok(());
        }
        save(&state.effective_home_dir().join(Saved::FILE), &after)
    })
    .await
    .map_err(|_| failed("Vapor couldn't save the settings. Try again."))?
}

#[derive(Default)]
struct Changes {
    saved: Option<Saved>,
    effort: Option<(String, Quality)>,
    summaries: Option<bool>,
    local_summaries: Option<bool>,
    other_clients: Option<bool>,
    shepherd: Option<bool>,
    approvals: bool,
    local_model_changed: bool,
}

/// The first run includes unchanged rows, including ones the service has turned off.
fn prepare(
    current: &Current<'_>,
    to: BTreeMap<Setting, bool>,
    quality: Option<Quality>,
    local_model: Option<LocalChoice>,
    confirm: bool,
) -> Result<Changes, No> {
    let state = current.state;
    let next_local = match local_model {
        Some(LocalChoice::Use(tag)) => {
            if !vapor_providers::opencode::local::valid(&tag) {
                return Err(failed(
                    "Choose offline Ollama weights with a valid model tag.",
                ));
            }
            Some(Some(tag))
        }
        Some(LocalChoice::Clear) => Some(None),
        None => None,
    };
    let mut changes = Changes::default();
    let mut fields = None;
    // Keep a refusal inherited from an older pool even though this switch
    // isn't on the first screen. A retry can also finish a partial save.
    let other_clients = to
        .get(&Setting::OtherClients)
        .copied()
        .or_else(|| (confirm && state.usage_notes().same_client()).then_some(false));
    if let Some(on) = other_clients {
        let before = current.saved().map_err(failed)?;
        if before.other_clients.unwrap_or(true) != on {
            let file = changes.saved.get_or_insert_with(|| before.clone());
            file.other_clients = Some(on);
        }
    }
    for (setting, on) in to {
        if let Some(why) = disabled_by(setting, current.env) {
            if on {
                return Err(failed(why));
            }
            continue;
        }
        let stored = current.stored(setting).map_err(failed)?.0;
        // An explicit choice must survive changes to the service environment.
        if stored == Some(on)
            && (setting != Setting::QuestionHints
                || current.saved().map_err(failed)?.question_hints.is_some())
        {
            continue;
        }
        match setting {
            Setting::OtherClients => changes.other_clients = Some(on),
            Setting::SummarizeSessions => changes.summaries = Some(on),
            Setting::LocalSummaries => {
                changes.local_summaries = Some(on);
                let before = current.saved().map_err(failed)?;
                changes
                    .saved
                    .get_or_insert_with(|| before.clone())
                    .set(setting, on);
            }
            Setting::Shepherd => {
                changes.shepherd = Some(on);
                // Before the first confirmation, off has to outlive this request
                // even when no mission exists to record a pause.
                if !on && !confirm && stored.is_none() {
                    let before = current.saved().map_err(failed)?;
                    if before.confirmed.is_none() {
                        changes
                            .saved
                            .get_or_insert_with(|| before.clone())
                            .shepherd_declined = true;
                    }
                }
            }
            Setting::ApprovePermissions => changes.approvals = true,
            _ => {
                let before = current.saved().map_err(failed)?;
                changes
                    .saved
                    .get_or_insert_with(|| before.clone())
                    .set(setting, on);
            }
        }
        // Older wrappers still read auto_followup. Leave a separate no alone
        // unless the person changed continuation.
        let (key, value) = match setting {
            Setting::ContinueTurns => ("auto_followup", Value::Bool(on)),
            Setting::ApprovePermissions => {
                let mode = if on {
                    ApprovalMode::Auto
                } else {
                    ApprovalMode::Off
                };
                ("mode", mode.as_str().into())
            }
            _ => continue,
        };
        let before = &current.approvals().map_err(failed)?.1;
        let file = fields.get_or_insert_with(|| before.clone());
        file.insert(key.into(), value);
    }
    if let Some(next_model) = next_local {
        let before = current.saved().map_err(failed)?;
        if before.local_model != next_model {
            let file = changes.saved.get_or_insert_with(|| before.clone());
            file.local_model = next_model;
            changes.local_model_changed = true;
        }
    }
    if confirm || quality.is_some() {
        let before = current.saved().map_err(failed)?;
        if let Some(value) = quality {
            let p = models::preferences(state);
            if let Some(why) = p.error.or_else(|| p.problems.into_values().next()) {
                return Err(failed(why));
            }
            if value != p.quality.unwrap_or_default() {
                changes.effort = Some((p.revision, value));
            }
            if before.model_quality.is_some() {
                changes
                    .saved
                    .get_or_insert_with(|| before.clone())
                    .model_quality = None;
            }
        }
        if confirm && before.confirmed.is_none() {
            let file = changes.saved.get_or_insert_with(|| before.clone());
            file.confirmed = Some(DaemonState::now_secs());
            file.shepherd_declined = false;
        }
    }
    // Don't discard a pool that became unreadable since startup.
    if changes.other_clients.is_some()
        && let Some(path) = state.state_path()
        && let Err(error) = crate::state::load_snapshot(path)
        && (error.kind() != ErrorKind::NotFound || path.is_symlink())
    {
        return Err(failed(
            "Vapor couldn't read pool.json. Check the file and try again.",
        ));
    }
    if let Some(fields) = fields
        && fields != current.approvals().map_err(failed)?.1
    {
        save(
            &ApprovalSettings::path(&state.effective_home_dir()),
            &fields,
        )?;
    }
    Ok(changes)
}

async fn change(
    state: &DaemonState,
    mut to: BTreeMap<Setting, bool>,
    quality: Option<Quality>,
    local_model: Option<LocalChoice>,
    confirm: bool,
) -> Reply {
    // A first-run answer can arrive from a screen opened before a policy
    // change. Refuse the entire edit before writing any of its settings.
    if to.iter().any(|(setting, on)| {
        *on && matches!(
            setting,
            Setting::ClaimResets
                | Setting::SwitchLogins
                | Setting::OtherClients
                | Setting::SummarizeSessions
                | Setting::SummarizeWithClaudeCodexAntigravity
                | Setting::SummarizeIncludingGrok
                | Setting::LocalSummaries
                | Setting::RenewSignIns
                | Setting::MissionScaling
                | Setting::Shepherd
                | Setting::ContinueTurns
        )
    }) || matches!(local_model, Some(LocalChoice::Use(_)))
    {
        crate::home::connections::logins(state)?;
    }
    // Reject conflicting answers before writing any part of the list.
    // Older screens also send confirm, so that alone cannot add readers.
    let mut approved = None;
    for (answer, readers) in [
        (
            Setting::SummarizeWithClaudeCodexAntigravity,
            SummaryReaders::ClaudeCodexAntigravity,
        ),
        (
            Setting::SummarizeIncludingGrok,
            SummaryReaders::IncludingGrokSessions,
        ),
    ] {
        if let Some(on) = to.remove(&answer) {
            if !on || to.insert(Setting::SummarizeSessions, true).is_some() {
                return Err(failed("Check the summary setting and try again."));
            }
            approved = Some(readers);
        }
    }
    let _writer = state.usage_notes().settings.writer.lock().await;
    let hints = to.contains_key(&Setting::QuestionHints);
    let local_requested = local_model.is_some();
    let reader = state.clone();
    let changes = crate::blocking::run(move || {
        prepare(&Current::new(&reader), to, quality, local_model, confirm)
    })
    .await
    .map_err(|_| failed("Vapor couldn't read the settings. Try again."))??;
    if changes.approvals {
        usage::items::refresh(state);
    }
    if let Some(on) = changes.other_clients {
        usage::set_same_client(state, !on).await?;
    }
    if approved.is_some() {
        sessions::save_summaries_with_local(state, approved, changes.local_summaries).await?;
    } else if let Some(on) = changes.summaries {
        sessions::save_summaries_with_local(
            state,
            on.then_some(SummaryReaders::Claude),
            changes.local_summaries,
        )
        .await?;
    }
    if let Some(on) = changes.local_summaries {
        sessions::sync_local_summaries(state, on).await?;
    }
    if let Some(on) = changes.shepherd {
        crate::home::missions::set_shepherd(state, on).await?;
    }
    // A failed config edit must not mark setup complete.
    if let Some((revision, quality)) = changes.effort {
        let edit = vapor_proto::home::DefaultEdit::Effort { quality };
        models::change_default(state, revision, edit)
            .await
            .map_err(|no| failed(no.1))?;
    }
    // If anything failed, ask again on the next visit.
    if let Some(saved) = changes.saved {
        let path = state.effective_home_dir().join(Saved::FILE);
        crate::blocking::run(move || save(&path, &saved))
            .await
            .map_err(|_| failed("Vapor couldn't save the settings. Try again."))??;
        if hints || changes.local_model_changed {
            state.usage_notes().settings.hints_changed.notify_waiters();
        }
    }
    if local_requested {
        models::refresh_opencode(state).await;
    }
    Ok(HomeReply::Done)
}

#[cfg(test)]
pub(crate) async fn set(state: &DaemonState, to: BTreeMap<Setting, bool>, confirm: bool) -> Reply {
    set_choices(state, to, None, None, confirm).await
}

pub(crate) async fn set_choices(
    state: &DaemonState,
    to: BTreeMap<Setting, bool>,
    quality: Option<Quality>,
    local_model: Option<LocalChoice>,
    confirm: bool,
) -> Reply {
    #[cfg(test)]
    assert_ne!(state.effective_home_dir(), crate::state::default_home_dir());
    // A dropped connection must not release the lock while a file is still being written.
    let state = state.clone();
    crate::spawn_background(async move {
        let result = change(&state, to, quality, local_model, confirm).await;
        home::touch(&state);
        result
    })
    .await
    .map_err(|_| failed("Vapor couldn't save the settings. Try again."))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use Setting::*;

    fn daemon(home: &Path) -> DaemonState {
        let pool = home.join(".config/vapor/pool.json");
        fs::create_dir_all(pool.parent().unwrap()).unwrap();
        DaemonState::load_or_new(Default::default(), Some(pool), None)
            .unwrap()
            .with_home_dir(home.to_owned())
    }

    // [settings.now] [settings.first-run]
    #[tokio::test]
    async fn a_stale_setup_cannot_enable_subscription_work() {
        let dir = crate::TempDir::new("settings-connections");
        let state = daemon(&dir);
        let before = read(&state);
        state.connections_only_for_test(true);
        let accepted = Setting::FIRST_RUN.map(|setting| (setting, true));
        assert!(set(&state, accepted.into(), true).await.is_err());
        state.connections_only_for_test(false);
        assert_eq!(read(&state), before);
        assert!(
            state
                .vapor_store()
                .unwrap()
                .shepherd_missions()
                .unwrap()
                .is_empty()
        );
    }

    // [settings.now] [settings.first-run]
    #[tokio::test]
    async fn question_hints_require_an_explicit_choice_and_survive_a_restart() {
        let dir = crate::TempDir::new("question-hints");
        let setting = Setting::named("question-hints").expect("optional setting");
        let state = daemon(&dir);
        assert!(!read(&state).row(setting).unwrap().on);
        assert!(Setting::FIRST_RUN.contains(&setting));
        let from_env = || {
            let mut current = Current::new(&state);
            current.env = |key| (key == "VAPOR_QUESTION_MODEL").then(|| "muse-glimmer-1.5".into());
            current.stored(setting).unwrap().0
        };
        assert_eq!(from_env(), Some(true));
        set(&state, [(setting, false)].into(), false).await.unwrap();
        assert_eq!(from_env(), Some(false));
        set(&state, [(setting, true)].into(), false).await.unwrap();
        let again = daemon(&dir);
        assert!(is_on(&again, setting));
        assert!(!read(&again).confirmed);
        let cancelled = again.usage_notes().settings.hints_changed.notified();
        set(&again, [(setting, false)].into(), false).await.unwrap();
        tokio::select! {
            biased;
            () = cancelled => (),
            () = std::future::ready(()) => panic!("outstanding hints should be cancelled"),
        }
        assert_eq!(from_env(), Some(false));
        assert!(!is_on(&daemon(&dir), setting));
    }

    // [missions.reserve] [settings.on] [settings.first-run]
    #[tokio::test]
    async fn automatic_extra_work_waits_for_setup_and_remembers_opt_out() {
        let dir = crate::TempDir::new("mission-scaling");
        let setting = Setting::MissionScaling;
        let state = daemon(&dir);
        assert!(read(&state).row(setting).unwrap().on);
        assert!(!is_on(&state, setting));
        fs::write(dir.join(Saved::FILE), r#"{"confirmed":8}"#).unwrap();
        let state = daemon(&dir);
        assert!(is_on(&state, setting));
        set(&state, [(setting, false)].into(), false).await.unwrap();
        assert!(!is_on(&state, setting));
        assert!(!read(&daemon(&dir)).row(setting).unwrap().on);
        set(&state, [(setting, true)].into(), false).await.unwrap();
        assert!(is_on(&daemon(&dir), setting));
        fs::write(dir.join(Saved::FILE), "{").unwrap();
        assert!(!is_on(&daemon(&dir), setting));
    }

    #[tokio::test]
    async fn settings_on_but_summaries_wait_for_the_person() {
        let dir = crate::TempDir::new("settings");
        let state = daemon(&dir);
        let first = read(&state);
        assert!(!first.confirmed);
        assert_eq!(first.rows.len(), Setting::ALL.len());
        for (row, setting) in first.rows.iter().zip(Setting::ALL) {
            assert_eq!(row.setting, setting);
            assert!(row.fixed.is_none());
            assert_eq!(
                row.on,
                !matches!(setting, QuestionHints | LocalSummaries | CloseFinished)
            );
            assert_eq!(
                is_on(&state, setting),
                !matches!(
                    setting,
                    SummarizeSessions
                        | Shepherd
                        | MissionScaling
                        | QuestionHints
                        | LocalSummaries
                        | CloseFinished
                )
            );
        }

        let keep = Setting::FIRST_RUN.map(|setting| (setting, true));
        set(&state, keep.into(), true).await.unwrap();
        let again = daemon(&dir);
        assert!(read(&again).confirmed);
        assert!(is_on(&again, SummarizeSessions));
        assert!(is_on(&again, MissionScaling));
        assert!(is_on(&again, Shepherd));
        assert!(!is_on(&again, CloseFinished));
        assert!(!ApprovalSettings::path(&dir).exists());
        let saved = fs::read_to_string(dir.join(Saved::FILE)).unwrap();
        assert!(Saved::read(Some(&saved)).unwrap().confirmed.is_some());
    }

    // [sessions.open] [settings.now]
    #[tokio::test]
    async fn closing_finished_sessions_is_an_independent_opt_in() {
        let dir = crate::TempDir::new("settings-finished");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        fs::write(&path, r#"{"confirmed":7,"focus-needs":false,"later":1}"#).unwrap();
        assert!(!is_on(&state, CloseFinished));
        for on in [true, false] {
            set(&state, [(CloseFinished, on)].into(), false)
                .await
                .unwrap();
            assert_eq!(is_on(&state, CloseFinished), on);
            let restored = read(&daemon(&dir));
            assert_eq!(restored.row(CloseFinished).unwrap().on, on);
            assert!(!restored.row(FocusNeeds).unwrap().on);
            let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(file["close-finished"], on);
            assert_eq!(file["confirmed"], 7);
            assert_eq!(file["later"], 1);
        }
        fs::write(&path, r#"{"close-finished":1}"#).unwrap();
        assert!(!is_on(&state, CloseFinished));
        assert!(
            set(&state, [(CloseFinished, true)].into(), false)
                .await
                .is_err()
        );
    }

    #[test]
    fn the_summary_notice_names_the_readers_and_the_shared_limit() {
        let notice = SummaryReaders::ClaudeCodexAntigravity.notice();
        assert!(notice.is_ascii() && notice.len() <= 80);
        for reader in ["Claude", "Codex", "Antigravity"] {
            assert!(notice.contains(reader));
        }
        let cents = vapor_proto::home::SUMMARY_FUEL;
        assert!(notice.contains(&format!("at most {cents} cents a day")));
    }

    #[tokio::test]
    async fn the_summary_answer_on_the_wire_identifies_the_notice() {
        let dir = crate::TempDir::new("summary-answer");
        let state = daemon(&dir);
        let send = |line| home::carry_out(&state, serde_json::from_str(line).unwrap());
        let notice = || {
            read(&state)
                .row(SummarizeSessions)
                .unwrap()
                .says()
                .to_owned()
        };
        let old = r#"{"do":"set","to":{"summarize-sessions":true},"confirm":true}"#;
        assert_eq!(send(old).await, HomeReply::Done);
        assert_eq!(notice(), SummaryReaders::Claude.notice());
        for invalid in [
            r#"{"do":"set","to":{"summarize-with-claude-codex-antigravity":false}}"#,
            r#"{"do":"set","to":{"summarize-with-claude-codex-antigravity":true,"summarize-sessions":false}}"#,
        ] {
            assert!(matches!(send(invalid).await, HomeReply::Refused { .. }));
            assert_eq!(notice(), SummaryReaders::Claude.notice());
        }
        let yes = r#"{"do":"set","to":{"summarize-with-claude-codex-antigravity":true}}"#;
        assert_eq!(send(yes).await, HomeReply::Done);
        assert_eq!(notice(), SummaryReaders::ClaudeCodexAntigravity.notice());
        let allowed = || {
            state
                .vapor_store()
                .unwrap()
                .auto_summary_status(&state.host_id().0, DaemonState::now_secs())
                .unwrap()
                .allows_provider("grok")
        };
        assert!(!allowed());
        for invalid in [
            r#"{"do":"set","to":{"summarize-including-grok":false}}"#,
            r#"{"do":"set","to":{"summarize-including-grok":true,"summarize-sessions":true}}"#,
            r#"{"do":"set","to":{"summarize-including-grok":true,"summarize-with-claude-codex-antigravity":true}}"#,
        ] {
            assert!(matches!(send(invalid).await, HomeReply::Refused { .. }));
            assert!(!allowed());
        }
        let include = r#"{"do":"set","to":{"summarize-including-grok":true}}"#;
        assert_eq!(send(include).await, HomeReply::Done);
        assert!(allowed());
        assert!(notice().contains("Grok"));
        let current = || {
            state
                .vapor_store()
                .unwrap()
                .auto_summary_status(&state.host_id().0, DaemonState::now_secs())
                .unwrap()
                .revision()
        };
        let accepted = current();
        assert_eq!(send(include).await, HomeReply::Done);
        assert_eq!(current(), accepted);
        assert_eq!(
            send(r#"{"do":"set","to":{"summarize-sessions":false}}"#).await,
            HomeReply::Done
        );
        assert!(!allowed());
        assert_eq!(send(old).await, HomeReply::Done);
        assert!(!allowed());
    }

    #[tokio::test]
    async fn only_an_answer_to_the_new_notice_allows_another_summary_reader() {
        use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
        let dir = crate::TempDir::new("summary-readers");
        let state = daemon(&dir);
        let policy = |state: &DaemonState| {
            state
                .vapor_store()
                .unwrap()
                .auto_summary_status(&state.host_id().0, DaemonState::now_secs())
                .unwrap()
        };
        let choices = Setting::FIRST_RUN.map(|setting| (setting, true));
        let readers = SummaryReaders::ClaudeCodexAntigravity;
        let notice = |state: &DaemonState| {
            read(state)
                .row(SummarizeSessions)
                .unwrap()
                .says()
                .to_owned()
        };
        // An older screen also confirms the whole list.
        set(&state, choices.into(), true).await.unwrap();
        assert_eq!(policy(&state).vendors(), [Claude]);
        assert_eq!(notice(&state), SummaryReaders::Claude.notice());
        set(&state, [(ClaimResets, false)].into(), false)
            .await
            .unwrap();
        assert_eq!(policy(&state).vendors(), [Claude]);

        let accepted = choices.map(|(setting, on)| (setting.answer(on, readers.notice()), on));
        set(&state, accepted.into(), true).await.unwrap();
        let approved = policy(&state);
        assert_eq!(approved.vendors(), [Claude, Codex, Antigravity]);
        assert_eq!(notice(&state), readers.notice());
        assert_eq!(
            (approved.daily_microfuel, approved.per_turn_microfuel),
            (20_000_000, 2_000_000)
        );
        drop(state);
        let state = daemon(&dir);
        set(&state, accepted.into(), true).await.unwrap();
        set(&state, choices.into(), true).await.unwrap();
        assert_eq!(policy(&state).revision(), approved.revision());
        assert_eq!(notice(&state), readers.notice());
        set(&state, [(SummarizeSessions, false)].into(), false)
            .await
            .unwrap();
        assert!(!policy(&state).enabled);
        assert!(policy(&state).fallbacks.is_empty());
        set(&state, [(SummarizeSessions, true)].into(), false)
            .await
            .unwrap();
        assert_eq!(policy(&state).vendors(), [Claude]);

        let db = state.vapor_store().unwrap();
        let custom = db
            .set_auto_summary(&state.host_id().0, "claude", 10, 1, 1)
            .unwrap();
        set(&state, accepted.into(), true).await.unwrap();
        assert_eq!(policy(&state).revision(), custom.revision());
        assert_eq!(
            notice(&state),
            "Text of Claude Code sessions goes to Claude, at most 10 cents a day."
        );
        use vapor_store::summaries::automatic::{Fallback, Settings};
        db.configure_summary_destinations(
            &state.host_id().0,
            Settings {
                source: "all",
                daily: 1,
                turn: 1,
                choice: Default::default(),
                expected_revision: Some(custom.revision()),
            },
            Some(&[Fallback::Codex]),
            DaemonState::now_secs(),
        )
        .unwrap();
        assert_eq!(
            notice(&state),
            "Session text goes to Claude or Codex, at most 1 cent a day."
        );
    }

    /// Someone who has had summaries for a while accepts the longer list of readers. Their running
    /// sessions began before that answer, and still get their titles and chapters: the worker
    /// leaves out every session that began before `since`.
    #[tokio::test]
    async fn second_look_more_readers_keep_the_sessions_that_are_being_summarized() {
        let dir = crate::TempDir::new("summary-readers-since");
        let state = daemon(&dir);
        let host = state.host_id().0.clone();
        let db = state.vapor_store().unwrap();
        let before = db.set_auto_summary(&host, "all", 20, 2, 1).unwrap();
        let notice = SummaryReaders::ClaudeCodexAntigravity.notice();
        let choices = Setting::FIRST_RUN.map(|setting| (setting.answer(true, notice), true));
        set(&state, choices.into(), true).await.unwrap();
        let after = db
            .auto_summary_status(&host, DaemonState::now_secs())
            .unwrap();
        assert_eq!(after.vendors().len(), 3);
        assert_eq!(after.since, before.since);
    }

    /// Second look at digest. The setup of 0.7.75 to 0.7.85 had "Claude Code only" chosen
    /// beforehand, with the limits of today. Whoever took it as it was then says yes to a sentence
    /// that names three readers and leaves out no session.
    #[tokio::test]
    async fn second_look_the_usual_yes_of_an_older_release_gets_what_the_new_sentence_says() {
        let dir = crate::TempDir::new("summary-older-yes");
        let state = daemon(&dir);
        let host = state.host_id().0.clone();
        let db = state.vapor_store().unwrap();
        let before = db.set_auto_summary(&host, "claude", 20, 2, 1).unwrap();
        // An older screen can confirm the list without naming the other readers.
        let old = Setting::FIRST_RUN.map(|setting| (setting, true));
        set(&state, old.into(), true).await.unwrap();
        let kept = db
            .auto_summary_status(&host, DaemonState::now_secs())
            .unwrap();
        assert_eq!(kept.revision(), before.revision());
        assert!(!kept.allows_provider("codex") && !kept.allows_provider("antigravity"));

        let notice = SummaryReaders::ClaudeCodexAntigravity.notice();
        let choices = Setting::FIRST_RUN.map(|setting| (setting.answer(true, notice), true));
        set(&state, choices.into(), true).await.unwrap();
        let policy = db
            .auto_summary_status(&host, DaemonState::now_secs())
            .unwrap();
        let sessions = ["claude", "codex", "antigravity"].map(|of| policy.allows_provider(of));
        assert_eq!((sessions, policy.vendors().len()), ([true; 3], 3));
        assert_eq!(policy.revision(), before.revision() + 1);
        assert_eq!(read(&state).row(SummarizeSessions).unwrap().says(), notice);
        // The Claude Code sessions that already run still get their chapters.
        assert_eq!(policy.since, 1);
    }

    /// Until that yes, the setting must not look as if it held for every session.
    #[tokio::test]
    async fn second_look_the_setting_says_that_only_claude_code_sessions_are_summarized() {
        let dir = crate::TempDir::new("summary-claude-code-only");
        let state = daemon(&dir);
        let db = state.vapor_store().unwrap();
        db.set_auto_summary(&state.host_id().0, "claude", 20, 2, 1)
            .unwrap();
        let settings = read(&state);
        let note = settings.row(SummarizeSessions).unwrap().says();
        assert_eq!(
            note,
            "Text of Claude Code sessions goes to Claude, at most 20 cents a day."
        );
    }

    #[test]
    fn summary_cost_delays_name_the_limit_and_the_retry_time() {
        for (issue, reason, retry) in [
            ("estimate", "missing", "every minute"),
            ("agy-plan", "Google AI Pro", "every minute"),
            ("helium-price", "Gemini Helium", "every minute"),
            ("agy-profile", "login folder", "every minute"),
            ("agy-extensions", "plugins or hooks", "every minute"),
            ("turn-limit", "exceeds", "every minute"),
            ("budget", "daily", "00:00 UTC"),
            ("overrun", "cost more", "00:00 UTC"),
            (
                "credits",
                "Vapor skips a Codex login that could spend paid credits, and no other login can write.",
                "every minute",
            ),
        ] {
            let note = summary_note(issue);
            assert!(note.contains(reason) && note.contains(retry), "{note}");
        }
    }

    #[tokio::test]
    async fn a_summary_delay_explains_the_retry_and_leaves_the_switch_editable() {
        let dir = crate::TempDir::new("summary-setting");
        let state = daemon(&dir);
        let db = state.vapor_store().unwrap();
        db.set_auto_summary(&state.host_id().0, "all", 20, 2, 1)
            .unwrap();
        let raw =
            vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
        raw.execute_batch(
            "UPDATE automatic_summary_options SET last_issue='price';
             INSERT INTO automatic_summary_queue(host,task,seq,due,queued)
             SELECT host,'task',1,120,60 FROM automatic_summaries;",
        )
        .unwrap();
        let settings = read(&state);
        let row = settings.row(SummarizeSessions).unwrap();
        assert!(row.on && row.fixed.is_none());
        assert_eq!(
            row.says(),
            "Trail has no price for this model family. Vapor retries every minute."
        );
        raw.execute_batch("DELETE FROM automatic_summary_queue")
            .unwrap();
        assert_eq!(
            read(&state).row(SummarizeSessions).unwrap().says(),
            SummaryReaders::Claude.notice()
        );
        set(&state, [(SummarizeSessions, false)].into(), false)
            .await
            .unwrap();
        let settings = read(&state);
        let row = settings.row(SummarizeSessions).unwrap();
        assert!(!row.on && row.note.is_none());
        assert_eq!(row.says(), SummarizeSessions.says());
    }

    #[tokio::test]
    async fn choosing_default_effort_keeps_saved_models_and_explicit_levels() {
        use vapor_proto::home::{Choice, Client, Effort, Family, HomeRequest, Target};

        let dir = crate::TempDir::new("settings-saved-model");
        let state = daemon(&dir);
        let start = |target, effort| Choice {
            openrouter_model: None,
            target,
            effort,
            ultra: false,
            folder: None,
            login: None,
        };
        let sonnet = start(Target::Model(Family::Sonnet), Some(Effort::Low));
        models::set_default(&state, sonnet).await.unwrap();
        let astra = start(Target::Model(Family::Astra), Some(Effort::High));
        models::set_default(&state, astra).await.unwrap();
        let row = read(&state).quality.unwrap();
        assert_eq!(row.value, Quality::Best);
        assert_eq!(row.saved.as_deref(), Some("Astra high"));
        assert_eq!(models::usual(&state, Family::Sonnet), Some(Effort::Low));

        // [prompt.default] A setting can never erase a personal choice.
        let best = HomeRequest::Set {
            to: BTreeMap::new(),
            quality: Some(Quality::Best),
            local_model: None,
            confirm: false,
        };
        assert_eq!(home::carry_out(&state, best).await, HomeReply::Done);
        assert_eq!(
            read(&state).quality.unwrap().saved.as_deref(),
            Some("Astra high")
        );
        assert_eq!(models::usual(&state, Family::Sonnet), Some(Effort::Low));
        let choices = models::choices(&state);
        // The last saved model and its own effort stay together.
        assert_eq!(
            choices.default,
            start(Target::Model(Family::Astra), Some(Effort::High))
        );
        let first = |client| vapor_core::choice::first_model(&choices, client);
        assert_eq!(first(Client::Claude), Family::Sonnet);

        // A change of other settings keeps what was saved.
        let mission = start(Target::Mission, None);
        models::set_default(&state, mission.clone()).await.unwrap();
        set(&state, [(ClaimResets, false)].into(), true)
            .await
            .unwrap();
        assert_eq!(models::choices(&state).default, mission);
        set_choices(
            &state,
            BTreeMap::new(),
            Some(Quality::Balanced),
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(models::choices(&state).default, mission);
        assert_eq!(models::usual(&state, Family::Opus), Some(Effort::Medium));
    }

    #[tokio::test]
    async fn quality_survives_restart_and_a_broken_file_refuses_even_the_default() {
        use vapor_proto::home::HomeRequest;

        let dir = crate::TempDir::new("settings-quality");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        let choose = |quality| HomeRequest::Set {
            to: BTreeMap::new(),
            quality: Some(quality),
            local_model: None,
            confirm: false,
        };
        let best = read(&state).quality.unwrap();
        assert_eq!(best.value, Quality::Best);
        assert!(best.fixed.is_none());
        assert_eq!(
            home::carry_out(&state, choose(Quality::Best)).await,
            HomeReply::Done
        );
        assert!(!path.exists());

        fs::write(&path, r#"{"later":42,"claim-resets":false}"#).unwrap();
        assert_eq!(
            home::carry_out(&state, choose(Quality::Balanced)).await,
            HomeReply::Done
        );
        drop(state);
        let state = daemon(&dir);
        let settings = read(&state);
        assert_eq!(settings.quality.unwrap().value, Quality::Balanced);
        assert!(!settings.confirmed);
        assert!(!is_on(&state, ClaimResets));
        let saved: Saved = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.rest["later"], 42);

        // A word from a later Vapor is only relevant without a defaults section.
        fs::write(dir.join(".config/vapor/config.toml"), "[update]\n").unwrap();
        fs::write(&path, r#"{"model-quality":"deepest","claim-resets":false}"#).unwrap();
        let row = read(&state).quality.unwrap();
        assert_eq!((row.value, row.fixed), (Quality::Best, None));
        assert_eq!(row.note.as_deref(), Some(LATER));
        assert!(!is_on(&state, ClaimResets));
        assert_eq!(
            home::carry_out(&state, choose(Quality::Best)).await,
            HomeReply::Done
        );
        let row = read(&state).quality.unwrap();
        assert_eq!((row.value, row.note), (Quality::Best, None));
        assert!(!is_on(&state, ClaimResets));

        let broken = r#"{"model-quality":"best""#;
        fs::write(&path, broken).unwrap();
        let reason = read(&state).quality.unwrap().fixed.unwrap();
        assert!(reason.contains("settings.json"));
        assert_eq!(
            home::carry_out(&state, choose(Quality::Best)).await,
            HomeReply::Refused {
                why: Refusal::Failed,
                say: reason
            }
        );
        assert_eq!(fs::read_to_string(path).unwrap(), broken);
    }

    #[tokio::test]
    async fn an_older_screen_can_confirm_switches_without_resetting_quality() {
        let dir = crate::TempDir::new("settings-older-screen");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        fs::write(&path, r#"{"model-quality":"balanced"}"#).unwrap();

        // Before Model quality, the screen sent only switches and confirmation.
        let old = r#"{"do":"set","to":{"claim-resets":false},"confirm":true}"#;
        let reply = home::carry_out(&state, serde_json::from_str(old).unwrap()).await;
        assert_eq!(reply, HomeReply::Done);
        drop(state);

        let state = daemon(&dir);
        let kept = read(&state);
        assert!(kept.confirmed);
        assert!(!kept.row(ClaimResets).unwrap().on);
        assert_eq!(kept.quality.unwrap().value, Quality::Balanced);

        // An explicit Best is different from leaving the choice out.
        set_choices(&state, BTreeMap::new(), Some(Quality::Best), None, false)
            .await
            .unwrap();
        let restored = read(&state);
        assert_eq!(restored.quality.unwrap().value, Quality::Best);
        assert_eq!(restored.rows, kept.rows);
        assert!(restored.confirmed);
    }

    // [screen.foot]
    #[tokio::test]
    async fn the_wake_choice_survives_a_restart_beside_the_other_settings() {
        use WakeMode::{Automatic, Awake, Unlocked};
        let dir = crate::TempDir::new("settings-wake");
        let path = dir.join(Saved::FILE);
        let state = daemon(&dir);
        assert_eq!(wake(&state), Automatic);
        save_wake(&state, |_| Automatic).await.unwrap();
        assert!(!path.exists(), "nobody chose anything");

        fs::write(&path, r#"{"later":42,"claim-resets":false}"#).unwrap();
        for mode in [Awake, Unlocked, Automatic, Unlocked] {
            save_wake(&state, move |_| mode).await.unwrap();
            let next = daemon(&dir);
            assert_eq!(wake(&next), mode);
            assert!(!is_on(&next, ClaimResets));
            let saved: Saved = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.rest["later"], 42);
        }
        set(&state, [(ClaimResets, true)].into(), false)
            .await
            .unwrap();
        assert_eq!(wake(&daemon(&dir)), Unlocked, "another setting changed");
    }

    // [screen.foot]
    #[tokio::test]
    async fn the_last_of_two_quick_wake_changes_is_saved() {
        let dir = crate::TempDir::new("settings-wake-order");
        let state = daemon(&dir);
        let chosen = std::sync::Arc::new(Mutex::new(WakeMode::Awake));
        let now = chosen.clone();
        let writer = state.usage_notes().settings.writer.lock().await;
        let saving = save_wake(&state, move |_| *now.lock().unwrap());
        tokio::pin!(saving);
        tokio::select! {
            biased;
            _ = &mut saving => panic!("another change is being saved"),
            () = std::future::ready(()) => {}
        }
        *chosen.lock().unwrap() = WakeMode::Unlocked;
        drop(writer);
        saving.await.unwrap();
        assert_eq!(wake(&daemon(&dir)), WakeMode::Unlocked);
    }

    // [screen.foot]
    #[tokio::test]
    async fn a_wake_choice_never_replaces_a_file_that_cannot_be_read() {
        let dir = crate::TempDir::new("settings-wake-broken");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        let broken = r#"{"wake":"awake""#;
        fs::write(&path, broken).unwrap();
        assert_eq!(wake(&state), WakeMode::Automatic);
        let No(why, say) = save_wake(&state, |_| WakeMode::Unlocked).await.unwrap_err();
        assert_eq!(why, Refusal::Failed);
        assert!(say.contains("settings.json"), "{say}");
        assert_eq!(fs::read_to_string(path).unwrap(), broken);
    }

    // [settings.on]
    #[tokio::test]
    async fn the_choices_stay_when_0_7_85_rewrites_the_pool_without_policy() {
        let dir = crate::TempDir::new("settings-rollback");
        let mut state = daemon(&dir);
        let pool = state.state_path().unwrap().to_owned();
        for on in [false, true] {
            set(&state, [(OtherClients, on)].into(), false)
                .await
                .unwrap();
            drop(state);

            // The old daemon writes just the snapshot when it saves a login.
            let snapshot = crate::state::load_snapshot(&pool).unwrap();
            save_snapshot_atomic(&pool, &snapshot).unwrap();
            state = daemon(&dir);
            assert_eq!(read(&state).row(OtherClients).unwrap().on, on);
            assert_eq!(state.usage_notes().same_client(), !on);

            // A running wrapper also looks in the next pool the daemon writes.
            state.persist().await.unwrap();
            let file: Value = serde_json::from_slice(&fs::read(&pool).unwrap()).unwrap();
            assert_eq!(file["policy"]["allow_cross_provider"], on);
        }
    }

    // [settings.on]
    #[tokio::test]
    async fn the_choices_stay_after_retrying_an_interrupted_save() {
        let dir = crate::TempDir::new("settings-retry-pool");
        let state = daemon(&dir);
        // The pool write finished before the service stopped.
        usage::set_same_client(&state, true).await.unwrap();
        drop(state);
        let again = daemon(&dir);
        assert!(!is_on(&again, OtherClients));
        set(&again, [(OtherClients, false)].into(), false)
            .await
            .unwrap();
        let pool = again.state_path().unwrap().to_owned();
        drop(again);
        fs::remove_file(pool).unwrap();
        assert!(!is_on(&daemon(&dir), OtherClients));
    }

    // [settings.on]
    #[tokio::test]
    async fn the_choices_from_0_7_85_stay_after_confirming_them() {
        for mode in ["review", "off"] {
            let dir = crate::TempDir::new("settings-upgrade");
            let old = daemon(&dir);
            let host = &old.host_id().0;
            let before = old
                .vapor_store()
                .unwrap()
                .set_auto_summary(host, "off", 0, 0, 1)
                .unwrap();
            let approvals = ApprovalSettings::path(&dir);
            let original = format!(r#"{{"mode":"{mode}","auto_followup":false}}"#);
            fs::write(&approvals, &original).unwrap();
            // The standalone pool of 0.7.85 included policy and handoffs.
            let pool = old.state_path().unwrap().to_owned();
            let stored = r#"{"accounts":[],"handoffs":[],"policy":{"allow_model_fallback":true,
                "allow_cross_provider":false,"frontier_sessions_per_account":2,"preferred_host":null}}"#;
            fs::write(&pool, stored).unwrap();
            drop(old);

            let state = daemon(&dir);
            let first = read(&state);
            assert!(!first.confirmed);
            for setting in [ApprovePermissions, SummarizeSessions, OtherClients] {
                let row = first.row(setting).unwrap();
                assert!(!row.on && row.fixed.is_none(), "{row:?}");
            }
            // A separate no to follow-ups still allows a retry after an error.
            assert!(first.row(ContinueTurns).unwrap().on);
            let keep = Setting::FIRST_RUN.map(|setting| (setting, first.row(setting).unwrap().on));
            set(&state, keep.into(), true).await.unwrap();
            drop(state);

            let again = daemon(&dir);
            let after = read(&again);
            assert!(after.confirmed);
            assert_eq!(after.rows, first.rows);
            assert_eq!(fs::read_to_string(approvals).unwrap(), original);
            assert_eq!(fs::read_to_string(&pool).unwrap(), stored);
            let snapshot = crate::state::load_snapshot(&pool).unwrap();
            save_snapshot_atomic(&pool, &snapshot).unwrap();
            assert!(!is_on(&daemon(&dir), OtherClients));
            let db = again.vapor_store().unwrap();
            let summary = db.auto_summary_status(&again.host_id().0, 2).unwrap();
            assert_eq!(summary.revision(), before.revision());
        }
    }

    #[tokio::test]
    async fn one_warning_survives_a_restart_and_clears_after_repair() {
        use vapor_proto::home::Given;

        let dir = crate::TempDir::new("settings-warning");
        let path = dir.join(Saved::FILE);
        let state = daemon(&dir);
        let invalid = r#"{"claim-resets":"private value"}"#;
        fs::write(&path, invalid).unwrap();
        let warning = |state: &DaemonState| {
            let mut needs = home::needs::read(state);
            let settings = read(state);
            assert_eq!(needs.len(), 1);
            let need = needs.remove(0);
            let why = settings.row(ClaimResets).unwrap().fixed.as_ref().unwrap();
            assert!(need.text.contains(why));
            assert!(need.text.contains(Saved::FILE));
            assert!(!need.text.contains("private value"));
            need
        };
        // Home reads the queue first. Posting the warning must wake the feed once.
        let mut wake = state.home_signal().subscribe();
        let first = warning(&state);
        assert!(wake.has_changed().unwrap());
        wake.borrow_and_update();
        assert_eq!(warning(&state), first);
        assert!(!wake.has_changed().unwrap());
        drop(wake);
        drop(state);
        let state = daemon(&dir);
        assert_eq!(warning(&state), first);
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        let approvals = ApprovalSettings::path(&dir);
        fs::write(&approvals, r#"{"mode":"unknown"}"#).unwrap();
        let both = warning(&state);
        assert_eq!(both.id, first.id);
        assert!(both.text.contains("approvals.json"));
        fs::remove_file(&approvals).unwrap();
        assert_eq!(warning(&state).text, first.text);
        fs::write(&path, "{}").unwrap();
        assert!(read(&state).row(ClaimResets).unwrap().on);
        assert!(home::needs::read(&state).is_empty());

        fs::write(&approvals, r#"{"mode":"unknown"}"#).unwrap();
        let asked = home::needs::read(&state).remove(0);
        assert!(asked.text.contains("approvals.json"));
        let dismiss = Given::One("dismiss".into());
        home::needs::answer(&state, asked.id, asked.seen, dismiss)
            .await
            .unwrap();
        assert!(home::needs::read(&state).is_empty());
        drop(state);
        let state = daemon(&dir);
        assert!(home::needs::read(&state).is_empty());
        assert!(!is_on(&state, ApprovePermissions));
        fs::write(&approvals, "{}").unwrap();
        assert!(home::needs::read(&state).is_empty());
        fs::write(&approvals, r#"{"mode":"unknown"}"#).unwrap();
        assert_eq!(home::needs::read(&state).len(), 1);
    }

    // [screen.person-only]
    #[tokio::test]
    async fn a_session_changes_no_setting_even_with_the_persons_token() {
        use crate::http::Peer;
        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;
        use vapor_proto::home::{ACT, HomeRequest};

        let dir = crate::TempDir::new("settings-person");
        let state = daemon(&dir);
        state.set_local_token("person".into());
        let pid = std::process::id();
        let session = vapor_proto::SessionId("fixture".into());
        state
            .register_wrapper(&session, Some(state.host_id()), pid)
            .await
            .unwrap();
        let (wrapper, agent) = state.tokens().issue(&session.0, "report").unwrap().unwrap();
        let change = HomeRequest::Set {
            to: [(ClaimResets, false)].into(),
            quality: Some(Quality::Balanced),
            local_model: None,
            confirm: true,
        };
        let app = crate::http::router(state.clone());
        for (peer, token, expected) in [
            (pid, agent.as_str(), StatusCode::FORBIDDEN),
            (pid, wrapper.as_str(), StatusCode::FORBIDDEN),
            (pid, "person", StatusCode::FORBIDDEN),
            (1, "person", StatusCode::OK),
        ] {
            let request = Request::post(ACT)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .extension(ConnectInfo(Peer::Process(peer)))
                .body(Body::from(serde_json::to_vec(&change).unwrap()))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                expected
            );
            let allowed = expected == StatusCode::OK;
            assert_eq!(read(&state).confirmed, allowed);
            assert_eq!(
                read(&state).quality.unwrap().value == Quality::Balanced,
                allowed
            );
            assert_eq!(is_on(&state, ClaimResets), !allowed);
            assert_eq!(dir.join(Saved::FILE).exists(), allowed);
        }
    }

    #[tokio::test]
    async fn a_broken_file_turns_off_only_its_settings_and_is_never_replaced() {
        let dir = crate::TempDir::new("settings-broken");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        fs::write(&path, "{").unwrap();
        let settings = read(&state);
        for row in settings.rows {
            // Before the first mission, this file can also hold a Shepherd opt-out.
            if Saved::default().is_on(row.setting).is_some() || row.setting == Shepherd {
                assert!(!row.on && !is_on(&state, row.setting));
                assert!(row.fixed.unwrap().contains("settings.json"));
            } else {
                assert!(row.on && row.fixed.is_none());
            }
        }
        assert!(
            set(&state, [(ClaimResets, true)].into(), true)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{");

        fs::write(&path, "{}").unwrap();
        let approvals = ApprovalSettings::path(&dir);
        let broken = r#"{"mode":"typo"}"#;
        fs::write(&approvals, broken).unwrap();
        assert!(!is_on(&state, ApprovePermissions));
        assert!(
            read(&state)
                .row(ApprovePermissions)
                .unwrap()
                .fixed
                .as_ref()
                .unwrap()
                .contains("approvals.json")
        );
        let change = [(ClaimResets, false), (ContinueTurns, false)];
        assert!(set(&state, change.into(), true).await.is_err());
        assert_eq!(fs::read_to_string(approvals).unwrap(), broken);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        assert!(!read(&state).confirmed);
    }

    #[tokio::test]
    async fn keeping_review_writes_nothing_and_changing_continuation_keeps_review() {
        let dir = crate::TempDir::new("settings-review");
        let state = daemon(&dir);
        let path = ApprovalSettings::path(&dir);
        let original = r#"{"mode":"review","timeout_secs":53,"auto_followup":false}"#;
        fs::write(&path, original).unwrap();
        let keep = [(ApprovePermissions, false), (ContinueTurns, true)];
        set(&state, keep.into(), false).await.unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!dir.join(Saved::FILE).exists());
        for on in [false, true] {
            set(&state, [(ContinueTurns, on)].into(), false)
                .await
                .unwrap();
            let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(file["mode"], "review");
            assert_eq!(file["timeout_secs"], 53);
            assert_eq!(file["auto_followup"], on);
            assert_eq!(is_on(&state, ContinueTurns), on);
        }
    }

    #[tokio::test]
    async fn an_unreadable_pool_stops_the_change_before_permissions_are_written() {
        let dir = crate::TempDir::new("settings-pool");
        let state = daemon(&dir);
        let pool = state.state_path().unwrap();
        fs::create_dir(pool).unwrap();
        let change = [(ApprovePermissions, false), (OtherClients, false)];
        assert!(set(&state, change.into(), true).await.is_err());
        assert!(!ApprovalSettings::path(&dir).exists());
        assert!(!dir.join(Saved::FILE).exists());
        assert!(!read(&state).confirmed);
        assert!(is_on(&state, OtherClients));
        fs::remove_dir(pool).unwrap();
        set(&state, change.into(), true).await.unwrap();
        let again = daemon(&dir);
        assert!(read(&again).confirmed);
        assert!(!is_on(&again, OtherClients));
        assert!(!is_on(&again, ApprovePermissions));
    }

    #[tokio::test]
    async fn settings_first_run_waits_for_the_summary_save_before_confirmation() {
        let dir = crate::TempDir::new("settings-retry");
        let state = daemon(&dir);
        // A previous no makes it possible to tell a failed save from a new suggestion.
        sessions::set_summaries(&state, false).await.unwrap();
        let raw =
            vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER refuse_summary BEFORE UPDATE ON automatic_summaries
             BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END",
        )
        .unwrap();
        let choices = Setting::FIRST_RUN.map(|setting| (setting, setting != ApprovePermissions));
        let quality = Some(Quality::Balanced);
        assert!(
            set_choices(&state, choices.into(), quality, None, true)
                .await
                .is_err()
        );
        drop(state);

        // The permissions file was saved first. The list must come back on restart.
        let state = daemon(&dir);
        let pending = read(&state);
        assert!(!pending.confirmed);
        assert_eq!(pending.quality.as_ref().unwrap().value, Quality::Best);
        assert!(!pending.row(ApprovePermissions).unwrap().on);
        assert!(!pending.row(SummarizeSessions).unwrap().on);
        raw.execute_batch("DROP TRIGGER refuse_summary").unwrap();
        set_choices(&state, choices.into(), quality, None, true)
            .await
            .unwrap();
        drop(state);

        let saved = read(&daemon(&dir));
        assert!(saved.confirmed);
        assert_eq!(saved.quality.as_ref().unwrap().value, Quality::Balanced);
        for (setting, on) in choices {
            assert_eq!(saved.row(setting).unwrap().on, on, "{setting:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settings_first_run_retries_quality_after_the_final_write_fails() {
        use std::os::unix::fs::symlink;
        use vapor_proto::home::HomeRequest;

        let dir = crate::TempDir::new("settings-quality-write");
        let profile = dir.join("profile");
        let path = profile.join(Saved::FILE);
        let state = daemon(&dir).with_home_dir(profile);
        let folder = path.parent().unwrap();
        fs::create_dir_all(folder.parent().unwrap()).unwrap();
        // Reading a new profile succeeds, but the missing directory behind the link
        // prevents the writer from creating its temporary file.
        symlink("shared", folder).unwrap();
        let change = HomeRequest::Set {
            to: [(ClaimResets, false)].into(),
            quality: Some(Quality::Balanced),
            local_model: None,
            confirm: true,
        };
        let HomeReply::Refused { why, say } = home::carry_out(&state, change.clone()).await else {
            panic!("accepted choices the daemon could not save");
        };
        assert_eq!(why, Refusal::Failed);
        assert!(say.contains("couldn't save config.toml"), "{say}");
        assert!(!path.exists());
        assert!(folder.is_symlink());

        fs::remove_file(folder).unwrap();
        fs::create_dir(folder).unwrap();
        let pending = read(&state);
        assert!(!pending.confirmed);
        assert!(pending.row(ClaimResets).unwrap().on);
        assert_eq!(pending.quality.unwrap().value, Quality::Best);
        assert_eq!(home::carry_out(&state, change).await, HomeReply::Done);
        let saved: Saved = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.model_quality, None);
        assert_eq!(read(&state).quality.unwrap().value, Quality::Balanced);
        assert_eq!(saved.claim_resets, Some(false));
        assert!(saved.confirmed.is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settings_first_run_waits_for_broken_links_to_be_repaired() {
        use std::os::unix::fs::symlink;

        let dir = crate::TempDir::new("settings-repair");
        let state = daemon(&dir);
        let settings = dir.join(Saved::FILE);
        let approvals = ApprovalSettings::path(&dir);
        let choices = Setting::FIRST_RUN.map(|setting| {
            (
                setting,
                !matches!(setting, ClaimResets | ApprovePermissions),
            )
        });
        symlink("choices", &settings).unwrap();
        symlink("permissions", &approvals).unwrap();
        for (link, setting) in [(&settings, ClaimResets), (&approvals, ApprovePermissions)] {
            let pending = read(&state);
            let row = pending.row(setting).unwrap();
            assert!(!row.on && row.fixed.is_some());
            assert_eq!(home::needs::read(&state).len(), 1);
            assert!(set(&state, choices.into(), true).await.is_err());
            assert!(!read(&state).confirmed);
            assert!(!is_on(&state, SummarizeSessions));
            assert!(link.is_symlink() && !link.exists());
            fs::write(link, "{}").unwrap();
        }
        assert!(home::needs::read(&state).is_empty());
        set(&state, choices.into(), true).await.unwrap();
        assert!(settings.is_symlink() && approvals.is_symlink());
        let saved = read(&daemon(&dir));
        assert!(saved.confirmed);
        for (setting, on) in choices {
            assert_eq!(saved.row(setting).unwrap().on, on);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn changing_clients_and_permissions_writes_through_relative_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = crate::TempDir::new("settings-links");
        let state = daemon(&dir);
        state.persist().await.unwrap();
        let pool = state.state_path().unwrap();
        let approvals = ApprovalSettings::path(&dir);
        fs::write(&approvals, r#"{"timeout_secs":42}"#).unwrap();
        let links = [(pool, "logins"), (approvals.as_path(), "permissions")];
        for (path, name) in links {
            fs::rename(path, path.with_file_name(name)).unwrap();
            symlink(name, path).unwrap();
        }
        let change = [(OtherClients, false), (ApprovePermissions, false)];
        set(&state, change.into(), false).await.unwrap();
        for (path, name) in links {
            assert_eq!(fs::read_link(path).unwrap(), Path::new(name));
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let file: Value = serde_json::from_slice(&fs::read(approvals).unwrap()).unwrap();
        assert_eq!(file["timeout_secs"], 42);
        let again = daemon(&dir);
        assert!(!is_on(&again, OtherClients));
        assert!(!is_on(&again, ApprovePermissions));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_changes_keep_the_link_and_unknown_fields() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = crate::TempDir::new("settings-link");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        let target = path.with_file_name("choices");
        fs::write(&target, r#"{"later":{"a":1}}"#).unwrap();
        symlink("choices", &path).unwrap();
        let first = set(&state, [(SwitchLogins, false)].into(), false);
        let second = set(&state, [(RenewSignIns, false)].into(), false);
        tokio::try_join!(first, second).unwrap();
        assert!(path.is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let file: Value = serde_json::from_slice(&fs::read(target).unwrap()).unwrap();
        assert_eq!(file["later"]["a"], 1);
        assert_eq!(file["switch-logins"], false);
        assert_eq!(file["renew-sign-ins"], false);
    }

    #[test]
    fn a_service_override_wins_without_replacing_the_persons_choice() {
        let dir = crate::TempDir::new("settings-service");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        let saved = r#"{"claim-resets":true,"switch-logins":true,"renew-sign-ins":true}"#;
        fs::write(&path, saved).unwrap();
        let approvals = ApprovalSettings::path(&dir);
        fs::write(&approvals, r#"{"mode":"auto"}"#).unwrap();

        let mut current = Current::new(&state);
        current.env = |name| match name {
            "VAPOR_APPROVALS" => Some("review".into()),
            _ => Some("0".into()),
        };
        let settings = list(&current, &[], &Personal::default());
        let overrides = [
            (ClaimResets, "VAPOR_AUTO_CLAIM_RESET"),
            (SwitchLogins, "VAPOR_AUTO_SWITCH_SLOT"),
            (RenewSignIns, "VAPOR_AUTO_RENEW_SIGN_IN"),
            (ApprovePermissions, "VAPOR_APPROVALS"),
            (Shepherd, "VAPOR_SHEPHERD"),
        ];
        for (setting, name) in overrides {
            let row = settings.row(setting).unwrap();
            assert!(!row.on);
            let why = row.fixed.as_deref().unwrap();
            assert!(why.contains(name));
            let Err(no) = prepare(&current, [(setting, true)].into(), None, None, false) else {
                panic!("accepted a change disabled by {name}");
            };
            assert_eq!(no.1, why);
        }

        // Keeping the list should save confirmation, never the service's temporary no.
        let keep = Setting::FIRST_RUN.map(|setting| (setting, settings.row(setting).unwrap().on));
        let changes = prepare(&current, keep.into(), None, None, true).unwrap();
        let mut file = changes.saved.unwrap();
        assert!(file.confirmed.take().is_some());
        // Save both choices as shown at confirmation. Neither has a
        // fixed service override, even when it matches the default.
        assert_eq!(file.question_hints.take(), Some(false));
        assert_eq!(file.mission_scaling.take(), Some(true));
        assert_eq!(file, Saved::read(Some(saved)).unwrap());
        assert_eq!(fs::read_to_string(approvals).unwrap(), r#"{"mode":"auto"}"#);
        current.env = |_| Some("on".into());
        let restored = list(&current, &[], &Personal::default());
        for (setting, _) in overrides {
            let row = restored.row(setting).unwrap();
            assert!(row.on && row.fixed.is_none());
        }
    }

    // [settings.first-run] [settings.on]
    #[tokio::test]
    async fn a_broken_settings_file_blocks_first_enable_but_not_pausing_a_shepherd_mission() {
        let dir = crate::TempDir::new("settings-shepherd-unreadable");
        let state = daemon(&dir);
        let file = dir.join(Saved::FILE);
        let db = state.vapor_store().unwrap();
        fs::write(&file, "{").unwrap();
        assert!(set(&state, [(Shepherd, true)].into(), false).await.is_err());
        assert!(db.shepherd_missions().unwrap().is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{");

        fs::write(&file, "{}").unwrap();
        set(&state, [(Shepherd, true)].into(), false).await.unwrap();
        fs::write(&file, "{").unwrap();
        assert!(read(&state).row(Shepherd).unwrap().on);
        set(&state, [(Shepherd, false)].into(), false)
            .await
            .unwrap();
        assert!(!read(&state).row(Shepherd).unwrap().on);
        assert_eq!(db.shepherd_missions().unwrap().len(), 1);
        assert_eq!(fs::read_to_string(file).unwrap(), "{");
    }

    // [settings.first-run] [settings.on]
    #[tokio::test]
    async fn shepherd_off_before_setup_survives_restart_and_keeping_the_list() {
        let dir = crate::TempDir::new("settings-shepherd-early-off");
        set(&daemon(&dir), [(Shepherd, false)].into(), false)
            .await
            .unwrap();
        let state = daemon(&dir);
        let first = read(&state);
        assert!(!first.confirmed);
        assert!(!first.row(Shepherd).unwrap().on);
        let keep = Setting::FIRST_RUN.map(|s| (s, first.row(s).unwrap().on));
        set(&state, keep.into(), true).await.unwrap();
        let db = state.vapor_store().unwrap();
        assert!(db.shepherd_missions().unwrap().is_empty());
        set(&state, [(Shepherd, true)].into(), false).await.unwrap();
        assert!(is_on(&state, Shepherd));
        assert_eq!(db.shepherd_missions().unwrap().len(), 1);
    }

    // [settings.first-run] [settings.on]
    #[tokio::test]
    async fn first_run_enables_shepherd_by_default_and_respects_opt_out_and_existing_mission() {
        let dir = crate::TempDir::new("settings-shepherd");
        let state = daemon(&dir);

        // Before confirmation, Shepherd is suggested on, and no mission exists yet.
        let before = read(&state);
        assert!(!before.confirmed);
        assert!(before.row(Shepherd).unwrap().on);
        assert!(!is_on(&state, Shepherd));
        assert!(
            state
                .vapor_store()
                .unwrap()
                .shepherd_missions()
                .unwrap()
                .is_empty()
        );

        // Confirming with Shepherd unchecked leaves it off and creates no mission.
        let opt_out = Setting::FIRST_RUN.map(|s| (s, s != Shepherd));
        set(&state, opt_out.into(), true).await.unwrap();
        let after_opt_out = read(&state);
        assert!(after_opt_out.confirmed);
        assert!(!after_opt_out.row(Shepherd).unwrap().on);
        assert!(
            state
                .vapor_store()
                .unwrap()
                .shepherd_missions()
                .unwrap()
                .is_empty()
        );

        // Turning Shepherd on creates one active default Shepherd mission in the home dir.
        set(&state, [(Shepherd, true)].into(), false).await.unwrap();
        assert!(is_on(&state, Shepherd));
        let missions = state.vapor_store().unwrap().shepherd_missions().unwrap();
        assert_eq!(missions.len(), 1);
        assert_eq!(missions[0].status, vapor_proto::missions::Status::Active);
        assert_eq!(
            missions[0].effort,
            Some(vapor_proto::missions::Shepherd::EFFORT)
        );
        let brief = &missions[0].brief;
        assert!(brief.contains("vapor shepherd sweep --github --json"));
        assert!(brief.contains("github.review"));
        assert!(brief.contains("at most five distinct PRs"));
        assert!(brief.contains("last PR"));
        assert!(brief.contains("next PR"));
        assert!(brief.contains("Never close"));

        // Turning Shepherd off pauses it; turning it back on resumes without duplicating.
        set(&state, [(Shepherd, false)].into(), false)
            .await
            .unwrap();
        assert!(!is_on(&state, Shepherd));
        assert_eq!(
            state.vapor_store().unwrap().shepherd_missions().unwrap()[0].status,
            vapor_proto::missions::Status::Paused
        );
        set(&state, [(Shepherd, true)].into(), false).await.unwrap();
        let after_resume = state.vapor_store().unwrap().shepherd_missions().unwrap();
        assert_eq!(after_resume.len(), 1);
        assert_eq!(after_resume[0].id, missions[0].id);
        assert_eq!(
            after_resume[0].status,
            vapor_proto::missions::Status::Active
        );

        // A fresh profile with an existing project Shepherd mission keeps it on confirmation.
        let dir2 = crate::TempDir::new("settings-shepherd-existing");
        let project = dir2.join("project");
        fs::create_dir_all(&project).unwrap();
        let state2 = daemon(&dir2);
        let db2 = state2.vapor_store().unwrap();
        let existing_folder = project
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let existing_key = crate::home::missions::shepherd_key(&existing_folder);
        let (existing, _) = db2
            .enable_default_shepherd(
                &state2.host_id().0,
                &existing_key,
                &existing_folder,
                "Custom project Shepherd brief",
                vapor_proto::missions::Shepherd::default(),
                100,
            )
            .unwrap();
        let keep_all = Setting::FIRST_RUN.map(|s| (s, true));
        set(&state2, keep_all.into(), true).await.unwrap();
        let all2 = db2.shepherd_missions().unwrap();
        assert_eq!(all2.len(), 1);
        assert_eq!(all2[0].id, existing.id);
        assert_eq!(all2[0].folder, existing_folder);
        assert_eq!(all2[0].brief, "Custom project Shepherd brief");
    }

    // [settings.first-run]
    #[tokio::test]
    async fn onboarding_shepherd_picks_available_client_model_when_codex_is_absent() {
        let dir = crate::TempDir::new("settings-shepherd-claude-only");
        let state = daemon(&dir);
        let signed_out_codex: vapor_proto::AccountRecord =
            serde_json::from_value(serde_json::json!({
                "id": "codex:out",
                "provider": "codex",
                "label": "Signed Out Codex",
                "host_id": state.host_id().0,
                "readiness": "signed_out",
                "active_sessions": 0,
                "active_frontier_sessions": 0,
                "supports_images": true
            }))
            .unwrap();
        let claude: vapor_proto::AccountRecord = serde_json::from_value(serde_json::json!({
            "id": "claude:only",
            "provider": "claude",
            "label": "Only Claude",
            "host_id": state.host_id().0,
            "readiness": "ready",
            "active_sessions": 0,
            "active_frontier_sessions": 0,
            "supports_images": true,
            "usage": {"observed_at_secs": 100, "groups": [], "earned_reset_available": false}
        }))
        .unwrap();
        state.upsert_account(signed_out_codex).await.unwrap();
        state.upsert_account(claude).await.unwrap();

        let keep_all = Setting::FIRST_RUN.map(|s| (s, true));
        set(&state, keep_all.into(), true).await.unwrap();
        let missions = state.vapor_store().unwrap().shepherd_missions().unwrap();
        assert_eq!(missions.len(), 1);
        assert_eq!(missions[0].models, vec![vapor_proto::home::Family::Sonnet]);
        assert_eq!(missions[0].effort, Some(vapor_proto::home::Effort::Low));
    }

    // [prompt.default] [settings.now] Local tasks do not use a subscription model.
    #[tokio::test]
    async fn local_model_setup_and_subscription_defaults_survive_each_other() {
        use vapor_proto::home::Family;
        let dir = crate::TempDir::new("settings-local-defaults");
        let state = daemon(&dir);
        let file = dir.join(".config/vapor/config.toml");
        fs::write(
            &file,
            "[defaults]\nhome='codex'\ncodex='sol'\nclaude='sonnet'\n",
        )
        .unwrap();
        let local = "muse-glimmer-1.5:30b";
        set_choices(
            &state,
            BTreeMap::new(),
            None,
            Some(LocalChoice::Use(local.into())),
            false,
        )
        .await
        .unwrap();
        set_choices(
            &state,
            BTreeMap::new(),
            Some(Quality::Balanced),
            None,
            false,
        )
        .await
        .unwrap();
        let again = daemon(&dir);
        assert_eq!(local_model(&again).as_deref(), Some(local));
        let p = models::preferences(&again);
        assert_eq!(p.models, [Family::Sonnet, Family::Sol]);
        assert_eq!(p.quality, Some(Quality::Balanced));
        set_choices(
            &again,
            BTreeMap::new(),
            None,
            Some(LocalChoice::Clear),
            false,
        )
        .await
        .unwrap();
        assert_eq!(models::preferences(&again), p);
    }

    #[tokio::test]
    async fn local_model_choice_validates_tags_persists_clears_and_notifies_hints() {
        let dir = crate::TempDir::new("settings-local-model");
        let state = daemon(&dir);
        assert_eq!(read(&state).local_model, None);
        assert_eq!(local_model(&state), None);

        for invalid in ["qwen3.5:cloud", "bad model", "", "/abs/path"] {
            let err = set_choices(
                &state,
                BTreeMap::new(),
                None,
                Some(LocalChoice::Use(invalid.into())),
                false,
            )
            .await
            .unwrap_err();
            assert_eq!(err.0, Refusal::Failed);
            assert_eq!(
                err.1,
                "Choose offline Ollama weights with a valid model tag."
            );
        }
        assert!(!dir.join(Saved::FILE).exists());

        let notified = state.usage_notes().settings.hints_changed.notified();
        set_choices(
            &state,
            [
                (QuestionHints, true),
                (SummarizeSessions, true),
                (LocalSummaries, true),
            ]
            .into(),
            None,
            Some(LocalChoice::Use("muse-glimmer-1.5:30b".into())),
            false,
        )
        .await
        .unwrap();
        tokio::select! {
            biased;
            () = notified => (),
            () = std::future::ready(()) => panic!("changing local_model should notify hints"),
        }

        let again = daemon(&dir);
        let current = read(&again);
        assert_eq!(current.local_model.as_deref(), Some("muse-glimmer-1.5:30b"));
        assert_eq!(local_model(&again).as_deref(), Some("muse-glimmer-1.5:30b"));
        assert_eq!(
            current.row(QuestionHints).unwrap().note.as_deref(),
            Some("Using muse-glimmer-1.5:30b in local Ollama.")
        );
        assert_eq!(
            current.row(LocalSummaries).unwrap().note.as_deref(),
            Some("Using muse-glimmer-1.5:30b in local Ollama first.")
        );

        let cleared_notify = again.usage_notes().settings.hints_changed.notified();
        set_choices(
            &again,
            BTreeMap::new(),
            None,
            Some(LocalChoice::Clear),
            false,
        )
        .await
        .unwrap();
        tokio::select! {
            biased;
            () = cleared_notify => (),
            () = std::future::ready(()) => panic!("clearing local_model should notify hints"),
        }

        let after_clear = read(&daemon(&dir));
        assert_eq!(after_clear.local_model, None);
        assert_eq!(local_model(&daemon(&dir)), None);
        assert_eq!(after_clear.row(QuestionHints).unwrap().note, None);
        assert_eq!(
            after_clear.row(LocalSummaries).unwrap().note.as_deref(),
            Some("Press L in Settings or run vapor local setup to pick a model.")
        );
    }

    #[tokio::test]
    async fn local_summaries_sync_opencode_fallback_when_summaries_are_on_or_off() {
        use vapor_store::summaries::automatic::Fallback;

        let dir = crate::TempDir::new("settings-local-summaries-sync");
        let state = daemon(&dir);
        let policy = |state: &DaemonState| {
            state
                .vapor_store()
                .unwrap()
                .auto_summary_status(&state.host_id().0, DaemonState::now_secs())
                .unwrap()
        };
        let notice = |state: &DaemonState| {
            read(state)
                .row(SummarizeSessions)
                .unwrap()
                .says()
                .to_owned()
        };

        // Turning LocalSummaries on while summaries are off does not enable summaries.
        set(&state, [(LocalSummaries, true)].into(), false)
            .await
            .unwrap();
        assert!(is_on(&state, LocalSummaries));
        assert!(!policy(&state).enabled);
        assert_eq!(read(&state).row(LocalSummaries).unwrap().note, None);

        // Turning SummarizeSessions on picks up the enabled LocalSummaries preference.
        set(&state, [(SummarizeSessions, true)].into(), false)
            .await
            .unwrap();
        assert!(policy(&state).enabled);
        assert_eq!(policy(&state).fallbacks, [Fallback::Opencode]);
        assert_eq!(
            read(&state).row(LocalSummaries).unwrap().note.as_deref(),
            Some("Press L in Settings or run vapor local setup to pick a model.")
        );
        assert_eq!(
            notice(&state),
            "Session text tries local Ollama first, then Claude, at most 20 cents a day."
        );

        // Turning LocalSummaries off removes Fallback::Opencode from vapor.db.
        set(&state, [(LocalSummaries, false)].into(), false)
            .await
            .unwrap();
        assert!(!is_on(&state, LocalSummaries));
        assert!(policy(&state).enabled);
        assert!(policy(&state).fallbacks.is_empty());
        assert_eq!(notice(&state), SummaryReaders::Claude.notice());

        // Enabling all three readers and then LocalSummaries adds Opencode alongside them.
        set(
            &state,
            [(SummarizeWithClaudeCodexAntigravity, true)].into(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(policy(&state).fallbacks, Fallback::SESSION_WRITERS);
        set(&state, [(LocalSummaries, true)].into(), false)
            .await
            .unwrap();
        assert_eq!(
            policy(&state).fallbacks,
            Fallback::SESSION_WRITERS_WITH_LOCAL
        );
        assert_eq!(
            notice(&state),
            "Session text tries local Ollama first, then Claude, Codex, or Antigravity, at most 20 cents a day."
        );
        // [settings.on] Opting in to another source preserves the approved readers.
        let before = policy(&state);
        assert!(!before.allows_provider("grok"));
        set(&state, [(SummarizeIncludingGrok, true)].into(), false)
            .await
            .unwrap();
        let included = policy(&state);
        assert!(included.allows_provider("grok"));
        assert_eq!(included.fallbacks, before.fallbacks);
        assert_eq!(included.revision(), before.revision() + 1);

        // Disabling LocalSummaries restores SESSION_WRITERS.
        set(&state, [(LocalSummaries, false)].into(), false)
            .await
            .unwrap();
        assert_eq!(policy(&state).fallbacks, Fallback::SESSION_WRITERS);
        assert_eq!(
            notice(&state),
            SummaryReaders::IncludingGrokSessions.notice()
        );
        assert!(policy(&state).allows_provider("grok"));

        // Enabling both SummarizeSessions and LocalSummaries in one request writes vapor.db once.
        set(&state, [(SummarizeSessions, false)].into(), false)
            .await
            .unwrap();
        assert!(!policy(&state).enabled);
        let rev_before = policy(&state).revision();
        set(
            &state,
            [(SummarizeSessions, true), (LocalSummaries, true)].into(),
            false,
        )
        .await
        .unwrap();
        let combined = policy(&state);
        assert!(combined.enabled);
        assert_eq!(combined.fallbacks, [Fallback::Opencode]);
        assert_eq!(combined.revision(), rev_before + 1);
        assert!(is_on(&state, LocalSummaries));

        // Enabling all readers and LocalSummaries together from off also writes vapor.db once.
        set(
            &state,
            [(SummarizeSessions, false), (LocalSummaries, false)].into(),
            false,
        )
        .await
        .unwrap();
        let rev_before_all = policy(&state).revision();
        set(
            &state,
            [
                (SummarizeWithClaudeCodexAntigravity, true),
                (LocalSummaries, true),
            ]
            .into(),
            false,
        )
        .await
        .unwrap();
        let combined_all = policy(&state);
        assert!(combined_all.enabled);
        assert_eq!(combined_all.fallbacks, Fallback::SESSION_WRITERS_WITH_LOCAL);
        assert_eq!(combined_all.revision(), rev_before_all + 1);
    }

    #[tokio::test]
    async fn connections_only_refuses_local_summaries_and_choosing_a_local_model() {
        let dir = crate::TempDir::new("settings-connections-local");
        let state = daemon(&dir);
        let before = read(&state);
        state.connections_only_for_test(true);

        assert!(
            set(&state, [(LocalSummaries, true)].into(), false)
                .await
                .is_err()
        );
        assert!(
            set_choices(
                &state,
                BTreeMap::new(),
                None,
                Some(LocalChoice::Use("qwen3.5:9b".into())),
                false,
            )
            .await
            .is_err()
        );
        assert!(!dir.join(Saved::FILE).exists());

        state.connections_only_for_test(false);
        assert_eq!(read(&state), before);

        // Existing choices can still be turned off or cleared while connections_only is active.
        set_choices(
            &state,
            [(LocalSummaries, true)].into(),
            None,
            Some(LocalChoice::Use("qwen3.5:9b".into())),
            false,
        )
        .await
        .unwrap();
        state.connections_only_for_test(true);
        assert!(
            set_choices(
                &state,
                BTreeMap::new(),
                None,
                Some(LocalChoice::Use("muse-glimmer-1.5:30b".into())),
                false,
            )
            .await
            .is_err()
        );
        set_choices(
            &state,
            [(LocalSummaries, false)].into(),
            None,
            Some(LocalChoice::Clear),
            false,
        )
        .await
        .unwrap();
        state.connections_only_for_test(false);
        assert!(!is_on(&state, LocalSummaries));
        assert_eq!(local_model(&state), None);
    }

    #[tokio::test]
    async fn local_summaries_note_reflects_summary_policy_state() {
        use vapor_store::summaries::automatic::{Choice, Settings};

        let dir = crate::TempDir::new("settings-local-summaries-note");
        let state = daemon(&dir);
        let host = state.host_id().0.clone();

        // 1. LocalSummaries on while summaries are off leaves note as None.
        set_choices(
            &state,
            [(LocalSummaries, true)].into(),
            None,
            Some(LocalChoice::Use("muse-glimmer-1.5:30b".into())),
            false,
        )
        .await
        .unwrap();
        let off_row = read(&state).row(LocalSummaries).unwrap().clone();
        assert!(off_row.on);
        assert_eq!(off_row.note, None);

        // 2. Summaries on with Claude-only scope or custom effort keep local Ollama inactive.
        let db = state.vapor_store().unwrap();
        let claude_only = db.set_auto_summary(&host, "claude", 20, 2, 1).unwrap();
        assert_eq!(
            read(&state).row(LocalSummaries).unwrap().note.as_deref(),
            Some("Custom summary settings keep local Ollama inactive.")
        );
        db.configure_auto_summary(
            &host,
            Settings {
                source: "all",
                daily: 20,
                turn: 2,
                choice: Choice {
                    model: "sonnet".into(),
                    effort: "medium".into(),
                },
                expected_revision: Some(claude_only.revision()),
            },
            2,
        )
        .unwrap();
        assert_eq!(
            read(&state).row(LocalSummaries).unwrap().note.as_deref(),
            Some("Custom summary settings keep local Ollama inactive.")
        );

        // 3. Summaries on with Fallback::Opencode report the saved model or setup guidance.
        set(&state, [(SummarizeSessions, false)].into(), false)
            .await
            .unwrap();
        assert_eq!(read(&state).row(LocalSummaries).unwrap().note, None);
        set(&state, [(SummarizeSessions, true)].into(), false)
            .await
            .unwrap();
        assert_eq!(
            read(&state).row(LocalSummaries).unwrap().note.as_deref(),
            Some("Using muse-glimmer-1.5:30b in local Ollama first.")
        );
        set_choices(
            &state,
            BTreeMap::new(),
            None,
            Some(LocalChoice::Clear),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            read(&state).row(LocalSummaries).unwrap().note.as_deref(),
            Some("Press L in Settings or run vapor local setup to pick a model.")
        );

        // Turning LocalSummaries off clears the note.
        set(&state, [(LocalSummaries, false)].into(), false)
            .await
            .unwrap();
        let disabled = read(&state).row(LocalSummaries).unwrap().clone();
        assert!(!disabled.on);
        assert_eq!(disabled.note, None);
    }
}
