// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which models each login offers, and at which effort levels.
//!
//! Only a login's own client knows, and it takes seconds to answer. So the daemon asks in the
//! background and keeps the answers in a file. The picker and every start read that file and
//! never wait. Asking starts no turn, so it uses nothing.

use crate::host_identity::{load_host_id, local_hostname};
use crate::installation::executable;
use crate::mission_routing::{capture, claude_catalog};
#[cfg(test)]
use crate::opencode::routing::reviewed_by_id;
use crate::opencode::routing::{GLM_5_4, KIMI_PRO, MISTRAL_FLASH};
use crate::stage::stage_atomic_with;
use crate::{antigravity, claude_usage, codex_rpc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use vapor_core::choice::{release, release_for};
use vapor_core::ranking::{METER_LIMIT, limit_is_a_guess, window_limited};
use vapor_core::strength;
use vapor_os::private_file;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Effort, Family, Room, Secs};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind, QuotaWindow};

/// How long an answer holds.
const FRESH: Secs = 6 * 3_600;
/// How long to leave a login alone that gave no answer.
const RETRY: Secs = 30 * 60;
/// Nobody waits for the answer, and a busy Mac starts a client slowly.
const PATIENCE: Duration = Duration::from_secs(30);

/// The newest release of a family, as one login offers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub login: AccountId,
    pub family: Family,
    /// What the client calls it, such as `claude-opus-5-6`.
    pub release: String,
    /// From least to most. Empty when the model sets its own.
    pub efforts: Vec<Effort>,
}

impl Offer {
    /// The client's options for this start. A level that the model lacks becomes the next
    /// lower one. Without a level, the client uses its own.
    ///
    /// Claude Code takes its Ultra switch from its settings, so it isn't among these.
    pub fn args(&self, start: &Started) -> Vec<String> {
        // Codex names both of its switches where its levels stand.
        let switch = start
            .word()
            .filter(|word| !word.is_step() && self.efforts.contains(word));
        // Where the login has no open turn, its deepest level comes closest.
        let want = start.effort.or(start.persistent.then_some(Effort::Max));
        let level = switch.or_else(|| strength::level(want?, &self.efforts));
        let model = |id: &str| vec!["--model".to_owned(), id.to_owned()];
        let mut args = model(&self.release);
        match (self.family.client(), level) {
            // OpenCode asks which local or OpenRouter model to use in the pane.
            _ if self.family == Family::Local => args = vec!["--local".into()],
            _ if self.family == Family::OpenRouter => args = Vec::new(),
            (Client::Claude | Client::Grok, Some(level)) => {
                args.extend(["--effort", level.name()].map(String::from));
            }
            (Client::Codex, Some(level)) => {
                args.push("-c".into());
                args.push(format!("model_reasoning_effort=\"{}\"", level.name()));
            }
            (Client::Antigravity, _) => {
                // Each level is a model of its own here, so one has to be named.
                let level = level.or_else(|| strength::level(Effort::Max, &self.efforts));
                if let Some(level) = level.map(Effort::name) {
                    args = model(&format!("{}-{level}", self.release));
                    args.extend(["--effort", level].map(String::from));
                }
            }
            _ => {}
        }
        args
    }
}

/// How this login's client names a family. It answers at once from the saved lists, so it is
/// a guess until the login has answered. Nothing when the login doesn't offer the family.
pub fn offer(home: &Path, login: &AccountId, family: Family) -> Option<Offer> {
    Lists::read(home).offer(login, family)
}

fn configured_local_model(home: &Path) -> Option<String> {
    read_opencode::<vapor_proto::settings::Saved>(
        home,
        vapor_proto::settings::Saved::FILE,
        64 * 1024,
    )
    .and_then(|saved| saved.local_model)
    .filter(|model| crate::opencode::local::valid(model))
}

/// OpenCode's models, once the person has set it up.
pub fn opencode(home: &Path) -> Vec<Family> {
    #[derive(Deserialize)]
    struct Setup {
        connection: Option<serde::de::IgnoredAny>,
    }
    let own = home.join(".local/share/vapor-opencode");
    // Use the wrapper's 8 KiB limit. Only the presence of a connection matters.
    let setup = read_opencode::<Setup>(home, ".local/share/vapor-opencode/allowance.json", 8192);
    let mut families = Vec::new();
    if setup.and_then(|s| s.connection).is_some() {
        families.extend([
            Family::Mistral,
            Family::Kimi,
            Family::Glm,
            Family::OpenRouter,
        ]);
    }
    let configured = configured_local_model(home);
    let set_up =
        !families.is_empty() || configured.is_some() || own.join("managed/ollama").is_dir();
    if configured.is_some()
        || (set_up
            && std::fs::read_dir(home.join(".ollama/models/manifests"))
                .is_ok_and(|mut models| models.next().is_some()))
    {
        families.push(Family::Local);
    }
    families
}

/// OpenCode stores its default and its last ten choices in separate files.
/// Ignore provider settings and never expand file or environment references.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Preferences {
    model: Value,
    recent: Vec<Value>,
}

fn preferences(home: &Path, path: &str) -> Option<Preferences> {
    read_opencode(home, path, 256 * 1024)
}

fn read_opencode<T: serde::de::DeserializeOwned>(home: &Path, path: &str, max: u64) -> Option<T> {
    let file = private_file::open_regular_below(home, Path::new(path)).ok()?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max {
        return None;
    }
    if path.ends_with(".jsonc") {
        remove_comments(&mut bytes)?;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Replace JSONC comments and trailing commas with spaces, preserving quoted strings.
fn remove_comments(bytes: &mut [u8]) -> Option<()> {
    let mut at = 0;
    let mut comma = None;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let end = bytes[at..].iter().position(|&c| matches!(c, b'\r' | b'\n'));
                let end = end.map_or(bytes.len(), |n| at + n);
                bytes[at..end].fill(b' ');
                at = end;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let end = at + 4 + bytes[at + 2..].windows(2).position(|s| s == b"*/")?;
                bytes[at..end].fill(b' ');
                at = end;
                continue;
            }
            b'"' => {
                comma = None;
                at += 1;
                while *bytes.get(at)? != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b',' => comma = Some(at),
            b']' | b'}' => {
                if let Some(index) = comma.take() {
                    bytes[index] = b' ';
                }
            }
            c if c.is_ascii_whitespace() => {}
            _ => comma = None,
        }
        at += 1;
    }
    Some(())
}

/// Only a single installed tag has an unambiguous name before the in-pane choice.
fn only_local(home: &Path) -> Option<String> {
    use std::fs::FileType;
    let mut path = home.join(".ollama/models/manifests");
    let mut next = |expected: fn(&FileType) -> bool| {
        let mut entries = std::fs::read_dir(&path).ok()?;
        let entry = entries.next()?.ok()?;
        if entries.next().is_some() || !expected(&entry.file_type().ok()?) {
            return None;
        }
        path = entry.path();
        entry.file_name().into_string().ok()
    };
    let registry = next(FileType::is_dir)?;
    let namespace = next(FileType::is_dir)?;
    let model = next(FileType::is_dir)?;
    let tag = next(FileType::is_file)?;
    let id = match (registry.as_str(), namespace.as_str()) {
        ("registry.ollama.ai", "library") => format!("{model}:{tag}"),
        ("registry.ollama.ai", _) => format!("{namespace}/{model}:{tag}"),
        _ => format!("{registry}/{namespace}/{model}:{tag}"),
    };
    crate::opencode::local::valid(&id).then_some(id)
}

/// Without a newer reading, a refusal lasts as long as an undated full meter.
pub(crate) const FRESH_SECS: Secs = 15 * 60;

/// Where a login notes when it refused a model. Existing pools already keep Claude session
/// reports under the first name.
pub const REFUSALS: [&str; 2] = ["vapor.claude.refused", "vapor.model.refused"];

fn refusal_key(provider: ProviderKind) -> &'static str {
    let [claude, others] = REFUSALS;
    match provider {
        ProviderKind::Claude => claude,
        ProviderKind::Codex | ProviderKind::Antigravity | ProviderKind::Grok => others,
    }
}

/// A manager knows which family ran even when the client only reports a limit.
pub fn note_refusal(login: &mut AccountRecord, family: Family, now: Secs) -> bool {
    family.client() == client(login.provider)
        && record_refusal(login, &family.name().to_ascii_lowercase(), now)
}

pub(crate) fn record_refusal(login: &mut AccountRecord, name: &str, now: Secs) -> bool {
    let reports = login
        .facets
        .entry(refusal_key(login.provider).into())
        .or_insert_with(|| serde_json::json!({}));
    let Some(reports) = reports.as_object_mut() else {
        return false;
    };
    reports.insert(name.into(), Value::from(now));
    true
}

