// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Grok Build 2 uses one home per login. The CLI owns its credentials. Its
//! exit status alone says neither who is signed in nor how a request is billed.

mod launch;
mod session;
mod writer;

use crate::{
    LaunchError, native_output,
    stage::{self, HandoffAction, HandoffSource},
    trail,
};
pub use launch::{COMMANDS, can_switch_clients, choice, conversation, replacement, resume_id};
use serde::Deserialize;
pub(crate) use session::{
    answers, completed, first_request, history, limit_digest, read_at, replies, rows,
};
pub use session::{failed_since, saved_turn, transcript, usage_path};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use vapor_core::{ProviderAdapter, SpawnSpec, mission_routing::GrokRelease};
use vapor_proto::{
    AccountRecord, AdditionalUsage, BasisPoints, HandoffBundle, ProviderKind, QuotaWindow,
    SessionId, UsageSnapshot, home::Effort,
};
pub use writer::current;

pub(crate) const FOLDER: &str = "GROK_HOME";
const KEY: &str = "grok_account";
const CLIENT: ProviderKind = ProviderKind::Grok;
const INSTALL: &str =
    "Install the unified Grok Build CLI (grok 2) from https://docs.grok.com/build/whats-new.";
pub const LOGIN: &str = "Sign in to this Grok login again.";
const METER: &str =
    "Vapor couldn't verify a weekly or monthly Grok allowance. Check grok usage --json.";
pub const PAYGO: &str = "Vapor couldn't verify a low Grok pay-as-you-go limit. In Grok billing, turn off additional usage or cap it at $1 per month or less.";
const PRIOR_PAYGO: &str =
    "Grok pay-as-you-go is enabled. Turn it off in Grok billing to use your subscription in Vapor.";
pub const UNLISTED: &str = "This login doesn't list Grok 4.7 or Grok 5 Beta. Check grok models.";
// A verified reading can also lift a hold recorded by the previous client.
const PRIOR_BILLING: &str = "Vapor needs a Grok subscription with a usage limit and pay-as-you-go disabled. Check grok usage --json.";
pub const BETA_UNLISTED: &str = "This Grok login doesn't list Grok 5 Beta. Check grok models.";
pub(crate) const CHECK_WITHIN: Duration = Duration::from_secs(45);
pub const UNVERIFIED: &str =
    "Vapor couldn't verify this Grok subscription. Check grok usage --json.";
const MODELS: &str = "Grok couldn't list the models for this login.";
const SETTINGS: &str = "Vapor needs a Grok profile without custom models or request headers. Check the profile’s config.toml or use a separate Grok login.";

/// Only these fixed explanations can enter a saved readiness record. [usage.login]
pub(crate) fn access_issue(reason: &str) -> Option<&'static str> {
    [
        UNLISTED,
        METER,
        UNVERIFIED,
        INSTALL,
        MODELS,
        PAYGO,
        PRIOR_PAYGO,
        PRIOR_BILLING,
        BETA_UNLISTED,
        SETTINGS,
    ]
    .into_iter()
    .find(|issue| *issue == reason)
}

/// A raw command can leave the release open until we check the selected
/// login. A pinned release must accept this effort itself. [prompt.models]
pub fn accepts(model: Option<&str>, effort: Option<&str>) -> bool {
    GrokRelease::ALL.into_iter().any(|r| {
        model.is_none_or(|id| r.id() == id) && effort.is_none_or(|level| r.supports(level))
    })
}

/// The native CLI also supports other credentials, agents, and model services.
/// Suppress those overrides in both the probe and the process that spends the quota.
pub(crate) const REMOVE_ENV: &[&str] = &[
    "XAI_API_KEY",
    "GROK_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "GROK_AUTH",
    "GROK_AUTH_PATH",
    "GROK_DEPLOYMENT_KEY",
    "GROK_AUTH_PROVIDER_COMMAND",
    "GROK_OIDC_ISSUER",
    "GROK_OIDC_CLIENT_ID",
    "GROK_CONFIG",
    "GROK_CONFIG_PATH",
    "GROK_MODELS_BASE_URL",
    "GROK_MODELS_LIST_URL",
    "GROK_XAI_API_BASE_URL",
    "GROK_CLI_CHAT_PROXY_BASE_URL",
    "GROK_DEFAULT_MODEL",
    "GROK_MODEL",
    "GROK_AGENT",
    "GROK_AGENT_ID",
    // The unified CLI accepts a caller-selected daemon, program, and
    // model service. A nested launch must use the enrolled profile's own.
    "GROK_AGENT_HOST_SOCKET",
    "GROK_AGENT_HOST_BUNDLE",
    "GROK_AGENT_HOST_NODE",
    "GROK_AGENT_HOST_NODE_ARGS",
    "GROK_AGENT_HOST_DENO",
    "GROK_AGENT_HOST_HOOK_SERVICE_ADDON",
    "GROK_AGENT_HOST_INITIAL_MODEL",
    "GROK_AGENT_HOST_MODEL_ENDPOINT",
    "GROK_AGENT_HOST_MODEL_ENDPOINT_KEY_HELPER",
    "GROK_AGENT_HOST_MODEL_CONTEXT_WINDOW",
    "GROK_AGENT_HOST_MODEL_VISION",
    "GROK_SESSION_ID",
];

