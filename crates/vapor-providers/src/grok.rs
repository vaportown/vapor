// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Grok Build 2 uses one home per login. The CLI owns its credentials. Its
//! exit status alone says neither who is signed in nor how a request is billed.

mod session;
use crate::{
    native_output,
    stage::{self, HandoffAction, HandoffSource},
    trail,
};
use serde::Deserialize;
pub(crate) use session::{answers, completed, first_request, history, records, rows};
pub use session::{failed_since, saved_turn, transcript, usage_path};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use vapor_core::{ProviderAdapter, SpawnSpec, mission_routing::GROK_5_BETA};
use vapor_proto::{
    AccountRecord, BasisPoints, HandoffBundle, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
    home::Effort,
};

pub(crate) const FOLDER: &str = "GROK_HOME";
const KEY: &str = "grok_account";
const CLIENT: ProviderKind = ProviderKind::Grok;
const INSTALL: &str =
    "Install the unified Grok Build CLI (grok 2) from https://docs.grok.com/build/whats-new.";
pub const LOGIN: &str = "Sign in to this Grok login again.";
const METER: &str = "Vapor needs a Grok subscription with a usage limit and pay-as-you-go disabled. Check grok usage --json.";
pub const UNLISTED: &str = "This Grok login doesn't list Grok 5 Beta. Check grok models.";
pub const UNVERIFIED: &str =
    "Vapor couldn't verify this Grok subscription. Check grok usage --json.";
const MODELS: &str = "Grok couldn't list the models for this login.";

/// Only these fixed explanations can enter a saved readiness record. [usage.login]
pub(crate) fn access_issue(reason: &str) -> Option<&'static str> {
    [UNLISTED, METER, UNVERIFIED, INSTALL, MODELS]
        .into_iter()
        .find(|issue| *issue == reason)
}

const EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];

pub fn effort(value: &str) -> bool {
    EFFORTS.into_iter().any(|e| e.name() == value)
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
        cmd.args(args)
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
    pay_as_you_go: Extra,
    partial_failure: serde_json::Value,
}

#[derive(Deserialize)]
struct Extra {
    mode: String,
}

pub struct Reading {
    /// For the local sign-in display only. The account key identifies the subscription.
    pub email: String,
    pub usage: UsageSnapshot,
    pub plan: String,
    pub offered: bool,
}

fn usage(bytes: &[u8], now: u64, email: String) -> Result<Reading, String> {
    let m: Meter = serde_json::from_slice(bytes).map_err(|_| METER)?;
    if m.status != "ok"
        || m.pay_as_you_go.mode != "disabled"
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
        offered: false,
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
fn listed(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    if text
        .lines()
        .any(|line| line.trim() == "You are not authenticated.")
    {
        return false;
    }
    let mut rows = text
        .lines()
        .skip_while(|l| l.trim() != "Available models:")
        .skip(1);
    rows.any(|l| {
        let line = l.trim();
        let Some(id) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) else {
            return false;
        };
        id.strip_suffix(" (default)").unwrap_or(id) == GROK_5_BETA
    })
}

/// Only an explicit sign-out or a different owner can remove a sign-in.
/// A timeout, incomplete reply, or absent meter has no such authority.
#[derive(Debug, PartialEq, Eq)]
pub enum ProbeError {
    SignedOut,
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
    let cli = Native {
        program,
        profile: folder(account)?,
        deadline,
    };
    let expected = binding(account).ok_or(ProbeError::SignedOut)?;
    cli.version()?;
    let owner = || {
        cli.who()
            .map_err(|_| ProbeError::Unavailable(UNVERIFIED.into()))?
            .filter(|identity| identity.key == expected)
            .ok_or(ProbeError::SignedOut)
    };
    let before = owner()?;
    let mut result = usage(
        &cli.read(&["--model", GROK_5_BETA, "usage", "--json"], METER)?,
        now,
        before.email.clone(),
    )?;
    result.offered = listed(&cli.read(&["models"], MODELS)?);
    if owner()? != before {
        return Err(ProbeError::SignedOut);
    }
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
    pub fn models(&self) -> Vec<(String, Vec<Effort>)> {
        if self.offered {
            vec![(GROK_5_BETA.into(), EFFORTS.to_vec())]
        } else {
            Vec::new()
        }
    }
}

pub fn confirm(
    program: &Path,
    account: &AccountRecord,
    timeout: Duration,
) -> Result<Reading, String> {
    let found = probe(
        program,
        account,
        vapor_os::time::now_secs(),
        Instant::now() + timeout,
    )
    .map_err(|e| e.reason().to_owned())?;
    if !found.offered {
        return Err(UNLISTED.into());
    }
    if found
        .usage
        .weekly
        .as_ref()
        .is_none_or(|w| w.used == BasisPoints::FULL)
    {
        return Err("This Grok login has used its allowance. Check grok usage --json.".into());
    }
    Ok(found)
}