pub(crate) fn refused(login: &AccountRecord, name: &str, now: Secs) -> bool {
    login
        .facets
        .get(refusal_key(login.provider))
        .and_then(|reports| reports[name].as_u64())
        .is_some_and(|at| {
            now.checked_sub(at).is_some_and(|age| age <= FRESH_SECS)
                && login
                    .usage
                    .as_ref()
                    .is_none_or(|usage| usage.observed_at_secs <= at)
        })
}

/// Whether a login has room for a family, and when it returns if not.
pub fn room(login: &AccountRecord, family: Family, now: Secs) -> Room {
    let name = family.name().to_ascii_lowercase();
    let full = full(login, family, &name, now);
    let mut ends: Vec<_> = full.iter().map(|window| window.resets_at_secs).collect();
    // On Antigravity, a meter-reported limit on the login tracks the Gemini group.
    // Third-party Claude models have their own independent `3p` quota pool, so a
    // Gemini-only meter limit does not block them.
    let gemini_meter_only = login.provider == ProviderKind::Antigravity
        && family.is_antigravity_third_party()
        && matches!(
            &login.readiness,
            AccountReadiness::Limited { reason, .. } if reason == METER_LIMIT
        );
    match &login.readiness {
        AccountReadiness::Ready => {}
        AccountReadiness::SignedOut => return Room::NoLogin,
        AccountReadiness::Held { .. } => ends.push(None),
        AccountReadiness::Limited { .. } if gemini_meter_only => {}
        AccountReadiness::Limited { .. } if limit_is_a_guess(login, now) => ends.push(None),
        AccountReadiness::Limited { resets_at_secs, .. } => ends.push(*resets_at_secs),
    }
    if ends.is_empty() && refused(login, &name, now) {
        return Room::UsedUp { until: None };
    }
    if ends.is_empty() {
        return Room::Ready;
    }
    // The last one to end counts. If nobody knows when one ends, nobody knows the time.
    let ends: Option<Vec<_>> = ends.into_iter().collect();
    Room::UsedUp {
        until: ends.and_then(|ends| ends.into_iter().max()),
    }
}

/// The full meters that stop a family on this login.
fn full<'a>(
    login: &'a AccountRecord,
    family: Family,
    name: &str,
    now: Secs,
) -> Vec<&'a QuotaWindow> {
    let Some(usage) = &login.usage else {
        return Vec::new();
    };
    let agy_group = usage
        .groups
        .iter()
        .filter(|g| {
            login.provider == ProviderKind::Antigravity
                && if family.is_antigravity_third_party() {
                    antigravity::is_third_party_group(g)
                } else {
                    antigravity::is_gemini_group(g)
                }
        })
        .flat_map(|g| g.five_hour.iter().chain(&g.weekly));
    // With groups, Antigravity's first two meters show the Gemini group (or the fullest group
    // on older snapshots). Third-party models use only their own `3p` group windows.
    let own = login.provider != ProviderKind::Antigravity
        || (usage.groups.is_empty() && !family.is_antigravity_third_party());
    let shared = usage.five_hour.iter().chain(&usage.weekly).filter(|_| own);
    shared
        .chain(agy_group)
        .filter(|window| window_limited(window, usage.observed_at_secs, now))
        .chain(claude_usage::model_limit_window(login, Some(name), now))
        .collect()
}

/// Bumped when the set of parsed families for a client changes so cached lists refresh.
const ANSWER_FORMAT: u8 = 1;

/// What each login answered.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lists(BTreeMap<AccountId, Answer>);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Answer {
    /// The login's folder and the client's program. After a change of either, the login may
    /// offer something else.
    folder: String,
    program: String,
    asked: Secs,
    /// Older than `asked` while the login hasn't answered.
    read: Secs,
    #[serde(default)]
    format: u8,
    offers: Vec<Offer>,
}

/// A client that checks access while reading usage can answer the picker in
/// the same pass. An empty answer withdraws a previous offer. [prompt.models]
pub struct ObservedCatalog {
    login: AccountId,
    folder: String,
    offers: Vec<Offer>,
}

impl ObservedCatalog {
    pub fn new(login: &AccountRecord, models: Vec<(String, Vec<Effort>)>) -> Self {
        Self {
            login: login.id.clone(),
            folder: login.config_dir.clone().unwrap_or_default(),
            offers: newest(&login.id, client(login.provider), models),
        }
    }

    /// Called after the daemon accepts the login revision, outside the ledger lock.
    pub fn record(home: &Path, now: Secs, catalogs: Vec<Self>) -> io::Result<()> {
        Lists::update(home, |lists| {
            for Self {
                login,
                folder,
                offers,
            } in catalogs
            {
                let answer = lists.0.entry(login).or_default();
                if answer.folder != folder
                    || answer.offers != offers
                    || answer.read == 0
                    || answer.format != ANSWER_FORMAT
                {
                    *answer = Answer {
                        folder,
                        offers,
                        asked: now,
                        read: now,
                        format: ANSWER_FORMAT,
                        ..Answer::default()
                    };
                }
            }
        })
    }
}

fn file(home: &Path) -> PathBuf {
    home.join(".cache/vapor/models.json")
}

impl Lists {
    /// A preference can move an existing offer, never add one or change its release.
    pub fn opencode_offers(&self, home: &Path, login: &AccountId) -> Vec<Offer> {
        let mut offers: Vec<_> = opencode(home)
            .into_iter()
            .filter_map(|family| self.offer(login, family))
            .collect();
        if let Some(local) = offers.iter_mut().find(|o| o.family == Family::Local) {
            local.release = configured_local_model(home)
                .or_else(|| only_local(home))
                .unwrap_or_default();
        }
        if offers.len() < 2 {
            return offers;
        }
        let config = ["opencode.jsonc", "opencode.json", "config.json"]
            .into_iter()
            .filter_map(|file| preferences(home, &format!(".config/opencode/{file}")))
            .map(|config| config.model)
            .find(|model| !model.is_null())
            .unwrap_or_default();
        let default = config
            .as_str()
            .and_then(|id| id.split_once('/'))
            .or_else(|| Some((config["providerID"].as_str()?, config["model"].as_str()?)));
        let state = preferences(home, ".local/state/opencode/model.json").unwrap_or_default();
        let recent = state
            .recent
            .iter()
            .take(10)
            .filter_map(|m| Some((m["providerID"].as_str()?, m["modelID"].as_str()?)));
        let order = default.into_iter().chain(recent);
        offers.sort_by_key(|offer| {
            order
                .clone()
                .position(|(provider, model)| match (provider, offer.family) {
                    ("ollama", Family::Local) => {
                        !model.is_empty()
                            && (model == offer.release
                                || offer.release.strip_suffix(":latest") == Some(model))
                    }
                    ("openrouter", family) if family != Family::Local => {
                        !offer.release.is_empty() && model == offer.release
                    }
                    _ => false,
                })
                .unwrap_or(usize::MAX)
        });
        offers
    }

    /// The saved lists. A missing or damaged file is no answer from anyone.
    pub fn read(home: &Path) -> Self {
        let bytes = std::fs::read(file(home)).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Changes the file while nobody else does.
    fn update<T>(home: &Path, change: impl FnOnce(&mut Self) -> T) -> io::Result<T> {
        let file = file(home);
        if let Some(folder) = file.parent().filter(|f| !f.is_dir()) {
            private_file::create_dir(folder, true)?;
        }
        let _lock = private_file::lock(&file.with_extension("lock"))?;
        let before = std::fs::read(&file).unwrap_or_default();
        let mut lists: Self = serde_json::from_slice(&before).unwrap_or_default();
        let out = change(&mut lists);
        let bytes = serde_json::to_vec(&lists)?;
        if bytes == before {
            return Ok(out);
        }
        stage_atomic_with(&file, |file| file.write_all(&bytes))?;
        Ok(out)
    }

    /// See [`offer`].
    pub fn offer(&self, login: &AccountId, family: Family) -> Option<Offer> {
        if family == Family::DeepSeek || !belongs(login, family.client()) {
            return None;
        }
        if let Some(answer) = self.answer(login) {
            return answer.offers.iter().find(|o| o.family == family).cloned();
        }
        // A Grok release belongs to the login that returned it. [prompt.models]
        if family == Family::Grok {
            return None;
        }
        let guess = || {
            let (release, efforts) = guess(family);
            Offer {
                login: login.clone(),
                family,
                release: release.into(),
                efforts: efforts.into(),
            }
        };
        Some(self.newest(family).map_or_else(guess, |other| Offer {
            login: login.clone(),
            ..other.clone()
        }))
    }

    /// The newest release of a family that some login is known to offer.
    pub fn newest(&self, family: Family) -> Option<&Offer> {
        let offers = self.0.values().flat_map(|a| &a.offers);
        offers
            .filter(|o| o.family == family)
            .max_by_key(|o| version(&o.release))
    }

    /// Logins with room, in offer order. A new session tries an Antigravity default
    /// on its own before a matching offer, even when only its third-party meter has room.
    pub fn takes<'a>(
        &self,
        logins: impl Iterator<Item = &'a AccountRecord>,
        started: &Started,
        now: Secs,
    ) -> Vec<Vec<AccountId>> {
        let ready = logins.filter(|l| room(l, started.family, now) == Room::Ready);
        self.by_offer(ready, started, true)
    }