fn environment(profile: &Path) -> [(&'static str, OsString); 3] {
    [
        (FOLDER, profile.into()),
        ("CURSOR_CONFIG_DIR", profile.join(".cursor").into()),
        // Removing inherited keys alone leaves pasted keys available in the chooser.
        ("GROK_DISABLE_API_KEY_AUTH", "1".into()),
    ]
}

pub fn set_profile(command: &mut Command, profile: &Path) {
    for k in REMOVE_ENV {
        command.env_remove(k);
    }
    command.envs(environment(profile));
}

/// A profile can define a custom model under the same ID as a native one,
/// or route background calls separately. Inspect only the presence of those
/// settings, never credential fields. Parser errors may quote private input.
/// https://docs.grok.com/build/settings/reference [usage.login]
pub fn subscription_profile(profile: &Path) -> Result<(), String> {
    inspect_settings(profile, false).map(|_| ())
}

/// A sandbox or deny rule belongs to its profile. Never assume a different
/// login enforces it. Check at launch and again when choosing a replacement.
/// Project permissions apply to Grok but would be lost in another client.
/// [limit.safe] [limit.other-client]
pub fn can_leave_login(account: &AccountRecord, cwd: &Path) -> bool {
    let Ok(profile) = folder(account) else {
        return false;
    };
    if !matches!(inspect_settings(profile, false), Ok(true)) {
        return false;
    }
    for dir in cwd.ancestors() {
        if !matches!(inspect_settings(dir, true), Ok(true)) {
            return false;
        }
        if dir.join(".git").try_exists().unwrap_or(true) {
            break;
        }
    }
    true
}

// Return only whether another login could keep these restrictions. A
// malformed or unreadable file cannot count as an unrestricted profile.
fn inspect_settings(root: &Path, project: bool) -> Result<bool, String> {
    use std::io::{ErrorKind, Read};
    const MAX: u64 = 1 << 20;
    let name = if project {
        ".grok/config.toml"
    } else {
        "config.toml"
    };
    let file = match vapor_os::private_file::open_regular_below(root, Path::new(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
        Err(_) => return Err(SETTINGS.into()),
    };
    let mut text = String::new();
    file.take(MAX + 1)
        .read_to_string(&mut text)
        .map_err(|_| SETTINGS)?;
    if text.len() as u64 > MAX {
        return Err(SETTINGS.into());
    }
    let config = toml_edit::Document::parse(text.as_str()).map_err(|_| SETTINGS)?;
    let populated = |item: &toml_edit::Item| item.as_table_like().is_none_or(|t| !t.is_empty());
    let has = |key: &str| config.get(key).is_some_and(populated);
    if project {
        return Ok(!has("permission"));
    }
    if has("model")
        || config.get("models").is_some_and(|m| {
            m.as_table_like()
                .is_none_or(|t| t.get("extra_headers").is_some_and(populated))
        })
    {
        return Err(SETTINGS.into());
    }
    Ok(![
        "sandbox",
        "permission",
        "tools",
        "toolset",
        "goal",
        "hooks",
        "features",
        "subagents",
        "memory",
        "compat",
        "plugins",
        "mcp_servers",
    ]
    .into_iter()
    .any(has))
}

/// The only eligible process is the enrolled CLI with its profile, the
/// native key chooser disabled, and an exact named session and release.
/// The host removes inherited overrides on spawn. [usage.login]
pub fn local_subscription(spec: &SpawnSpec) -> bool {
    let Some((_, folder)) = spec.env.iter().find(|(key, _)| key == FOLDER) else {
        return false;
    };
    let profile = Path::new(folder);
    profile.is_absolute()
        && environment(profile).into_iter().all(|(key, value)| {
            let mut assigned = spec.env.iter().filter(|(k, _)| k == key);
            assigned.next().is_some_and(|(_, v)| v.as_str() == value) && assigned.next().is_none()
        })
        && !spec
            .env
            .iter()
            .any(|(k, _)| REMOVE_ENV.contains(&k.as_str()))
        && subscription_profile(profile).is_ok()
        && launch::conversation(&spec.argv).is_some()
        && matches!(launch::requested(&spec.argv), Ok((Some(_), _)))
}

pub fn verified_program(name: &str) -> Result<PathBuf, String> {
    let home = vapor_os::paths::local_client_home();
    crate::installation::locate(name, home.as_deref()).ok_or_else(|| INSTALL.to_owned())
}

pub fn folder(account: &AccountRecord) -> Result<&Path, String> {
    account
        .config_dir
        .as_deref()
        .map(Path::new)
        .filter(|dir| account.provider == CLIENT && dir.is_absolute() && dir.is_dir())
        .ok_or_else(|| "Choose a Grok login with its own profile folder.".into())
}

/// The address is for the picker. A team change at the same address is a
/// different subscription, even if the person gave the login a nickname.
#[derive(PartialEq, Eq)]
pub struct Identity {
    pub email: String,
    pub key: String,
}

pub fn bind(account: &mut AccountRecord, key: &str) {
    if account.provider == CLIENT && trail::valid_account_key(key) {
        account.facets.insert(KEY.into(), key.into());
    }
}

pub fn binding(account: &AccountRecord) -> Option<&str> {
    let key = account.facets.get(KEY)?.as_str()?;
    (account.provider == CLIENT && trail::valid_account_key(key)).then_some(key)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Person {
    #[serde(alias = "userEmail")]
    email: Option<String>,
    user_id: Option<Id>,
    team_id: Option<Id>,
}

#[derive(Deserialize, PartialEq)]
#[serde(untagged)]
enum Id {
    Text(String),
    Number(u64),
}

impl Id {
    fn text(self) -> Option<String> {
        match self {
            Self::Text(s) if !s.is_empty() && s.len() <= 256 && !s.contains(char::is_control) => {
                Some(s)
            }
            Self::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Who {
    is_authenticated: bool,
    status: String,
    #[serde(flatten)]
    person: Person,
    #[serde(alias = "userInfo")]
    user: Option<Person>,
}

fn identity(
    bytes: &[u8],
    about: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Option<Identity>, String> {
    let who: Who = serde_json::from_slice(bytes).map_err(|_| LOGIN)?;
    if !who.is_authenticated && who.status == "unauthenticated" {
        return Ok(None);
    }
    if !who.is_authenticated || who.status != "authenticated" {
        return Err(LOGIN.into());
    }
    let mut p = who.person;
    if let Some(user) = who.user {
        fn conflicts<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> bool {
            matches!((a, b), (Some(a), Some(b)) if a != b)
        }
        if conflicts(&p.email, &user.email)
            || conflicts(&p.user_id, &user.user_id)
            || conflicts(&p.team_id, &user.team_id)
        {
            return Err(LOGIN.into());
        }
        p.email = user.email.or(p.email);
        p.user_id = user.user_id.or(p.user_id);
        p.team_id = user.team_id.or(p.team_id);
    }
    // Some versions print only the sign-in state. The CLI also exposes an
    // account address in `about --json`. It must never vouch for sign-in.
    if p.email.is_none() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct About {
            user_email: String,
        }
        p.email = Some(
            serde_json::from_slice::<About>(&about()?)
                .map_err(|_| LOGIN)?
                .user_email,
        );
    }
    let email = p
        .email
        .filter(|s| {
            s.len() <= 320
                && !s.contains(char::is_control)
                && !s.contains(char::is_whitespace)
                && s.split_once('@')
                    .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
        })
        .ok_or(LOGIN)?
        .to_ascii_lowercase();
    let user = match p.user_id {
        Some(id) => id.text().ok_or(LOGIN)?,
        None => email.clone(),
    };
    let team = match p.team_id {
        Some(id) => id.text().ok_or(LOGIN)?,
        None => String::new(),
    };
    let subject = format!("{user}\n{team}");
    Ok(Some(Identity {
        email,
        key: trail::account_key(CLIENT, &subject),
    }))
}

struct Native<'a> {
    program: &'a Path,
    profile: &'a Path,
    deadline: Instant,
}

impl Native<'_> {
    fn read(&self, args: &[&str], error: &'static str) -> Result<Vec<u8>, String> {
        if !self.profile.is_absolute() || (!self.profile.is_dir() && args != ["--version"]) {
            return Err(LOGIN.into());
        }
        let mut cmd = Command::new(self.program);
        set_profile(&mut cmd, self.profile);
        cmd.envs(crate::proxy::client()?)
            .args(args)
            .current_dir(if self.profile.is_dir() {
                self.profile
            } else {
                Path::new("/")
            })
            .env("NO_COLOR", "1")
            .env("NO_OPEN_BROWSER", "1");
        let timeout = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(error)?;
        let (status, bytes) = native_output::read(cmd, timeout, 256 * 1024).map_err(|_| error)?;
        status
            .success()
            .then_some(bytes)
            .ok_or_else(|| error.to_owned())
    }

    fn version(&self) -> Result<(), String> {
        let out = self.read(&["--version"], INSTALL)?;
        let text = std::str::from_utf8(&out).map_err(|_| INSTALL)?;
        if text.starts_with("grok 2.") && text.trim_end().ends_with("[unified]") {
            Ok(())
        } else {
            Err(INSTALL.into())
        }
    }

    fn who(&self) -> Result<Option<Identity>, String> {
        identity(&self.read(&["whoami", "--format", "json"], LOGIN)?, || {
            self.read(&["about", "--json"], LOGIN)
        })
    }
}

pub fn version(program: &Path, profile: &Path, timeout: Duration) -> Result<(), String> {
    Native {
        program,
        profile,
        deadline: Instant::now() + timeout,
    }
    .version()
}

pub fn whoami(
    program: &Path,
    profile: &Path,
    timeout: Duration,
) -> Result<Option<Identity>, String> {
    let cli = Native {
        program,
        profile,
        deadline: Instant::now() + timeout,
    };
    cli.version()?;
    cli.who()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    status: String,
    plan: String,
    period: String,
    used_percent: f64,
    resets_at: String,
    pay_as_you_go: AdditionalUsage,
    partial_failure: serde_json::Value,
}

// [usage.actions] Compare the total cap, never the balance left this month.
// A top-up setting says nothing about the amount of prepaid credit available.
fn billing_hold(extra: AdditionalUsage) -> Option<&'static str> {
    match extra {
        AdditionalUsage::Disabled => None,
        AdditionalUsage::Limited {
            limit_cents: Some(limit),
            used_cents: Some(used),
        } if limit <= 100 && used <= limit => None,
        _ => Some(PAYGO),
    }
}

pub struct Reading {
    /// For the local sign-in display only. The account key identifies the subscription.
    pub email: String,
    pub usage: UsageSnapshot,
    pub plan: String,
    pub release: GrokRelease,
    pub additional_usage: AdditionalUsage,
}

fn usage(bytes: &[u8], now: u64, email: String, release: GrokRelease) -> Result<Reading, String> {
    let m: Meter = serde_json::from_slice(bytes).map_err(|_| METER)?;
    if m.status != "ok"
        || !m.partial_failure.is_null()
        || m.plan.trim().is_empty()
        || m.plan.len() > 128
        || m.plan.contains(char::is_control)
        || !(0.0..=100.0).contains(&m.used_percent)
    {
        return Err(METER.into());
    }
    let days = match m.period.as_str() {
        "weekly" => 7,
        "monthly" => 30,
        _ => return Err(METER.into()),
    };
    let reset = vapor_os::time::parse_rfc3339_to_unix_secs(&m.resets_at)
        .filter(|reset| *reset > now)
        .ok_or(METER)?;
    let used = if m.used_percent == 100.0 {
        BasisPoints::FULL
    } else {
        BasisPoints((m.used_percent * 100.).round().min(9999.) as u16)
    };
    Ok(Reading {
        email,
        plan: m.plan,
        release,
        additional_usage: m.pay_as_you_go,
        usage: UsageSnapshot {
            observed_at_secs: now,
            weekly: Some(QuotaWindow {
                used,
                window_secs: days * 86_400,
                resets_at_secs: Some(reset),
            }),
            ..Default::default()
        },
    })
}

/// Only the exact native id in a model row. An unauthenticated CLI can list
/// custom models, even under the same name, so this is only one of the checks.
fn listed(bytes: &[u8], requested: Option<GrokRelease>) -> Result<GrokRelease, ProbeError> {
    let invalid = || ProbeError::Unavailable(MODELS.into());
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    if text
        .lines()
        .any(|line| line.trim() == "You are not authenticated.")
    {
        return Err(invalid());
    }
    let mut lines = text.lines();
    if !lines.any(|l| l.trim() == "Available models:") {
        return Err(invalid());
    }
    let mut saw_offer = false;
    let newest = lines
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map_while(|line| line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")))
        .filter_map(|id| GrokRelease::parse(id.strip_suffix(" (default)").unwrap_or(id)))
        .inspect(|_| saw_offer = true)
        .filter(|release| requested.is_none_or(|want| want == *release))
        .max();
    newest.ok_or_else(|| match requested {
        Some(release) if saw_offer => ProbeError::NotListed(release),
        _ => ProbeError::Unavailable(UNLISTED.into()),
    })
}

/// Only an explicit sign-out or a different owner can remove a sign-in.
/// A timeout, incomplete reply, or absent meter has no such authority.
#[derive(Debug, PartialEq, Eq)]
pub enum ProbeError {
    SignedOut,
    NotListed(GrokRelease),
    Unavailable(String),
}

impl From<String> for ProbeError {
    fn from(reason: String) -> Self {
        Self::Unavailable(reason)
    }
}

impl ProbeError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::SignedOut => LOGIN,
            Self::NotListed(GrokRelease::FiveBeta) => BETA_UNLISTED,
            Self::NotListed(GrokRelease::FourSeven) => {
                "This Grok login doesn't list Grok 4.7. Check grok models."
            }
            Self::Unavailable(why) => access_issue(why).unwrap_or(UNVERIFIED),
        }
    }
}

/// Check the particular model, since a default and a named model can be
/// billed differently. Never borrow another login's beta entitlement. [prompt.models]
pub fn probe(
    program: &Path,
    account: &AccountRecord,
    now: u64,
    deadline: Instant,
) -> Result<Reading, ProbeError> {
    probe_for(program, account, now, deadline, None)
}

fn probe_for(
    program: &Path,
    account: &AccountRecord,
    now: u64,
    deadline: Instant,
    requested: Option<GrokRelease>,
) -> Result<Reading, ProbeError> {
    let cli = Native {
        program,
        profile: folder(account)?,
        deadline,
    };
    let expected = binding(account).ok_or(ProbeError::SignedOut)?;
    subscription_profile(cli.profile)?;
    cli.version()?;
    let owner = || {
        cli.who()
            .map_err(|_| ProbeError::Unavailable(UNVERIFIED.into()))?
            .filter(|identity| identity.key == expected)
            .ok_or(ProbeError::SignedOut)
    };
    let before = owner()?;
    let recheck = || -> Result<(), ProbeError> {
        if owner()? != before {
            return Err(ProbeError::SignedOut);
        }
        subscription_profile(cli.profile)?;
        Ok(())
    };
    // Usage alone can succeed even for a model the login cannot start.
    let release = match listed(&cli.read(&["models"], MODELS)?, requested) {
        Err(missing @ ProbeError::NotListed(_)) => {
            // A reply from a different owner cannot authorize trying another login.
            recheck()?;
            return Err(missing);
        }
        answer => answer?,
    };
    let result = usage(
        &cli.read(&["--model", release.id(), "usage", "--json"], UNVERIFIED)?,
        now,
        before.email.clone(),
        release,
    )?;
    recheck()?;
    Ok(result)
}

pub(crate) fn catalog(
    program: &Path,
    account: &AccountRecord,
    deadline: Instant,
) -> Result<Vec<(String, Vec<Effort>)>, String> {
    let found = probe(program, account, vapor_os::time::now_secs(), deadline)
        .map_err(|e| e.reason().to_owned())?;
    Ok(found.models())
}

impl Reading {
    pub fn blocked(&self) -> Option<&'static str> {
        billing_hold(self.additional_usage)
    }

    // Grok Build fixes Plus and the legacy Start plan at medium.
    // https://docs.grok.com/build/agents-window/help/models-and-usage/grok-4-7
    fn efforts(&self) -> &'static [Effort] {
        if self.release == GrokRelease::FourSeven
            && matches!(
                self.plan.trim().to_ascii_lowercase().as_str(),
                "plus" | "grok plus" | "supergrok plus" | "start" | "grok build start"
            )
        {
            &[Effort::Medium]
        } else {
            self.release.efforts()
        }
    }

    pub fn models(&self) -> Vec<(String, Vec<Effort>)> {
        if self.blocked().is_some() {
            Vec::new()
        } else {
            vec![(self.release.id().into(), self.efforts().to_vec())]
        }
    }
}