/// The native commands and aliases must never become the first prompt.
pub const COMMANDS: &[&str] = &[
    "about",
    "agent",
    "agent-host",
    "ah",
    "automations",
    "bedrock",
    "clone",
    "cloud",
    "completions",
    "dashboard",
    "doctor",
    "du",
    "disk-usage",
    "env",
    "export",
    "generate-rule",
    "rule",
    "help",
    "inspect",
    "leader",
    "login",
    "logout",
    "mcp",
    "memory",
    "models",
    "persist",
    "plugin",
    "sessions",
    "setup",
    "team",
    "trace",
    "update",
    "usage",
    "version",
    "v",
    "whoami",
    "worker",
    "worktree",
    "wrap",
];

/// No shorthand such as "auto", a model from an endpoint, or a resume
/// by title. These would let the launch spend a different subscription.
struct Options<'a> {
    flags: Vec<String>,
    session: Option<(&'static str, String)>,
    prompt: &'a [String],
    single: Option<&'a str>,
    output: Option<&'a str>,
}

fn options<'a>(model: Option<&str>, extra: &'a [String]) -> Result<Options<'a>, String> {
    let mut options = extra
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .enumerate();
    let mut prompt = extra
        .iter()
        .position(|a| a == "--")
        .map_or(&[][..], |at| &extra[at + 1..]);
    let mut release = model;
    let mut level = None;
    let mut session = None;
    let mut single = None;
    let mut output = None;
    let mut argv = Vec::new();
    while let Some((at, arg)) = options.next() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(a, b)| (a, Some(b)));
        let mut next = || {
            value
                .or_else(|| options.next().map(|(_, v)| v))
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| format!("Supply a value for {name}."))
        };
        match name {
            "--model" | "-m" if release.is_none() => release = Some(next()?),
            "--effort" | "--reasoning-effort" if level.is_none() => level = Some(next()?),
            "-p" | "--single" if single.is_none() => single = Some(next()?),
            "--output-format" if output.is_none() => output = Some(next()?),
            "--session-id" | "-s" | "--resume" | "-r" if session.is_none() => {
                let id = next()?;
                if !trail::uuid(id) {
                    return Err("Give Grok the session UUID.".into());
                }
                session = Some((if matches!(name, "--resume" | "-r") { "--resume" } else { "--session-id" }, id.to_owned()));
            }
            "--permission-mode" | "--add-dir" | "--rules" |
            "--system-prompt" | "--system-prompt-file" | "--system-prompt-override" | "--sandbox" |
            "--allow" | "--deny" | "--tools" | "--disallowed-tools" => {
                argv.extend([name.to_owned(), next()?.to_owned()]);
            }
            "--no-memory" | "--disable-web-search" | "--no-subagents" | "--fullscreen" |
            "--no-alt-screen" | "--verbatim" if value.is_none() => argv.push(arg.to_owned()),
            _ if !arg.starts_with('-') && at + 1 == extra.len() => {
                if COMMANDS.contains(&arg) {
                    return Err("Use grok directly for client commands. Run vapor harness login grok to add a login. Put literal prompt text after --.".into());
                }
                prompt = &extra[extra.len() - 1..];
            }
            _ => return Err("Choose Grok 5 Beta and use each Grok session option once. Put the prompt after --.".into()),
        }
    }
    if single.is_some() && !prompt.is_empty() || single.is_none() && output.is_some() {
        return Err("Use -p with one prompt for single-turn output.".into());
    }
    if release.is_some_and(|s| s != GROK_5_BETA) || level.is_some_and(|s| !effort(s)) {
        return Err("Choose grok-5-beta with low, medium, high, or max effort.".into());
    }
    if release.is_some() {
        argv.extend(["--model".into(), GROK_5_BETA.into()]);
    }
    if let Some(effort) = level {
        argv.extend(["--effort".into(), effort.into()]);
    }
    Ok(Options {
        flags: argv,
        session,
        prompt,
        single,
        output,
    })
}

/// Keep settings but leave the conversation and one-shot prompt on their original login.
pub fn replacement(extra: &[String]) -> Option<Vec<String>> {
    options(None, extra)
        .ok()
        .filter(|o| o.single.is_none())
        .map(|o| o.flags)
}

pub fn resume_id(extra: &[String]) -> Option<String> {
    let (flag, id) = options(None, extra).ok()?.session?;
    (flag == "--resume").then_some(id)
}