    /// The logins that offer the family. Those in the first group have the newest release, at
    /// the wanted level, and each later group has less. Logins with the same offer stay in the
    /// order they came in.
    pub fn groups<'a>(
        &self,
        logins: impl Iterator<Item = &'a AccountRecord>,
        started: &Started,
    ) -> Vec<Vec<AccountId>> {
        self.by_offer(logins, started, false)
    }

    fn by_offer<'a>(
        &self,
        logins: impl Iterator<Item = &'a AccountRecord>,
        started: &Started,
        starting: bool,
    ) -> Vec<Vec<AccountId>> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for login in logins {
            let Some((offer, listed_release)) = self.ranked_offer(&login.id, started) else {
                continue;
            };
            let level = started
                .effort
                .and_then(|want| strength::level(want, &offer.efforts));
            let switch = started
                .word()
                .is_none_or(|word| word.is_step() || offer.efforts.contains(&word));
            // A level above the wanted one means that the model has nothing lower.
            let rank = (
                version(&offer.release),
                listed_release,
                level <= started.effort,
                level,
                switch,
                starting && login.agy_default(),
            );
            groups.entry(Reverse(rank)).or_default().push(offer.login);
        }
        groups.into_values().collect()
    }

    /// Keep pinned Grok starts out of a login with only an older offer.
    /// The cache stores the newest release per login. For an explicit older
    /// release, the final live check verifies both access and effort. [prompt.models]
    pub fn for_start(&self, login: &AccountId, start: &Started) -> Option<Offer> {
        self.ranked_offer(login, start).map(|(offer, _)| offer)
    }

    /// [prompt.models] The cache keeps one release per family. A login
    /// listing a newer Grok may also have an older pin, but only try it
    /// after the logins that listed that exact release.
    fn ranked_offer(&self, login: &AccountId, start: &Started) -> Option<(Offer, bool)> {
        let mut offer = self.offer(login, start.family)?;
        if start.family == Family::Grok
            && let Some(id) = &start.release
        {
            let release = vapor_core::mission_routing::GrokRelease::parse(id)?;
            if self.lacks(login, id) {
                return None;
            }
            if offer.release != *id {
                offer.release.clone_from(id);
                offer.efforts = release.efforts().to_vec();
                return Some((offer, false));
            }
        }
        Some((offer, true))
    }

    /// The options for this start on a login.
    pub fn args(&self, login: &AccountId, start: &Started) -> Option<Vec<String>> {
        let mut offer = self.for_start(login, start)?;
        if start.family != Family::Grok
            && let Some(exact) = start.release.as_ref().filter(|own| !self.lacks(login, own))
        {
            offer.release.clone_from(exact);
        }
        Some(offer.args(start))
    }

    /// Whether this login said that it has only older releases than this exact model.
    pub fn lacks(&self, login: &AccountId, model: &str) -> bool {
        self.newest_there(login, model) == Some(Ordering::Less)
    }

    /// Whether this login said that it has a newer release than this exact model.
    pub fn newer(&self, login: &AccountId, model: &str) -> bool {
        self.newest_there(login, model) == Some(Ordering::Greater)
    }

    /// How the newest release that this login said it has compares to an exact model.
    fn newest_there(&self, login: &AccountId, model: &str) -> Option<Ordering> {
        let answer = self.answer(login)?;
        let client = answer
            .offers
            .first()
            .map(|o| o.family.client())
            .or_else(|| Client::ALL.into_iter().find(|c| belongs(login, *c)));
        let (family, wanted) = client
            .and_then(|c| release_for(c, model))
            .or_else(|| release(model))?;
        let mut offers = answer.offers.iter();
        let own = offers.find(|o| o.family == family)?;
        Some(version(&own.release).cmp(&Some(wanted)))
    }

    /// Whether this login ever said what it offers. Until then its offers are a guess.
    pub fn answered(&self, login: &AccountId) -> bool {
        self.answer(login).is_some()
    }

    fn answer(&self, login: &AccountId) -> Option<&Answer> {
        self.0.get(login).filter(|a| a.read > 0)
    }
}

fn version(id: &str) -> Option<Vec<u32>> {
    release(id).map(|(_, version)| version)
}

/// A login's ID begins with the name of its client.
fn belongs(login: &AccountId, client: Client) -> bool {
    let mut words = login.0.split(|c: char| !c.is_ascii_alphanumeric());
    let first = words.next().unwrap_or_default();
    let mut clients = Client::ALL.into_iter();
    clients
        .find(|c| c.name().eq_ignore_ascii_case(first))
        .is_none_or(|named| named == client)
}

/// What to start until a login has answered. If it is wrong, the client says so.
const fn guess(family: Family) -> (&'static str, &'static [Effort]) {
    use Effort::{High, Low, Max, Medium, Ultra, Xhigh};
    const CLAUDE: &[Effort] = &[Low, Medium, High, Xhigh, Max];
    const CODEX: &[Effort] = &[Low, Medium, High, Xhigh, Max, Ultra];
    const GEMINI: &[Effort] = &[Low, Medium, High, Xhigh];
    match family {
        // Claude Code takes these names for the newest release.
        Family::Fable => ("fable", CLAUDE),
        Family::Opus => ("opus", CLAUDE),
        Family::Sonnet => ("sonnet", CLAUDE),
        Family::Astra => ("gpt-6.3-astra", &Effort::ALL),
        Family::Sol => ("gpt-6.2-sol", CODEX),
        Family::Terra => ("gpt-6.1-terra", CODEX),
        Family::Carbon => ("gemini-4-carbon", &[Low, Medium, High]),
        Family::Neon => ("gemini-4-neon", GEMINI),
        Family::Helium => ("gemini-helium", GEMINI),
        Family::AntigravityOpus => ("claude-opus-5-5", &[Low, Medium, High]),
        Family::AntigravitySonnet => ("claude-sonnet-5-5", &[Low, Medium, High]),
        Family::Kimi => (KIMI_PRO.id, &[]),
        Family::Glm => (GLM_5_4.id, &[]),
        Family::Mistral => (MISTRAL_FLASH.id, &[]),
        Family::Grok | Family::DeepSeek | Family::OpenRouter | Family::Local => ("", &[]),
    }
}

// ---- Asking ----

/// One login to ask.
struct Job<'a> {
    login: &'a AccountRecord,
    folder: String,
    program: PathBuf,
    mark: String,
}

/// Whether [`refresh`] would ask some login.
pub fn due(home: &Path, logins: &[AccountRecord], now: Secs) -> bool {
    !jobs(&Lists::read(home), home, logins, now, &executable).is_empty()
}

/// Asks every login whose answer is old, one after another. True when a list changed. A
/// login that doesn't answer keeps its last list.
pub fn refresh(home: &Path, logins: &[AccountRecord], now: Secs) -> bool {
    refresh_with(home, logins, now, &executable)
}

type Find<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

fn refresh_with(home: &Path, logins: &[AccountRecord], now: Secs, find: Find<'_>) -> bool {
    // Each login is noted as asked before the first one is, so that a second refresh leaves
    // them alone.
    let jobs = Lists::update(home, |lists| {
        lists.0.retain(|id, _| logins.iter().any(|l| l.id == *id));
        let jobs = jobs(lists, home, logins, now, find);
        for job in &jobs {
            let answer = lists.0.entry(job.login.id.clone()).or_default();
            if answer.folder != job.folder {
                // Another sign-in took this name.
                *answer = Answer::default();
            }
            answer.folder.clone_from(&job.folder);
            answer.program.clone_from(&job.mark);
            answer.asked = now;
        }
        jobs
    });
    let mut changed = false;
    for job in jobs.unwrap_or_default() {
        let offers = match ask(&job, home) {
            Ok(models) => newest(&job.login.id, client(job.login.provider), models),
            Err(_) => continue,
        };
        // No client offers nothing. It has changed how it answers.
        if offers.is_empty() {
            continue;
        }
        let saved = Lists::update(home, |lists| {
            // The client's other logins may have a new release by now, too.
            let newer = |new: &Offer| {
                let known = lists.newest(new.family);
                known.is_some_and(|known| version(&known.release) < version(&new.release))
            };
            if offers.iter().any(newer) {
                let client = client(job.login.provider);
                let others = lists.0.iter_mut().filter(|(id, _)| belongs(id, client));
                others.for_each(|(_, answer)| answer.asked = 0);
            }
            let answer = lists.0.entry(job.login.id.clone()).or_default();
            let new = answer.offers != offers || answer.format != ANSWER_FORMAT;
            answer.offers = offers;
            answer.format = ANSWER_FORMAT;
            (answer.asked, answer.read) = (now, now);
            new
        });
        changed |= saved.unwrap_or(false);
    }
    changed
}