/// Finish an unpinned launch only after the same owner confirms the exact
/// named-model meter. On any failure no arguments have changed. [usage.login]
pub(crate) fn prepare(
    program: &Path,
    account: &AccountRecord,
    argv: &mut Vec<String>,
    preferred: Option<Effort>,
) -> Result<(), LaunchError> {
    let (pin, effort) = launch::requested(argv)?;
    let found = probe_for(
        program,
        account,
        vapor_os::time::now_secs(),
        Instant::now() + CHECK_WITHIN,
        pin,
    )
    .map_err(|err| match err {
        ProbeError::NotListed(_) => LaunchError::NotOffered(err.reason().into()),
        ProbeError::SignedOut => LaunchError::Stop(LOGIN.into()),
        ProbeError::Unavailable(reason) => LaunchError::Stop(reason),
    })?;
    if let Some(reason) = found.blocked() {
        return Err(LaunchError::Stop(reason.into()));
    }
    if found
        .usage
        .weekly
        .as_ref()
        .is_none_or(|w| w.used == BasisPoints::FULL)
    {
        return Err(LaunchError::Stop(
            "This Grok login has used its allowance. Check grok usage --json.".into(),
        ));
    }
    if effort.is_some_and(|level| !found.efforts().iter().any(|e| e.name() == level)) {
        return Err(LaunchError::NotOffered(format!(
            "{} on this login accepts {} effort. Omit --effort to use its default.",
            found.release.id(),
            found
                .efforts()
                .iter()
                .map(|e| e.name())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if effort.is_none()
        && let Some(want) = preferred
        && let Some(level) = vapor_core::strength::level(want, found.efforts())
    {
        argv.splice(0..0, ["--effort".into(), level.name().into()]);
    }
    if pin.is_none() {
        argv.splice(0..0, ["--model".into(), found.release.id().into()]);
    }
    Ok(())
}

pub struct GrokAdapter;

impl ProviderAdapter for GrokAdapter {
    fn kind(&self) -> ProviderKind {
        CLIENT
    }
    fn supports_images(&self) -> bool {
        true
    }
    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        cwd: &str,
        model: Option<&str>,
        extra: &[String],
    ) -> Result<SpawnSpec, String> {
        let profile = folder(account)?;
        binding(account).ok_or(LOGIN)?;
        let argv = launch::arguments(model, extra)?;
        if let Some(id) = resume_id(&argv)
            && transcript(profile, cwd, &id).is_none()
        {
            return Err("Open the Grok session in its original folder and login.".into());
        }
        Ok(SpawnSpec {
            program: crate::program(CLIENT),
            argv,
            env: environment(profile)
                .into_iter()
                .map(|(k, p)| (k.to_owned(), p.to_string_lossy().into_owned()))
                .collect(),
            cwd: cwd.into(),
            initial_prompt_via_queue: false,
        })
    }

    fn build_handoff(
        &self,
        session: &SessionId,
        cwd: &str,
        from: &AccountRecord,
        to: &AccountRecord,
        tail: &str,
        dir: &Path,
    ) -> Result<HandoffBundle, String> {
        stage::portable_handoff(
            session,
            cwd,
            from,
            to,
            tail,
            dir,
            HandoffSource {
                path: None,
                action: HandoffAction::Recap,
                previous: None,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn identity(bytes: &[u8]) -> Result<Option<Identity>, String> {
        super::identity(bytes, || Err(LOGIN.into()))
    }

    // [usage.login] A custom model has the same display in "grok models" as a native id.
    #[test]
    fn grok_subscription_keeps_custom_models_and_headers_out_of_the_billing_path() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("config.toml");
        assert_eq!(subscription_profile(profile.path()), Ok(()));
        for allowed in [
            "",
            "[models]\ndefault = 'grok-4.7'\n[permission]\nprofile = 'strict'",
            "[models]\nextra_headers={}\n[model]",
            "[permissions]\nallow = ['Read']",
        ] {
            std::fs::write(&path, allowed).unwrap();
            assert_eq!(subscription_profile(profile.path()), Ok(()));
        }
        for custom in [
            "[model.'grok-4.7']\nbase_url = 'https://fixture.invalid/v1'",
            "model = { 'grok-5-beta' = { env_key = 'FIXTURE' } }",
            "models.extra_headers = { 'X-Route' = 'other' }",
            "model.billed.model = 'grok-4.7'\n[models]\nsession_summary = 'billed'",
            "[model",
            "[models]\nextra_headers = 0",
        ] {
            std::fs::write(&path, custom).unwrap();
            assert_eq!(subscription_profile(profile.path()).unwrap_err(), SETTINGS);
        }
        std::fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
        assert!(subscription_profile(profile.path()).is_err());
    }

    // [usage.login] A custom socket or model endpoint can belong to a different payer.
    #[test]
    fn grok_native_processes_ignore_inherited_agent_host_overrides() {
        let mut cmd = Command::new("grok");
        let overrides = [
            "GROK_AGENT_HOST_SOCKET",
            "GROK_AGENT_HOST_INITIAL_MODEL",
            "GROK_AGENT_HOST_MODEL_ENDPOINT",
            "GROK_AGENT_HOST_MODEL_ENDPOINT_KEY_HELPER",
            "GROK_AGENT_HOST_BUNDLE",
            "GROK_AGENT_HOST_NODE_ARGS",
            "GROK_AGENT_HOST_HOOK_SERVICE_ADDON",
        ];
        for key in overrides {
            cmd.env(key, "fixture");
        }
        cmd.env("GROK_SANDBOX", "strict");
        set_profile(&mut cmd, Path::new("/profiles/grok"));
        for key in overrides {
            assert!(
                cmd.get_envs().any(|(k, v)| k == key && v.is_none()),
                "{key}"
            );
        }
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "GROK_SANDBOX" && v.is_some_and(|v| v == "strict"))
        );
    }

    #[test]
    fn the_account_address_never_creates_a_sign_in() {
        let signed = br#"{"status":"authenticated","isAuthenticated":true}"#;
        let about = || Ok(br#"{"userEmail":"Grok@example.com"}"#.to_vec());
        let person = super::identity(signed, about).unwrap().unwrap();
        assert_eq!(person.email, "grok@example.com");
        assert!(
            super::identity(
                br#"{"status":"unauthenticated","isAuthenticated":false}"#,
                || panic!()
            )
            .unwrap()
            .is_none()
        );
        assert!(super::identity(signed, || Ok(br#"{"userEmail":null}"#.to_vec())).is_err());
    }

    #[test]
    fn the_status_user_info_takes_part_in_the_subscription_key() {
        // Grok's whoami follows the agent status JSON contract.
        let nested = identity(
            br#"{"status":"authenticated","isAuthenticated":true,
            "userInfo":{"email":"me@example.org","userId":42,"teamId":"alpha"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(nested.email, "me@example.org");
        assert_eq!(nested.key, trail::account_key(CLIENT, "42\nalpha"));
        for bad in [
            r#""userId":7"#,
            r#""teamId":"beta""#,
            r#""email":"someone@example.org""#,
        ] {
            let status = format!(
                r#"{{"status":"authenticated","isAuthenticated":true,{bad},
                "userInfo":{{"email":"me@example.org","userId":42,"teamId":"alpha"}}}}"#
            );
            assert!(identity(status.as_bytes()).is_err());
        }
    }

    #[test]
    fn usage_actions_check_identity_and_billing_independently() {
        assert!(
            identity(br#"{"status":"unauthenticated","isAuthenticated":false}"#)
                .unwrap()
                .is_none()
        );
        for bad in [
            r#"{}"#,
            r#"{"status":"authenticated","isAuthenticated":false}"#,
            r#"{"status":"authenticated","isAuthenticated":true,"email":"\u001b@x"}"#,
        ] {
            assert!(identity(bad.as_bytes()).is_err());
        }
        let signed = |team| {
            identity(
                json!({"status":"authenticated","isAuthenticated":true,
            "user":{"email":"A@example.org","userId":"abc","teamId":team}})
                .to_string()
                .as_bytes(),
            )
            .unwrap()
            .unwrap()
        };
        assert_ne!(signed(1).key, signed(2).key);
        let meter = json!({"status":"ok","plan":"Pro","period":"weekly","usedPercent":42.5,
            "resetsAt":"2026-06-08T00:00:00Z","payAsYouGo":{"mode":"disabled"},"partialFailure":null});
        let read = |v: &serde_json::Value| {
            usage(
                v.to_string().as_bytes(),
                1780272000,
                signed(1).email,
                GrokRelease::FourSeven,
            )
        };
        let w = read(&meter).unwrap().usage.weekly.unwrap();
        assert_eq!(
            (w.used, w.window_secs, w.resets_at_secs),
            (BasisPoints(4250), 604800, Some(1780876800))
        );
        for (key, v) in [
            ("status", json!("apiKey")),
            ("status", json!("modelEndpoint")),
            ("payAsYouGo", json!({"mode":"unrecognized"})),
            ("payAsYouGo", json!(null)),
            ("usedPercent", json!(null)),
            ("usedPercent", json!(-1)),
            ("usedPercent", json!(101)),
            ("period", json!("annual")),
            ("resetsAt", json!("2026-02-29T00:00:00Z")),
            ("resetsAt", json!("2026-05-29T00:00:00Z")),
            ("partialFailure", json!("timeout")),
        ] {
            let mut bad = meter.clone();
            bad[key] = v;
            assert!(read(&bad).is_err(), "{key}");
        }
        for mode in ["unlimited", "limited", "noPersonalLimit"] {
            let mut using_extra = meter.clone();
            using_extra["payAsYouGo"]["mode"] = json!(mode);
            let blocked = read(&using_extra).unwrap();
            assert_eq!(blocked.blocked(), Some(PAYGO));
            assert!(blocked.models().is_empty());
            assert_eq!(blocked.usage.weekly.unwrap().used, BasisPoints(4250));
        }
        for plan in ["Plus", "Grok Build Start"] {
            let mut fixed = meter.clone();
            fixed["plan"] = json!(plan);
            assert_eq!(
                read(&fixed).unwrap().models(),
                vec![("grok-4.7".to_owned(), vec![Effort::Medium])]
            );
        }
        let mut month = meter.clone();
        month["period"] = json!("monthly");
        month["usedPercent"] = json!(100);
        let w = read(&month).unwrap().usage.weekly.unwrap();
        assert_eq!((w.used, w.window_secs), (BasisPoints::FULL, 2592000));
    }

    // [usage.actions] The cap applies to the whole month. A large cap
    // with one cent left must not qualify for the next month.
    #[test]
    fn a_small_grok_cap_allows_included_usage_only_with_a_verified_limit() {
        let read = |extra| {
            let meter = json!({"status":"ok","plan":"Premium","period":"weekly","usedPercent":0,
                "resetsAt":"2026-06-08T00:00:00Z","payAsYouGo":extra,"partialFailure":null});
            usage(
                meter.to_string().as_bytes(),
                1780272000,
                "dev@example.org".into(),
                GrokRelease::FourSeven,
            )
        };
        for (limit, spent) in [(100, 0), (100, 99), (35, 35), (0, 0)] {
            let found =
                read(json!({"mode":"limited","limitCents":limit,"usedCents":spent})).unwrap();
            assert_eq!(found.blocked(), None);
            assert_eq!(found.models()[0].0, "grok-4.7");
        }
        for extra in [
            json!({"mode":"limited","limitCents":101,"usedCents":100}),
            json!({"mode":"limited","limitCents":5000,"usedCents":5000}),
            json!({"mode":"limited","limitCents":100,"usedCents":101}),
            json!({"mode":"limited","limitCents":100}),
            json!({"mode":"limited","usedCents":0}),
            json!({"mode":"unlimited","limitCents":1,"usedCents":0}),
            json!({"mode":"noPersonalLimit","limitCents":1,"usedCents":0}),
        ] {
            let found = read(extra).unwrap();
            assert_eq!(found.blocked(), Some(PAYGO));
            assert!(found.models().is_empty());
            assert_eq!(found.usage.weekly.unwrap().window_secs, 604800);
        }
        for bad in [
            json!(null),
            json!("1"),
            json!(100.5),
            json!(-1),
            json!(false),
            json!({}),
        ] {
            for key in ["limitCents", "usedCents"] {
                let mut extra = json!({"mode":"limited","limitCents":100,"usedCents":0});
                extra[key] = bad.clone();
                assert!(!read(extra).is_ok_and(|found| found.blocked().is_none()));
            }
        }
    }

    proptest::proptest! {
        // [usage.actions] Only a consistent, complete, small cap can pass.
        #[test]
        fn grok_never_uses_an_amount_remaining_as_the_limit(
            limit in proptest::prop_oneof![0u64..201, proptest::prelude::any::<u64>()],
            used in proptest::prop_oneof![0u64..201, proptest::prelude::any::<u64>()],
        ) {
            let extra: AdditionalUsage = serde_json::from_str(&format!(
                r#"{{"mode":"limited","limitCents":{limit},"usedCents":{used}}}"#
            )).unwrap();
            proptest::prop_assert_eq!(billing_hold(extra).is_none(), used <= limit && limit <= 100);
        }
    }

    // [prompt.models] A missing or unreadable catalog cannot authorize
    // trying another login, even when the command names a release.
    #[test]
    fn a_broken_list_is_not_a_verified_model_mismatch() {
        for catalog in [
            "Available models:",
            "Available models:\n-- request interrupted --",
            "Available models:\n  - grok-5-beta-fast",
            "Available models:\nCustom:\n  - grok-4.7",
            "You are not authenticated.\nAvailable models:\n  * grok-4.7",
        ] {
            assert!(
                matches!(
                    listed(catalog.as_bytes(), Some(GrokRelease::FiveBeta)),
                    Err(ProbeError::Unavailable(_))
                ),
                "{catalog}"
            );
        }
    }

    #[test]
    fn the_catalog_requires_an_exact_model_row() {
        use GrokRelease::*;
        let old = b"Available models:\n  * grok-4.7 (default)\n  - grok-4.6\n  - grok-4.5\n";
        let both = b"Available models:\n  * grok-4.7 (default)\n  - grok-5-beta\n";
        assert_eq!(listed(old, None), Ok(FourSeven));
        assert_eq!(listed(both, None), Ok(FiveBeta));
        assert_eq!(listed(both, Some(FourSeven)), Ok(FourSeven));
        assert_eq!(
            listed(old, Some(FiveBeta)),
            Err(ProbeError::NotListed(FiveBeta))
        );
        assert_eq!(
            listed(b"Available models:\n  * grok-5-beta (default)\n", None),
            Ok(FiveBeta)
        );
        for input in [
            "You are not authenticated.\nAvailable models:\n  - grok-5-beta",
            "Default model: grok-5-beta",
            "Available models:\n  - grok-5-beta-fast",
            "Available models:\n  - grok-4.5\nCustom:\n  - grok-4.7",
            "  - grok-5-beta",
        ] {
            assert!(listed(input.as_bytes(), None).is_err());
        }
    }
}