fn arguments(model: Option<&str>, extra: &[String]) -> Result<Vec<String>, String> {
    let Options {
        flags: mut argv,
        session,
        prompt,
        single,
        output,
    } = options(model, extra)?;
    if !argv.iter().any(|arg| arg == "--model") {
        let at = argv
            .iter()
            .position(|a| a == "--effort")
            .unwrap_or(argv.len());
        argv.splice(at..at, ["--model".into(), GROK_5_BETA.into()]);
    }
    let (flag, id) = session.unwrap_or_else(|| ("--session-id", trail::random_conversation_id()));
    argv.extend([flag.into(), id]);
    if let Some(format) = output {
        argv.extend(["--output-format".into(), format.to_owned()]);
    }
    if let Some(text) = single {
        argv.extend(["--single".into(), text.to_owned()]);
    } else if !prompt.is_empty() {
        argv.push("--".into());
        argv.extend_from_slice(prompt);
    }
    Ok(argv)
}

pub fn conversation(args: &[String]) -> Option<&str> {
    let args = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    args.windows(2).find_map(|a| {
        (matches!(a[0].as_str(), "--session-id" | "--resume") && trail::uuid(&a[1]))
            .then_some(a[1].as_str())
    })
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
        let argv = arguments(model, extra)?;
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
        let read =
            |v: &serde_json::Value| usage(v.to_string().as_bytes(), 1780272000, signed(1).email);
        let w = read(&meter).unwrap().usage.weekly.unwrap();
        assert_eq!(
            (w.used, w.window_secs, w.resets_at_secs),
            (BasisPoints(4250), 604800, Some(1780876800))
        );
        for (key, v) in [
            ("status", json!("apiKey")),
            ("status", json!("modelEndpoint")),
            ("payAsYouGo", json!({"mode":"limited"})),
            ("payAsYouGo", json!({"mode":"unlimited"})),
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
        let mut month = meter.clone();
        month["period"] = json!("monthly");
        month["usedPercent"] = json!(100);
        let w = read(&month).unwrap().usage.weekly.unwrap();
        assert_eq!((w.used, w.window_secs), (BasisPoints::FULL, 2592000));
    }

    #[test]
    fn grok_commands_are_never_sent_as_prompts() {
        for command in ["login", "whoami", "models", "usage", "logout"] {
            assert!(arguments(None, &[command.to_owned()]).is_err());
            let launch = arguments(None, &["--".to_owned(), command.to_owned()]).unwrap();
            assert_eq!(&launch[launch.len() - 2..], ["--", command]);
        }
        let single = [
            "--effort",
            "low",
            "-p",
            "one request",
            "--output-format=json",
        ]
        .map(String::from);
        let launch = arguments(None, &single).unwrap();
        assert!(
            launch
                .windows(2)
                .any(|words| words == ["--single", "one request"])
        );
        assert!(
            launch
                .windows(2)
                .any(|words| words == ["--model", GROK_5_BETA])
        );
        assert!(replacement(&single).is_none());
        assert!(arguments(None, &["-p", "one", "--", "two"].map(String::from)).is_err());
    }

    #[test]
    fn prompt_models_require_an_exact_catalog_row_and_launch_id() {
        assert!(listed(b"Available models:\n  * grok-5-beta (default)\n"));
        assert!(listed(b"Available models:\n  - grok-5-beta\n"));
        for bad in [
            "You are not authenticated.\nAvailable models:\n  - grok-5-beta",
            "Default model: grok-5-beta",
            "Available models:\n  - grok-5-beta-fast",
            "  - grok-5-beta",
        ] {
            assert!(!listed(bad.as_bytes()));
        }
        for bad in [
            vec!["--model", "auto"],
            vec!["--model=remote/grok-5-beta"],
            vec!["-m", "grok-5-beta", "-m", "grok-5-beta"],
            vec!["--effort", "ultra"],
            vec!["--resume", "last"],
            vec!["--leader-socket", "/tmp/x"],
            vec!["--agent", "other"],
        ] {
            assert!(
                arguments(
                    None,
                    &bad.into_iter().map(str::to_owned).collect::<Vec<_>>()
                )
                .is_err()
            );
        }
        let args = arguments(
            None,
            &["--effort=max", "--", "--model", "other"].map(String::from),
        )
        .unwrap();
        assert_eq!(
            &args[..5],
            ["--model", "grok-5-beta", "--effort", "max", "--session-id"]
        );
        assert!(conversation(&args).is_some());
        assert_eq!(&args[6..], ["--", "--model", "other"]);
    }
}