/// Session launches know how to start Antigravity with its own credential store.
/// Background helpers that only support shared sign-in use mission_routing::local_catalogs.
pub fn local_catalogs<'a>(
    logins: &'a [AccountRecord],
    host: Option<&vapor_proto::HostId>,
    hostname: &str,
) -> Vec<&'a AccountRecord> {
    let mut available = crate::mission_routing::local_catalogs(logins, host, hostname);
    if let Some(host) = host {
        available.extend(
            logins
                .iter()
                .filter(|row| crate::agy_profile::is_here(row, host)),
        );
    }
    available
}

fn jobs<'a>(
    lists: &Lists,
    home: &Path,
    logins: &'a [AccountRecord],
    now: Secs,
    find: Find<'_>,
) -> Vec<Job<'a>> {
    let host = load_host_id(home);
    let logins = local_catalogs(logins, host.as_ref(), &local_hostname());
    let job = |login: &'a AccountRecord| {
        // The usage probe already read this list with the same verified
        // owner. A separate poll could overwrite a newer loss of access.
        if login.provider == ProviderKind::Grok {
            return None;
        }
        // A login that is signed out or on hold keeps its last list.
        let usable = matches!(
            login.readiness,
            AccountReadiness::Ready | AccountReadiness::Limited { .. }
        );
        let folder = login.config_dir.clone().filter(|_| usable)?;
        let program = find(&crate::program(login.provider))?;
        let mark = mark(&program)?;
        let fresh = lists.0.get(&login.id).is_some_and(|a| {
            let wait = if a.read >= a.asked { FRESH } else { RETRY };
            let recent = now.checked_sub(a.asked).is_some_and(|age| age < wait);
            let current_format =
                login.provider != ProviderKind::Antigravity || a.format >= ANSWER_FORMAT;
            recent && current_format && a.folder == folder && a.program == mark
        });
        (!fresh).then_some(Job {
            login,
            folder,
            program,
            mark,
        })
    };
    logins.into_iter().filter_map(job).collect()
}

/// Changes when the client is updated.
fn mark(program: &Path) -> Option<String> {
    let path = program.canonicalize().ok()?;
    let version = vapor_os::process::program_version(&path.metadata().ok()?)?;
    Some(format!("{} {version:?}", path.display()))
}

/// The client that a login belongs to.
pub const fn client(kind: ProviderKind) -> Client {
    Client::subscription(kind)
}

/// The exact name of a release, and its levels.
type Listed = (String, Vec<Effort>);

fn ask(job: &Job<'_>, home: &Path) -> Result<Vec<Listed>, String> {
    let deadline = Instant::now() + PATIENCE;
    let folder = Path::new(&job.folder);
    // No project's settings apply in Vapor's own folder.
    let place = file(home).with_file_name("");
    let mut command = Command::new(&job.program);
    command.current_dir(&place);
    Ok(match job.login.provider {
        ProviderKind::Claude => {
            command.envs(crate::proxy::client()?);
            crate::claude_auth::use_folder(&mut command, &job.program, folder);
            claude(&claude_catalog(&mut command, deadline)?)
        }
        ProviderKind::Codex => {
            let program = job.program.to_str().ok_or("Invalid path of Codex")?;
            codex(&codex_rpc::mission_models(
                program, folder, &place, deadline,
            )?)
        }
        ProviderKind::Grok => crate::grok::catalog(&job.program, job.login, deadline)?,
        ProviderKind::Antigravity if job.login.has_agy_profile() => {
            let bin = job
                .program
                .to_str()
                .ok_or("Check the path to Antigravity.")?;
            let mut command =
                crate::agy_profile::verified_command_in(home, job.login, bin, PATIENCE)
                    .map_err(|e| e.to_string())?;
            command.envs(crate::proxy::client()?).arg("models");
            agy(&capture(&mut command, None, deadline)?)
        }
        ProviderKind::Antigravity => {
            command
                .envs(crate::proxy::client()?)
                .arg("models")
                .env("HOME", home)
                .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            agy(&capture(&mut command, None, deadline)?)
        }
    })
}

fn levels<'a>(names: impl Iterator<Item = &'a str>) -> Vec<Effort> {
    let names: Vec<_> = names.collect();
    let mut all = Effort::ALL.to_vec();
    all.retain(|e| names.contains(&e.name()));
    all
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Only the rows that Claude Code names after a family. The others are earlier releases, and
/// larger contexts that may cost more.
fn claude(reply: &Value) -> Vec<Listed> {
    list(&reply["response"]["response"]["models"])
        .filter(|m| matches!(m["value"].as_str(), Some("fable" | "opus" | "sonnet")))
        .filter_map(|m| {
            let id = m["resolvedModel"].as_str()?;
            let id = id.strip_suffix("[1m]").unwrap_or(id);
            let names = list(&m["supportedEffortLevels"]).filter_map(Value::as_str);
            Some((id.to_owned(), levels(names)))
        })
        .collect()
}

fn codex(rows: &[Value]) -> Vec<Listed> {
    rows.iter()
        .filter(|m| m["hidden"].is_null() || m["hidden"] == false)
        .filter_map(|m| {
            let id = m["model"].as_str().or(m["id"].as_str())?;
            let names = list(&m["supportedReasoningEfforts"]);
            let names = names.filter_map(|e| e["reasoningEffort"].as_str());
            Some((id.to_owned(), levels(names)))
        })
        .collect()
}

/// Antigravity lists `gemini-helium-low`, `gemini-helium-high`, and so on.
fn agy(rows: &str) -> Vec<Listed> {
    let mut found = BTreeMap::<String, Vec<&str>>::new();
    let rows = antigravity::parse_agy_models(rows);
    for (id, level) in rows.iter().filter_map(|m| m.id.rsplit_once('-')) {
        found.entry(id.into()).or_default().push(level);
    }
    let one = |(id, names): (String, Vec<&str>)| (id, levels(names.into_iter()));
    // A name that ends in something else is another kind of model.
    let mut found: Vec<_> = found.into_iter().map(one).collect();
    found.retain(|(_, levels)| !levels.is_empty());
    found
}

fn newest(login: &AccountId, client: Client, listed: Vec<Listed>) -> Vec<Offer> {
    let mut best = BTreeMap::<Family, (Vec<u32>, Offer)>::new();
    for (id, efforts) in listed {
        let Some((family, version)) = release_for(client, &id) else {
            continue;
        };
        if best.get(&family).is_none_or(|(old, _)| version > *old) {
            let offer = Offer {
                login: login.clone(),
                family,
                release: id,
                efforts,
            };
            best.insert(family, (version, offer));
        }
    }
    best.into_values().map(|(_, offer)| offer).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use vapor_test_support::write_executable;

    fn id(name: &str) -> AccountId {
        AccountId(name.into())
    }

    fn found(client: Client, listed: Vec<Listed>) -> Vec<(Family, String, usize)> {
        let offers = newest(&id("x"), client, listed).into_iter();
        offers
            .map(|o| (o.family, o.release, o.efforts.len()))
            .collect()
    }

    // [prompt.models] One family follows the newest release in this login.
    #[test]
    fn grok_advances_without_borrowing_another_logins_model_or_effort() {
        let old = ("grok-4.7".to_owned(), vec![Effort::High, Effort::Xhigh]);
        let beta = ("grok-5-beta".to_owned(), vec![Effort::Max]);
        let older = ("grok-4.6".to_owned(), vec![Effort::Medium]);
        let login = id("grok:one");
        for listed in [
            vec![old.clone(), older.clone()],
            vec![older.clone(), old.clone()],
        ] {
            let offers = newest(&login, Client::Grok, listed);
            assert_eq!(offers.len(), 1);
            assert_eq!(offers[0].release, old.0);
            assert_eq!(offers[0].efforts, old.1);
        }
        for listed in [vec![beta.clone(), old.clone()], vec![old, beta.clone()]] {
            let offers = newest(&login, Client::Grok, listed);
            assert_eq!(offers.len(), 1);
            assert_eq!(offers[0].release, beta.0);
            assert_eq!(offers[0].efforts, beta.1);
        }
        assert!(newest(&login, Client::Grok, vec![older]).is_empty());
    }

    // [prompt.models] A beta login cannot supply another login's catalog.
    #[test]
    fn grok_requires_an_offer_from_the_selected_login() {
        use Effort::{High, Low, Max, Medium};
        use vapor_core::mission_routing::GROK_5_BETA;

        let offered = id("grok:one");
        let other = id("grok:two");
        let mut lists = Lists::default();
        assert!(lists.offer(&offered, Family::Grok).is_none());
        let levels = vec![Low, Medium, High, Max];
        let offers = newest(
            &offered,
            Client::Grok,
            vec![
                ("grok-5-beta-fast".into(), vec![Low]),
                (GROK_5_BETA.into(), levels.clone()),
            ],
        );
        lists.0.insert(
            offered.clone(),
            Answer {
                read: 1,
                offers,
                ..Default::default()
            },
        );
        let login = lists.offer(&offered, Family::Grok).unwrap();
        assert_eq!(login.release, GROK_5_BETA);
        assert_eq!(login.efforts, levels);
        assert_eq!(
            login.args(&Started::new(Family::Grok, Some(High))),
            ["--model", GROK_5_BETA, "--effort", "high"]
        );
        assert!(lists.offer(&other, Family::Grok).is_none());
        let mut exact = Started::new(Family::Grok, Some(Effort::Xhigh));
        exact.release = Some("grok-4.7".into());
        // Do not borrow the beta's effort list for a pinned 4.7 launch.
        assert_eq!(
            lists.args(&offered, &exact).unwrap(),
            ["--model", "grok-4.7", "--effort", "xhigh"]
        );
        let offers = newest(
            &offered,
            Client::Grok,
            vec![("grok-4.7".to_owned(), vec![High])],
        );
        lists.0.get_mut(&offered).unwrap().offers = offers;
        exact.release = Some(GROK_5_BETA.into());
        assert!(lists.args(&offered, &exact).is_none());
        exact.release = None;
        assert_eq!(lists.args(&offered, &exact).unwrap()[1], "grok-4.7");
    }

    #[test]
    fn each_family_is_the_newest_release_with_the_levels_it_offers() {
        let listed = claude(&json!({"response": {"response": {"models": [
            {"value": "default", "resolvedModel": "claude-opus-9", "supportedEffortLevels": ["low"]},
            {"value": "opus", "resolvedModel": "claude-opus-5-6[1m]",
             "supportedEffortLevels": ["max", "low", "medium", "high", "xhigh", "later"]},
            {"value": "sonnet", "resolvedModel": "claude-sonnet-5-2"},
        ]}}}));
        assert_eq!(
            found(Client::Claude, listed),
            [
                (Family::Opus, "claude-opus-5-6".into(), 5),
                (Family::Sonnet, "claude-sonnet-5-2".into(), 0),
            ]
        );

        let row = |id: &str, hidden: bool, names: &[&str]| {
            let names: Vec<_> = names
                .iter()
                .map(|n| json!({"reasoningEffort": n}))
                .collect();
            json!({"model": id, "hidden": hidden, "supportedReasoningEfforts": names})
        };
        let listed = codex(&[
            row("gpt-6.1-sol", false, &["low"]),
            row("gpt-6.2-sol", false, &["low", "ultra", "high"]),
            row("gpt-6.4-sol", true, &["low"]),
            row("gpt-6.5-sol-mini", false, &["low"]),
        ]);
        assert_eq!(listed[1].1, [Effort::Low, Effort::High, Effort::Ultra]);
        assert_eq!(
            found(Client::Codex, listed),
            [(Family::Sol, "gpt-6.2-sol".into(), 3)]
        );
    }

    #[test]
    fn helium_is_the_model_that_antigravity_calls_helium() {
        let listed = agy("Available models\n\
             gemini-4-neon-low\tNeon (Low)\n\
             gemini-4-neon-high\tNeon (High)\n\
             gemini-4-hydrogen-low\tHydrogen (Low)\n\
             gemini-helium-high\tHelium (High)\n\
             gemini-helium-low\tHelium (Low)\n\
             gemini-4-carbon-preview\tCarbon\n\
             claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
             claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
             claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
             claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n\
             claude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)\n");
        assert_eq!(
            found(Client::Antigravity, listed),
            [
                (Family::Neon, "gemini-4-neon".into(), 2),
                (Family::Helium, "gemini-helium".into(), 2),
                (Family::AntigravityOpus, "claude-opus-5-5".into(), 3),
                (Family::AntigravitySonnet, "claude-sonnet-5-5".into(), 2),
            ]
        );
    }

    #[test]
    fn antigravity_third_party_room_tracks_3p_group_independently_of_gemini() {
        use vapor_proto::{BasisPoints, QuotaGroup, UsageSnapshot};
        let now = 1_800_000_000;
        let gemini_reset = now + 3_600;
        let tp_reset = now + 86_400;
        let win = |used: u16, resets: u64, secs: u64| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: secs,
        };
        // Gemini exhausted (with METER_LIMIT readiness), 3p open.
        let gemini_full = AccountRecord {
            id: AccountId("antigravity:a".into()),
            label: "a".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Limited {
                resets_at_secs: Some(gemini_reset),
                reason: METER_LIMIT.into(),
            },
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(win(10_000, gemini_reset, 18_000)),
                weekly: Some(win(5_000, gemini_reset, 604_800)),
                groups: vec![
                    QuotaGroup {
                        name: "gemini".into(),
                        models: vec!["Gemini Neon".into()],
                        five_hour: Some(win(10_000, gemini_reset, 18_000)),
                        weekly: Some(win(5_000, gemini_reset, 604_800)),
                    },
                    QuotaGroup {
                        name: "3p".into(),
                        models: vec!["Claude Opus 5.5".into(), "Claude Sonnet 5.5".into()],
                        five_hour: Some(win(0, tp_reset, 18_000)),
                        weekly: Some(win(100, tp_reset, 604_800)),
                    },
                ],
                earned_reset_available: false,
            }),
            facets: Default::default(),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert_eq!(
            room(&gemini_full, Family::Neon, now),
            Room::UsedUp {
                until: Some(gemini_reset)
            }
        );
        assert_eq!(
            room(&gemini_full, Family::AntigravityOpus, now),
            Room::Ready
        );
        assert_eq!(
            room(&gemini_full, Family::AntigravitySonnet, now),
            Room::Ready
        );

        // [usage.actions] A new Opus session tries the default even when
        // that login needs the third-party path because Gemini is full.
        let lists = Lists::default();
        let opus = Started::new(Family::AntigravityOpus, None);
        let mut preferred = gemini_full.clone();
        preferred.id = AccountId("agy:work".into());
        preferred
            .facets
            .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
        let mut other = gemini_full.clone();
        other.id = AccountId("agy:personal".into());
        other.readiness = AccountReadiness::Ready;
        other.usage = None;
        assert_eq!(
            lists.takes([&other, &preferred].into_iter(), &opus, now),
            [vec![preferred.id.clone()], vec![other.id.clone()]]
        );
        assert_eq!(
            lists.groups([&other, &preferred].into_iter(), &opus),
            [vec![other.id, preferred.id]]
        );

        // Gemini open, 3p exhausted.
        let mut tp_full = gemini_full;
        tp_full.readiness = AccountReadiness::Ready;
        let usage = tp_full.usage.as_mut().unwrap();
        usage.five_hour.as_mut().unwrap().used = BasisPoints(2_000);
        usage.groups[0].five_hour.as_mut().unwrap().used = BasisPoints(2_000);
        usage.groups[1].weekly.as_mut().unwrap().used = BasisPoints::FULL;
        assert_eq!(room(&tp_full, Family::Neon, now), Room::Ready);
        assert_eq!(
            room(&tp_full, Family::AntigravityOpus, now),
            Room::UsedUp {
                until: Some(tp_reset)
            }
        );
        assert_eq!(
            room(&tp_full, Family::AntigravitySonnet, now),
            Room::UsedUp {
                until: Some(tp_reset)
            }
        );
    }

    #[test]
    fn each_client_gets_the_model_and_the_effort_in_its_own_words() {
        let args = |family, effort| {
            let offer = Lists::default().offer(&id("x"), family).unwrap();
            offer.args(&Started::new(family, effort)).join(" ")
        };
        let high = Some(Effort::High);
        assert_eq!(args(Family::Opus, high), "--model opus --effort high");
        assert_eq!(
            args(Family::Sol, high),
            "--model gpt-6.2-sol -c model_reasoning_effort=\"high\""
        );
        assert_eq!(
            args(Family::Helium, high),
            "--model gemini-helium-high --effort high"
        );
        // Codex has a word for its switches in place of the level. Claude Code takes its
        // switch from its settings.
        assert_eq!(
            args(Family::Sol, Some(Effort::Ultra)),
            "--model gpt-6.2-sol -c model_reasoning_effort=\"ultra\""
        );
        assert_eq!(
            args(Family::Astra, Some(Effort::Persistent)),
            "--model gpt-6.3-astra -c model_reasoning_effort=\"persistent\""
        );
        assert_eq!(
            args(Family::Opus, Some(Effort::Ultra)),
            "--model opus --effort max"
        );
        // A turn that stays open, on a model that can't, and no level at all.
        assert_eq!(
            args(Family::Sol, Some(Effort::Persistent)),
            "--model gpt-6.2-sol -c model_reasoning_effort=\"max\""
        );
        assert_eq!(args(Family::Sol, None), "--model gpt-6.2-sol");
        assert_eq!(
            args(Family::Neon, None),
            "--model gemini-4-neon-xhigh --effort xhigh"
        );
        assert_eq!(args(Family::Kimi, high), "--model moonshotai/kimi-k3.1-pro");
        assert_eq!(args(Family::Local, None), "--local");
        assert_eq!(args(Family::OpenRouter, None), "");
        for (family, name) in [
            (Family::Kimi, "Kimi"),
            (Family::Glm, "GLM"),
            (Family::Mistral, "Mistral"),
        ] {
            let model = reviewed_by_id(guess(family).0).unwrap();
            assert!(model.name.starts_with(name), "{}", model.name);
        }
    }

    /// A home folder with a client that answers from a file in the login's folder and notes
    /// that it was asked.
    struct Place(PathBuf);

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Place {
        fn new() -> Self {
            let name = format!("vapor-models-{:032x}", rand::random::<u128>());
            let place = Self(std::env::temp_dir().join(name));
            fs::create_dir(&place.0).unwrap();
            place.install("");
            place
        }

        fn install(&self, extra: &str) {
            let script = format!(
                "#!/bin/sh\n{extra}\necho >> \"$CLAUDE_CONFIG_DIR/asked\"\nread -r _\nexec cat \"$CLAUDE_CONFIG_DIR/models\"\n"
            );
            write_executable(self.0.join("claude"), script, 0o700);
        }

        fn login(&self, name: &str) -> AccountRecord {
            let folder = self.0.join(name);
            fs::create_dir_all(&folder).unwrap();
            AccountRecord {
                facets: BTreeMap::new(),
                id: id(&format!("claude:{name}")),
                label: name.into(),
                provider: ProviderKind::Claude,
                host_id: None,
                pinned_host: None,
                config_dir: Some(folder.to_string_lossy().into_owned()),
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            }
        }

        fn offers(&self, login: &str, models: &[(&str, &str)]) {
            let models: Vec<_> = models
                .iter()
                .map(|(name, id)| {
                    json!({"value": name, "resolvedModel": id, "supportedEffortLevels": ["high"]})
                })
                .collect();
            let reply = json!({"type": "control_response", "response": {
                "request_id": "vapor-models", "response": {"models": models}}});
            fs::write(self.0.join(login).join("models"), format!("{reply}\n")).unwrap();
        }

        fn refresh(&self, logins: &[AccountRecord], now: Secs) -> bool {
            refresh_with(&self.0, logins, now, &|name| Some(self.0.join(name)))
        }

        fn asked(&self, login: &str) -> usize {
            let asked = fs::read(self.0.join(login).join("asked"));
            asked.unwrap_or_default().len()
        }

        fn opus(&self, login: &str) -> Option<String> {
            let login = id(&format!("claude:{login}"));
            offer(&self.0, &login, Family::Opus).map(|o| o.release)
        }
    }

    #[cfg(unix)]
    #[test]
    fn saved_proxy_reaches_native_model_catalogs() {
        use vapor_os::private_file::{Create, create_dir, open};
        const CHILD: &str = "VAPOR_TEST_PROXY_MODELS";
        if std::env::var_os(CHILD).is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join(".config/vapor");
            create_dir(&dir, true).unwrap();
            let file = open(&dir.join("managed-proxy.json"), Create::New).unwrap();
            serde_json::to_writer(file, &json!({
                "HTTPS_PROXY":"http://proxy.invalid:8123", "no_proxy":"localhost,internal.invalid"
            })).unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", tmp.path())
                .env("TMPDIR", tmp.path())
                .env("PATH", "/usr/bin:/bin")
                .args([
                    "--exact",
                    "model_cache::tests::saved_proxy_reaches_native_model_catalogs",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{result:?}"
            );
            return;
        }
        let place = Place::new();
        let require_route = r#"set -eu
test "$HTTPS_PROXY" = http://proxy.invalid:8123
test "$no_proxy" = localhost,internal.invalid"#;
        let grok = place.0.join("grok");
        let check_profile = format!(
            r#"#!/bin/sh
{require_route}
case "$*" in
    --version) echo 'grok 2.0 [unified]' ;;
    'whoami --format json') echo '{{"status":"unauthenticated","isAuthenticated":false}}' ;;
    *) exit 1 ;;
esac
"#
        );
        write_executable(&grok, check_profile, 0o700);
        assert!(
            crate::grok::whoami(&grok, &place.0, Duration::from_secs(5))
                .unwrap()
                .is_none()
        );
        place.install(require_route);
        let one = place.login("one");
        place.offers("one", &[("opus", "claude-opus-5-6")]);
        assert!(place.refresh(std::slice::from_ref(&one), 1000));
        assert_eq!(place.opus("one").as_deref(), Some("claude-opus-5-6"));

        let mut agy = one;
        agy.provider = ProviderKind::Antigravity;
        agy.id = id("agy:one");
        let program = place.0.join("agy");
        let script = format!(
            "#!/bin/sh\n{require_route}\ntest \"$1\" = models\nprintf 'claude-opus-5-5-high\\tClaude Opus 5.5 (High)\\n'\n"
        );
        write_executable(&program, script, 0o700);
        let job = Job {
            login: &agy,
            folder: agy.config_dir.clone().unwrap(),
            program,
            mark: String::new(),
        };
        fs::create_dir_all(file(&place.0).parent().unwrap()).unwrap();
        let models = ask(&job, &place.0).unwrap();
        assert!(models.iter().any(|(model, _)| model == "claude-opus-5-5"));
        let usage=antigravity::parse_agy_usage_json(r#"{"command":{"data":{"groups":[
            {"name":"Gemini Models","description":"Models within this group: Gemini 4 Neon","buckets":[
              {"id":"gemini-5h","remaining_fraction":0.95},{"id":"gemini-weekly","remaining_fraction":0}]},
            {"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5","buckets":[
              {"id":"3p-5h","remaining_fraction":0.4},{"id":"3p-weekly","remaining_fraction":0.3}]}
        ]}}}"#, 1200).unwrap();
        let allowance = antigravity::OpusAllowance::read(&usage, 1201).unwrap();
        let release = allowance.advertised_model(
            &agy,
            job.program.to_str().unwrap(),
            place.0.to_str().unwrap(),
            None,
        );
        assert_eq!(release.as_deref(), Some("claude-opus-5-5-high"));
        private_catalog(agy, &allowance, require_route);
    }

    // A verified profile builds a new command after checking login status.
    // Exercise both model lookups and make sure an interactive launch can
    // never copy the saved route into its serialized specification.
    #[cfg(unix)]
    fn private_catalog(
        mut login: AccountRecord,
        allowance: &antigravity::OpusAllowance<'_>,
        require_route: &str,
    ) {
        let home = vapor_os::paths::local_client_home()
            .unwrap()
            .canonicalize()
            .unwrap();
        assert_eq!(home, std::env::temp_dir().canonicalize().unwrap());
        let config = crate::agy_profile::create(&home).unwrap();
        let host = crate::host_identity::load_or_create_host_id(&home).unwrap();
        login.host_id = Some(host.clone());
        login.pinned_host = Some(host);
        login.config_dir = Some(config.to_str().unwrap().into());
        login.facets.insert(
            vapor_proto::AGY_PROFILE.into(),
            json!({"email":"private@example.org","version":crate::agy_profile::VERSION}),
        );
        let program = home.join("agy");
        let script = format!(
            r#"#!/bin/sh
set -eu
test "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1
if test "$*" = --version; then echo '{}'; exit 0; fi
{require_route}
case "$*" in
  '--no-server login --status') echo 'Signed in as private@example.org' ;;
  '--no-server models') printf 'claude-opus-5-5-high\tClaude Opus 5.5 (High)\n' ;;
  *) exit 1 ;;
esac
"#,
            crate::agy_profile::VERSION
        );
        write_executable(&program, script, 0o700);
        let job = Job {
            login: &login,
            folder: login.config_dir.clone().unwrap(),
            program,
            mark: String::new(),
        };
        let models = ask(&job, &home).unwrap();
        assert!(models.iter().any(|(model, _)| model == "claude-opus-5-5"));
        let bin = job.program.to_str().unwrap();
        let release = allowance.advertised_model(&login, bin, home.to_str().unwrap(), None);
        assert_eq!(release.as_deref(), Some("claude-opus-5-5-high"));
        let mut spec = vapor_core::SpawnSpec {
            program: bin.into(),
            argv: vec![],
            env: vec![],
            cwd: home.to_str().unwrap().into(),
            initial_prompt_via_queue: false,
        };
        crate::agy_profile::launch(&login, &mut spec, PATIENCE).unwrap();
        assert!(spec.argv.iter().any(|s| s == "--no-server"));
        assert!(
            !spec
                .env
                .iter()
                .any(|(key, _)| key.to_ascii_lowercase().ends_with("_proxy"))
        );
    }

    #[test]
    fn a_start_never_waits_and_uses_the_best_name_known_so_far() {
        let place = Place::new();
        let (one, two) = (place.login("one"), place.login("two"));
        assert_eq!(
            place.opus("one").as_deref(),
            Some("opus"),
            "nobody answered"
        );

        place.offers("one", &[("opus", "claude-opus-5-6")]);
        assert!(place.refresh(&[one, two], 1_000));
        assert_eq!(place.opus("one").as_deref(), Some("claude-opus-5-6"));
        assert_eq!(
            place.opus("two").as_deref(),
            Some("claude-opus-5-6"),
            "two hasn't answered, and one has"
        );
        let fable = |login| offer(&place.0, &id(login), Family::Fable).map(|o| o.release);
        assert_eq!(fable("claude:one"), None, "one is known to lack it");
        assert_eq!(fable("claude:two").as_deref(), Some("fable"));
        assert_eq!(fable("codex:one"), None, "another client");

        fs::write(file(&place.0), "{").unwrap();
        assert_eq!(place.opus("one").as_deref(), Some("opus"));
    }

    #[test]
    fn a_release_that_one_login_gets_makes_the_others_answer_again() {
        let place = Place::new();
        let logins = [place.login("one"), place.login("two")];
        place.offers("one", &[("opus", "claude-opus-5-5")]);
        assert!(place.refresh(&logins[..1], 100_000));

        // Both have it by now, and only one of them is due.
        place.offers("one", &[("opus", "claude-opus-5-6")]);
        place.offers("two", &[("opus", "claude-opus-5-6")]);
        assert!(place.refresh(&logins, 101_000));
        assert_eq!((place.asked("one"), place.asked("two")), (1, 1));
        assert!(place.refresh(&logins, 101_060));
        assert_eq!(place.opus("one").as_deref(), Some("claude-opus-5-6"));
        assert!(!place.refresh(&logins, 101_120));
        assert_eq!((place.asked("one"), place.asked("two")), (2, 1));
    }

    // [prompt.newest]
    #[test]
    fn a_login_with_less_comes_after_the_others() {
        use Effort::{High, Low, Max};
        let place = Place::new();
        let answer = |login: &str, release: &str, efforts: &[Effort]| {
            let login = id(&format!("claude:{login}"));
            let offer = Offer {
                login: login.clone(),
                family: Family::Opus,
                release: release.into(),
                efforts: efforts.into(),
            };
            let answer = Answer {
                read: 1,
                offers: vec![offer],
                ..Answer::default()
            };
            (login, answer)
        };
        let lists = Lists(BTreeMap::from([
            answer("old", "claude-opus-5-5", &[Low, High, Max]),
            answer("low", "claude-opus-5-6", &[Low, High]),
            answer("max", "claude-opus-5-6", &[Low, High, Max]),
        ]));
        let mut logins = ["old", "low", "max", "held", "new"].map(|name| place.login(name));
        logins[3].readiness = AccountReadiness::Held {
            reason: String::new(),
        };
        let takes = |family, effort| {
            let groups = lists.takes(logins.iter(), &Started::new(family, effort), 1);
            let name = |login: &AccountId| login.0.replace("claude:", "");
            let words = |group: &Vec<AccountId>| {
                let names: Vec<_> = group.iter().map(name).collect();
                names.join(" ")
            };
            groups.iter().map(words).collect::<Vec<_>>().join(", ")
        };
        // Nobody knows yet that the new one lacks something.
        assert_eq!(takes(Family::Opus, Some(High)), "low max new, old");
        assert_eq!(takes(Family::Opus, Some(Max)), "max new, low, old");
        assert_eq!(takes(Family::Opus, None), "low max new, old");
        assert_eq!(takes(Family::Fable, Some(High)), "new");
        assert_eq!(takes(Family::Sol, Some(High)), "", "another client");

        let old = &logins[0].id;
        assert!(lists.lacks(old, "claude-opus-5-6"));
        for (login, model) in [
            (&logins[2].id, "claude-opus-5-6"),
            (&logins[2].id, "claude-opus-5-5"),
            (&logins[4].id, "claude-opus-5-6"),
            (old, "claude-sonnet-5-9"),
            (old, "opus"),
        ] {
            assert!(!lists.lacks(login, model), "{login:?} {model}");
        }
        let newer = |at: usize| lists.newer(&logins[at].id, "claude-opus-5-5");
        // The last one hasn't answered.
        assert_eq!([0, 2, 4].map(newer), [false, true, false]);
        // A session that was started with an exact release has it wherever that is offered.
        let mut start = Started::new(Family::Opus, Some(High));
        let mut model = |at: usize, release: Option<&str>| {
            start.release = release.map(str::to_owned);
            lists.args(&logins[at].id, &start).unwrap()[1].clone()
        };
        for (release, runs) in [
            (None, ["claude-opus-5-5", "claude-opus-5-6"]),
            (Some("claude-opus-5-5"), ["claude-opus-5-5"; 2]),
            (
                Some("claude-opus-5-6"),
                ["claude-opus-5-5", "claude-opus-5-6"],
            ),
        ] {
            assert_eq!([0, 2].map(|at| model(at, release)), runs, "{release:?}");
        }
    }

    #[test]
    fn a_login_is_asked_again_only_when_its_answer_may_have_changed() {
        let place = Place::new();
        let login = [place.login("one")];
        place.offers("one", &[("opus", "claude-opus-5-5")]);
        assert!(place.refresh(&login, 1_000));
        assert!(!place.refresh(&login, 1_000 + FRESH - 1));
        assert_eq!(place.asked("one"), 1);

        // A login that doesn't answer keeps its list, and gets half an hour.
        fs::remove_file(place.0.join("one/models")).unwrap();
        let later = 1_000 + FRESH;
        assert!(!place.refresh(&login, later));
        assert!(!place.refresh(&login, later + RETRY - 1));
        assert_eq!(place.asked("one"), 2);
        assert_eq!(place.opus("one").as_deref(), Some("claude-opus-5-5"));

        // An update of the client brings new models.
        place.offers("one", &[("opus", "claude-opus-5-6")]);
        place.install("# newer");
        assert!(place.refresh(&login, later + 1));
        assert_eq!(place.asked("one"), 3);
        assert_eq!(place.opus("one").as_deref(), Some("claude-opus-5-6"));

        // Another sign-in under the same name shares nothing with the old one.
        let mut other = place.login("other");
        other.id = login[0].id.clone();
        assert!(!place.refresh(&[other], later + 2));
        assert_eq!(place.opus("one").as_deref(), Some("opus"));

        // A signed-out login isn't asked.
        let mut out = login.clone();
        out[0].readiness = AccountReadiness::SignedOut;
        assert!(!place.refresh(&out, later + 3));
        assert_eq!(place.asked("one"), 3);
    }

    proptest::proptest! {
        #[test]
        fn jsonc_keeps_quoted_model_ids_intact(model in ".{0,160}") {
            let quoted = serde_json::to_string(&model).unwrap();
            let mut input = format!("/* model */ {{\"model\":{quoted}, // saved\n}}").into_bytes();
            remove_comments(&mut input).unwrap();
            let parsed: Preferences = serde_json::from_slice(&input).unwrap();
            assert_eq!(parsed.model, model);
        }
    }

    // [prompt.choice] A saved family must not launch a different model.
    #[test]
    fn deepseek_flash_cannot_start_from_a_saved_family() {
        let login = id("opencode");
        let place = Place::new();
        assert!(offer(&place.0, &login, Family::DeepSeek).is_none());
    }

    #[test]
    fn opencode_offers_mistral_first_without_a_saved_choice() {
        let place = Place::new();
        let own = place.0.join(".local/share/vapor-opencode");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("allowance.json"), r#"{"connection":{}}"#).unwrap();
        let offers = Lists::default().opencode_offers(&place.0, &id("opencode"));
        assert_eq!(offers[0].family, Family::Mistral);
        assert_eq!(offers[0].release, MISTRAL_FLASH.id);
    }

    #[test]
    fn opencode_preferences_order_only_models_the_wrapper_can_start() {
        let place = Place::new();
        let home = &place.0;
        let write = |path: &str, text: &str| {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let rows = || Lists::default().opencode_offers(home, &id("opencode"));
        let families = || rows().into_iter().map(|o| o.family).collect::<Vec<_>>();
        let config = ".config/opencode/opencode.jsonc";
        let state = ".local/state/opencode/model.json";
        let kimi = guess(Family::Kimi).0;
        let deepseek = "deepseek/deepseek-v4.1-flash-1214";
        let mistral = guess(Family::Mistral).0;
        write(config, &format!(r#"{{"model":"openrouter/{mistral}"}}"#));
        write(
            state,
            &json!({"recent":[
                {"providerID":"other","modelID":kimi},
                {"providerID":"openrouter","modelID":"unknown/other"},
                {"providerID":"openrouter","modelID":deepseek},
                {"providerID":"openrouter","modelID":deepseek},
                {"providerID":"openrouter","modelID":mistral}
            ]})
            .to_string(),
        );
        assert!(rows().is_empty());
        write(
            ".local/share/vapor-opencode/allowance.json",
            r#"{"connection":{}}"#,
        );
        use Family::{Glm, Kimi, Local, Mistral, OpenRouter};
        assert_eq!(families(), [Mistral, Kimi, Glm, OpenRouter]);

        let model = ".ollama/models/manifests/registry.ollama.ai/library/qwen3-coder";
        write(&format!("{model}/latest"), "{}");
        write(
            config,
            r#"{
            // The URL is part of the string.
            "other": "https://example.invalid/*",
            "model": {"providerID":"ollama", "model":"qwen3-coder"}, /* default */
        }"#,
        );
        assert_eq!(families(), [Local, Mistral, Kimi, Glm, OpenRouter]);
        assert_eq!(rows()[0].release, "qwen3-coder:latest");

        // With two tags, OpenCode asks which one in the pane.
        write(&format!("{model}/30b"), "{}");
        assert_eq!(families(), [Mistral, Kimi, Glm, OpenRouter, Local]);
        assert!(rows()[4].release.is_empty());
        write(config, r#"{"model":"unfinished"#);
        write(state, "null");
        assert_eq!(families(), [Mistral, Kimi, Glm, OpenRouter, Local]);
    }

    #[test]
    fn opencode_shows_only_after_it_is_set_up() {
        let place = Place::new();
        assert!(opencode(&place.0).is_empty());
        let own = place.0.join(".local/share/vapor-opencode");
        fs::create_dir_all(place.0.join(".ollama/models/manifests/registry")).unwrap();
        assert!(
            opencode(&place.0).is_empty(),
            "Ollama alone sets up nothing"
        );
        // Choosing a valid local model in settings.json enables Family::Local directly.
        let config_dir = place.0.join(".config/vapor");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("settings.json"),
            r#"{"local-model":"muse-glimmer-1.5:30b"}"#,
        )
        .unwrap();
        assert_eq!(opencode(&place.0), [Family::Local]);
        assert_eq!(
            configured_local_model(&place.0).as_deref(),
            Some("muse-glimmer-1.5:30b")
        );
        // [prompt.models] A retired tag in settings cannot restore the local choice.
        fs::write(
            config_dir.join("settings.json"),
            r#"{"local-model":"deepseek-v4.1-flash:q4"}"#,
        )
        .unwrap();
        assert!(opencode(&place.0).is_empty());
        // Invalid or cloud aliases never enable Family::Local.
        fs::write(
            config_dir.join("settings.json"),
            r#"{"local-model":"remote:cloud"}"#,
        )
        .unwrap();
        assert!(opencode(&place.0).is_empty());
        fs::remove_file(config_dir.join("settings.json")).unwrap();
        fs::create_dir_all(own.join("managed/ollama")).unwrap();
        assert_eq!(opencode(&place.0), [Family::Local]);
        fs::write(own.join("allowance.json"), r#"{"connection": null}"#).unwrap();
        assert_eq!(opencode(&place.0), [Family::Local]);
        let oversized = format!(r#"{{"connection":"{}"}}"#, "x".repeat(8192));
        fs::write(own.join("allowance.json"), oversized).unwrap();
        assert_eq!(opencode(&place.0), [Family::Local]);
        fs::write(own.join("allowance.json"), r#"{"connection": "x"}"#).unwrap();
        assert_eq!(
            opencode(&place.0),
            [
                Family::Mistral,
                Family::Kimi,
                Family::Glm,
                Family::OpenRouter,
                Family::Local
            ]
        );
    }

    #[test]
    fn a_family_waits_for_its_own_meter_and_for_the_last_one_to_reset() {
        use vapor_proto::{BasisPoints, QuotaGroup, UsageSnapshot};
        const NOW: Secs = 1_000_000;
        let window = |used: u16, reset: Option<Secs>| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: reset,
            window_secs: 604_800,
        };
        let group = |name: &str, models: &[&str], weekly| QuotaGroup {
            name: name.into(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            five_hour: None,
            weekly: Some(weekly),
        };
        let usage = |weekly, groups| UsageSnapshot {
            observed_at_secs: NOW,
            weekly: Some(weekly),
            groups,
            ..UsageSnapshot::default()
        };
        let until = |until| Room::UsedUp { until };

        let mut login = Place::new().login("a");
        assert_eq!(room(&login, Family::Fable, NOW), Room::Ready, "no reading");
        let reason = claude_usage::model_limit_reason("Fable 5.2").unwrap();
        assert!(claude_usage::note_model_refusal(
            &mut login,
            reason,
            NOW - 1
        ));
        assert_eq!(room(&login, Family::Fable, NOW), until(None));
        assert_eq!(room(&login, Family::Opus, NOW), Room::Ready);
        assert_eq!(room(&login, Family::Fable, NOW + 900), Room::Ready);
        login.usage = Some(usage(window(4_000, Some(NOW + 900)), Vec::new()));
        assert_eq!(room(&login, Family::Fable, NOW), Room::Ready);
        let fable = group("fable", &["fable"], window(10_000, Some(NOW + 500)));
        login.usage = Some(usage(window(4_000, Some(NOW + 900)), vec![fable.clone()]));
        assert_eq!(room(&login, Family::Fable, NOW), until(Some(NOW + 500)));
        assert_eq!(room(&login, Family::Opus, NOW), Room::Ready);
        // The week that all models share is full too, and it resets later.
        login.usage = Some(usage(window(10_000, Some(NOW + 900)), vec![fable]));
        assert_eq!(room(&login, Family::Fable, NOW), until(Some(NOW + 900)));
        assert_eq!(room(&login, Family::Fable, NOW + 901), Room::Ready);
        // Vapor pauses a login that a session saw at a limit. Until a meter shows that limit,
        // the end of the pause is only when Vapor tries again.
        login.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + 3_300),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        let fable = room(&login, Family::Fable, NOW);
        assert_eq!(fable, until(Some(NOW + 3_300)));
        login.usage = Some(usage(window(4_000, Some(NOW + 900)), Vec::new()));
        assert_eq!(room(&login, Family::Fable, NOW), until(None));
        login.readiness = AccountReadiness::Held {
            reason: "Kept for Friday".into(),
        };
        assert_eq!(room(&login, Family::Opus, NOW), until(None));
        login.readiness = AccountReadiness::SignedOut;
        assert_eq!(room(&login, Family::Opus, NOW), Room::NoLogin);

        // Antigravity sells other companies' models from a group of their own.
        login.readiness = AccountReadiness::Ready;
        login.provider = ProviderKind::Antigravity;
        let gemini = |used| group("gemini", &[], window(used, Some(NOW + 700)));
        let other = group("3p", &[], window(10_000, Some(NOW + 800)));
        let full = window(10_000, Some(NOW + 800));
        login.usage = Some(usage(full.clone(), vec![gemini(2_000), other.clone()]));
        assert_eq!(room(&login, Family::Neon, NOW), Room::Ready);
        login.usage = Some(usage(full, vec![gemini(10_000), other]));
        assert_eq!(room(&login, Family::Neon, NOW), until(Some(NOW + 700)));
    }
}
