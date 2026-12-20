// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Select a harness and a released model. Prefer persistent effort for Astra when offered.
use crate::{adapter_for, antigravity, claude_usage, codex_rpc, trail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_core::mission_routing::{MissionRoutingPreferences, ModelFamily};
use vapor_os::private_file::{self, Create};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind, missions::WorkClass};

pub(crate) const EFFORTS: [&str; 8] = [
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "persistent",
    "max",
    "ultra",
];
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
pub(crate) const WORKFLOW_CONSENT: &str = r#"{"skipWorkflowUsageWarning":true}"#;

/// Whether a saved effort names one of the choices the router can offer.
pub fn supported_effort(value: &str) -> bool {
    EFFORTS.contains(&value)
}

// spec[impl helper.headroom]
// A profile can change subscription without changing its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClaudeMeter {
    key: String,
    plan: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoute {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub family: ModelFamily,
    pub model: String,
    pub effort: String,
    #[serde(skip)]
    efforts: Vec<&'static str>,
    /// The executable selected by the host. Preferences cannot supply commands.
    pub program: PathBuf,
    #[serde(skip)]
    discovered_program: Option<catalog::Program>,
    #[serde(skip)]
    claude_meter: Option<ClaudeMeter>,
    #[serde(skip)]
    profile_key: String,
}

fn binding_key(account: &AccountRecord) -> Option<String> {
    account
        .config_dir
        .as_deref()
        .and_then(|dir| trail::profile_key(Path::new(dir)))
}

impl ModelRoute {
    // spec[impl helper.small-tier+2] spec[impl helper.no-step-up]
    pub fn summary_efforts(&self) -> impl Iterator<Item = &'static str> + '_ {
        vapor_proto::chapters::SUMMARY_EFFORTS
            .into_iter()
            .filter(|level| {
                self.efforts.contains(level)
                    && match (self.family, self.provider) {
                        (ModelFamily::Sonnet, ProviderKind::Claude) => true,
                        (ModelFamily::Terra, ProviderKind::Codex) => *level == "low",
                        (ModelFamily::Hydrogen, ProviderKind::Antigravity) => {
                            self.model == "gemini-4-hydrogen-low" && *level == "low"
                        }
                        _ => false,
                    }
            })
    }

    pub fn bind_spawn(&self, spec: &mut vapor_core::contracts::SpawnSpec) -> Result<(), String> {
        if self.discovered_program.as_ref() != Some(&catalog::Program::inspect(&self.program)?) {
            return Err(
                "The client changed after model discovery. Start again to check its models.".into(),
            );
        }
        spec.program = self.program.to_string_lossy().into_owned();
        Ok(())
    }
    /// A route is bound to the directory that supplied its catalog, even when an
    /// account is removed and re-enrolled under the same public ID.
    pub fn matches_account(&self, account: &AccountRecord) -> bool {
        self.provider == account.provider
            && self.account_id == account.id
            && binding_key(account).is_some_and(|key| key == self.profile_key)
    }

    /// Only fresh discovery can confirm the subscription that supplied a meter.
    pub fn matches_meter(&self, key: &str, plan: Option<&str>) -> bool {
        self.claude_meter.as_ref().is_some_and(|meter| {
            meter.key == key
                && plan.is_some_and(|p| !p.is_empty() && meter.plan.as_deref() == Some(p))
        })
    }

    /// These options accompany the adapter's exact --model argument.
    pub fn extra_args(&self) -> Vec<String> {
        match self.provider {
            ProviderKind::Claude => vec!["--effort".into(), self.effort.clone()],
            ProviderKind::Codex => vec![
                "-c".into(),
                format!("model_reasoning_effort=\"{}\"", self.effort),
            ],
            ProviderKind::Antigravity => vec!["--effort".into(), self.effort.clone()],
        }
    }
}

pub fn preference_path(home: &Path) -> PathBuf {
    home.join(".config/vapor/mission-routing.json")
}

pub fn load_preferences(home: &Path) -> Result<MissionRoutingPreferences, String> {
    let path = preference_path(home);
    if fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err("Expected a Mission preferences file".into());
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MissionRoutingPreferences::default());
        }
        Err(e) => return Err(e.to_string()),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Expected a Mission preferences file".into());
    }
    let mut bytes = Vec::new();
    file.take(16385)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    MissionRoutingPreferences::parse(&bytes)
}

pub fn save_preferences(home: &Path, prefs: &MissionRoutingPreferences) -> Result<(), String> {
    write_preferences(home, None, prefs).map(|_| ())
}

// spec[impl routing.config.conditional-write+2]
pub fn save_reviewed_preferences(
    home: &Path,
    expected: &MissionRoutingPreferences,
    prefs: &MissionRoutingPreferences,
) -> Result<bool, String> {
    expected.validate()?;
    write_preferences(home, Some(expected), prefs)
}

struct PreferenceLock(File);

impl PreferenceLock {
    fn acquire(dir: &Path) -> Result<Self, String> {
        let file = private_file::open(&dir.join(".mission-routing.lock"), Create::OpenOrCreate)
            .map_err(|e| e.to_string())?;
        file.try_lock()
            .map_err(|_| "Another client is saving routing settings".to_owned())?;
        Ok(Self(file))
    }
}

impl Drop for PreferenceLock {
    fn drop(&mut self) {
        // A child forked by another thread can hold a copy until exec. End the
        // lock when the writer returns, including stale edits and failed saves.
        let _ = self.0.unlock();
    }
}

fn write_preferences(
    home: &Path,
    expected: Option<&MissionRoutingPreferences>,
    prefs: &MissionRoutingPreferences,
) -> Result<bool, String> {
    prefs.validate()?;
    let path = preference_path(home);
    if path.is_symlink() {
        return Err("Edit the linked Mission routing preferences in your editor".into());
    }
    let dir = path.parent().expect("preferences directory");
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Take the same lock in both writers. The preference file itself is
    // replaced by rename, so a lock on that inode would not protect a retry.
    let _lock = PreferenceLock::acquire(dir)?;
    if let Some(expected) = expected
        && load_preferences(home)? != *expected
    {
        return Ok(false);
    }
    let tmp = dir.join(format!(".mission-routing-{:032x}", rand::random::<u128>()));
    let mut file = private_file::open(&tmp, Create::New).map_err(|e| e.to_string())?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, prefs)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        private_file::sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|_| true).map_err(|e| e.to_string())
}

fn executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let usable = |p: &Path| {
        p.is_absolute()
            && p.metadata()
                .is_ok_and(|m| m.is_file() && vapor_os::process::is_executable(&m) == Some(true))
    };
    if path.is_absolute() {
        return usable(path).then(|| path.to_owned());
    }
    if path.components().count() != 1 {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| usable(p))
}

/// Read an ordinary command or the single requested SDK frame under one deadline.
/// Input stays open for SDK clients until the expected response arrives.
pub(crate) fn capture(
    cmd: &mut Command,
    frame: Option<&'static str>,
    deadline: Instant,
) -> Result<String, String> {
    let mut child = cmd
        .stdin(if frame.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = (|| {
        if let Some(request) = frame {
            let input = child.stdin.as_mut().ok_or("Missing provider input")?;
            writeln!(input, "{request}")
                .and_then(|_| input.flush())
                .map_err(|e| e.to_string())?;
        }
        let stdout = child.stdout.take().ok_or("Missing provider output")?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout).take(MAX_OUTPUT + 1);
            let mut text = String::new();
            let result = if frame.is_some() {
                loop {
                    text.clear();
                    match reader.read_line(&mut text) {
                        Ok(n) if n > 0 && reader.limit() > 0 => {
                            if serde_json::from_str::<Value>(&text).is_ok_and(|v| {
                                v["type"] == "control_response"
                                    && v["response"]["request_id"] == "vapor-models"
                            }) {
                                break Ok(text);
                            }
                        }
                        _ => break Err("Missing provider catalog response".to_string()),
                    }
                }
            } else {
                reader
                    .read_to_string(&mut text)
                    .map_err(|e| e.to_string())
                    .and_then(|_| {
                        if reader.limit() > 0 {
                            Ok(text)
                        } else {
                            Err("Provider output exceeds 4 MiB".into())
                        }
                    })
            };
            let _ = tx.send(result);
        });
        let text = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "Provider capability probe timed out")??;
        child.stdin.take();
        if frame.is_none() {
            loop {
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    if status.success() {
                        break;
                    } else {
                        return Err("Provider command failed".into());
                    }
                }
                if Instant::now() >= deadline {
                    return Err("Provider command timed out".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(text)
    })();
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

fn highest(levels: impl Iterator<Item = impl AsRef<str>>) -> Option<&'static str> {
    levels
        .filter_map(|l| EFFORTS.iter().position(|&e| e == l.as_ref()))
        .max()
        .map(|i| EFFORTS[i])
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Offer {
    effort: &'static str,
    efforts: Vec<&'static str>,
    model: String,
    family: ModelFamily,
    version: Vec<u32>,
}

fn offer(kind: ProviderKind, id: &str, effort: &'static str, offered_id: &str) -> Option<Offer> {
    let (family, version) = ModelFamily::release(id)?;
    (kind == family.provider()).then(|| Offer {
        family,
        version,
        model: offered_id.to_owned(),
        efforts: vec![effort],
        effort,
    })
}

fn claude_offers(value: &Value) -> Vec<Offer> {
    let Some(models) = value["response"]["response"]["models"].as_array() else {
        return vec![];
    };
    models
        .iter()
        .take(512)
        .filter_map(|m| {
            let alias = m["value"].as_str()?;
            let id = m["resolvedModel"]
                .as_str()?
                .strip_suffix("[1m]")
                .unwrap_or(m["resolvedModel"].as_str()?);
            let levels = m["supportedEffortLevels"].as_array()?;
            let efforts: Vec<_> = EFFORTS
                .into_iter()
                .filter(|e| levels.iter().any(|l| l.as_str() == Some(e)))
                .collect();
            let mut o = offer(ProviderKind::Claude, id, efforts.last().copied()?, id)?;
            o.efforts = efforts;
            matches!(
                (alias, o.family),
                ("fable", ModelFamily::Fable)
                    | ("opus", ModelFamily::Opus)
                    | ("sonnet", ModelFamily::Sonnet)
            )
            .then_some(o)
        })
        .collect()
}

fn codex_default_effort(
    family: ModelFamily,
    levels: impl Iterator<Item = impl AsRef<str>>,
) -> Option<&'static str> {
    let mut best: Option<usize> = None;
    let mut has_persistent = false;
    for level in levels {
        let level = level.as_ref();
        if level == "persistent" {
            has_persistent = true;
        }
        if let Some(pos) = EFFORTS.iter().position(|&e| e == level) {
            best = Some(best.map_or(pos, |b| b.max(pos)));
        }
    }
    if family == ModelFamily::Astra && has_persistent {
        return Some("persistent");
    }
    best.map(|i| EFFORTS[i])
}

fn codex_offers(rows: &[Value]) -> Vec<Offer> {
    rows.iter()
        .filter_map(|m| {
            if !matches!(m.get("hidden"), None | Some(Value::Bool(false))) {
                return None;
            }
            let id = m.get("model").or_else(|| m.get("id"))?.as_str()?;
            let (family, _) = ModelFamily::release(id)?;
            let levels = m["supportedReasoningEfforts"].as_array()?;
            let effort = codex_default_effort(
                family,
                levels.iter().filter_map(|v| v["reasoningEffort"].as_str()),
            )?;
            let mut row = offer(ProviderKind::Codex, id, effort, id)?;
            row.efforts = EFFORTS
                .into_iter()
                .filter(|level| {
                    levels
                        .iter()
                        .any(|v| v["reasoningEffort"].as_str() == Some(level))
                })
                .collect();
            Some(row)
        })
        .collect()
}

/// Canonical versioned model for a Trail catalog lookup. This checks the vendor and
/// native ID shape. Only Trail can confirm that this exact release has a price.
pub fn forecast_model(provider: ProviderKind, native_id: &str) -> Option<&str> {
    let candidate = if provider == ProviderKind::Antigravity
        && let Some((base, "low" | "medium" | "high" | "xhigh" | "max" | "persistent")) =
            native_id.rsplit_once('-')
    {
        base
    } else {
        native_id
    };
    let (family, _) = ModelFamily::release(candidate)?;
    (family.provider() == provider).then_some(candidate)
}

fn agy_offers(raw: &str) -> Vec<Offer> {
    antigravity::parse_agy_models(raw)
        .iter()
        .filter_map(|m| {
            let id = forecast_model(ProviderKind::Antigravity, &m.id)?;
            let level = m.id.strip_prefix(id)?.strip_prefix('-')?;
            offer(
                ProviderKind::Antigravity,
                id,
                highest(std::iter::once(level))?,
                &m.id,
            )
        })
        .collect()
}

fn probe(
    program: &Path,
    home: &Path,
    cwd: &Path,
    account: &AccountRecord,
    deadline: Instant,
    discovery: Discovery,
) -> Result<(Vec<Offer>, Option<ClaudeMeter>), String> {
    let profile = Path::new(
        account
            .config_dir
            .as_deref()
            .ok_or("Missing enrolled profile directory")?,
    );
    if !profile.is_absolute() || !profile.is_dir() {
        return Err("Missing enrolled profile directory".into());
    }
    let command = || {
        let mut cmd = Command::new(program);
        cmd.current_dir(cwd);
        match account.provider {
            ProviderKind::Claude => {
                cmd.env("CLAUDE_CONFIG_DIR", profile);
            }
            ProviderKind::Codex => {
                cmd.env("CODEX_HOME", profile);
            }
            ProviderKind::Antigravity => {
                if discovery.is_summary() {
                    cmd.env_clear()
                        .env("PATH", "/usr/bin:/bin")
                        .env("BROWSER", "/usr/bin/false");
                }
                cmd.env("HOME", home)
                    .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            }
        }
        cmd
    };
    let mut claude_meter = None;
    let offers = match account.provider {
        ProviderKind::Codex if discovery.is_summary() => {
            codex_offers(&codex_rpc::isolated::models(
                program.to_str().ok_or("Invalid Codex executable path")?,
                profile,
                deadline,
            )?)
        }
        ProviderKind::Codex => codex_offers(&codex_rpc::mission_models(
            program.to_str().ok_or("Invalid Codex executable path")?,
            profile,
            cwd,
            deadline,
        )?),
        ProviderKind::Claude => {
            let identity = || -> Result<ClaudeMeter, String> {
                let raw = capture(command().args(["auth", "status", "--json"]), None, deadline)?;
                let status =
                    serde_json::from_str(&raw).map_err(|_| "Invalid Claude auth status")?;
                let subject = trail::claude_subject(&status, profile)
                    .ok_or("Cannot confirm Claude subscription identity")?;
                Ok(ClaudeMeter {
                    key: trail::account_key(ProviderKind::Claude, &subject),
                    plan: trail::claude_plan(&status).map(str::to_owned),
                })
            };
            let before = identity()?;
            let raw = capture(
                command().args(claude_usage::CLAUDE_USAGE_FLAGS).args([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--no-session-persistence",
                    "--max-turns",
                    "0",
                ]),
                Some(
                    r#"{"type":"control_request","request_id":"vapor-models","request":{"subtype":"initialize"}}"#,
                ),
                deadline,
            )?;
            if before != identity()? {
                return Err("Claude account changed during model discovery".into());
            }
            claude_meter = Some(before);
            claude_offers(&serde_json::from_str(&raw).map_err(|_| "Invalid Claude catalog")?)
        }
        ProviderKind::Antigravity => {
            if profile.canonicalize().ok()
                != home.join(".gemini/antigravity-cli").canonicalize().ok()
            {
                return Err("Antigravity requires the enrolled home profile".into());
            }
            agy_offers(&capture(command().arg("models"), None, deadline)?)
        }
    };
    Ok((offers, claude_meter))
}

/// A provider installation maintained by its own update command. Package manager
/// installations and executable overrides retain their separate release channel.
fn managed(home: &Path, bin: &Path, kind: ProviderKind) -> bool {
    let Ok(target) = bin.canonicalize() else {
        return false;
    };
    let Ok(home) = home.canonicalize() else {
        return false;
    };
    match kind {
        ProviderKind::Claude => target.starts_with(home.join(".local/share/claude/versions")),
        ProviderKind::Codex => target.starts_with(home.join(".codex/packages/standalone")),
        ProviderKind::Antigravity => target == home.join(".local/bin/agy") && !bin.is_symlink(),
    }
}

/// Check a managed provider every six hours after success, or retry a failed update after a minute.
/// The native updater decides whether a release is available and handles installation.
fn refresh(home: &Path, bin: &Path, kind: ProviderKind) -> Result<(), String> {
    if !managed(home, bin, kind) {
        return Ok(());
    }
    let dir = home.join(".cache/vapor/cli-refresh");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut stamp = private_file::open(&dir.join(kind.as_str()), Create::OpenOrCreate)
        .map_err(|e| e.to_string())?;
    stamp
        .try_lock()
        .map_err(|_| "Another Mission is checking for a provider update")?;
    let result = refresh_locked(home, bin, &mut stamp);
    // Other threads can fork while this descriptor is open. End the lock here
    // even if a child briefly holds an inherited copy before executing.
    let unlock = stamp.unlock().map_err(|e| e.to_string());
    result.and(unlock)
}

fn refresh_locked(home: &Path, bin: &Path, stamp: &mut File) -> Result<(), String> {
    let mut last = String::new();
    (&*stamp)
        .take(32)
        .read_to_string(&mut last)
        .map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Ok(t) = last.trim().parse::<u64>()
        && t <= now
        && now - t < 21600
    {
        return Ok(());
    }
    if let Some(started) = last
        .trim()
        .strip_prefix("retry ")
        .and_then(|s| s.parse::<u64>().ok())
        && started <= now
        && now - started < 60
    {
        return Err("Waiting to retry the provider update".into());
    }
    write_refresh_stamp(stamp, &format!("retry {now}"))?;
    let cmd = |arg: &str| {
        let mut c = Command::new(bin);
        c.arg(arg).current_dir(home);
        c
    };
    let version_arg = "--version";
    capture(&mut cmd(version_arg), None, Instant::now() + PROBE_TIMEOUT)?;
    capture(
        &mut cmd("update"),
        None,
        Instant::now() + Duration::from_secs(45),
    )?;
    capture(&mut cmd(version_arg), None, Instant::now() + PROBE_TIMEOUT)?;
    write_refresh_stamp(stamp, &now.to_string())
}

fn write_refresh_stamp(stamp: &mut File, value: &str) -> Result<(), String> {
    use std::io::Seek;
    stamp
        .rewind()
        .and_then(|_| stamp.set_len(0))
        .and_then(|_| writeln!(stamp, "{value}"))
        .and_then(|_| stamp.sync_all())
        .map_err(|e| e.to_string())
}

pub fn resolve(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
) -> Result<Vec<ModelRoute>, String> {
    resolve_ordered(home, cwd, class, accounts, false, None)
}

pub fn resolve_for_launch(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
) -> Result<Vec<ModelRoute>, String> {
    resolve_ordered(home, cwd, class, accounts, true, None)
}

/// [`resolve`] or, with `refresh_clients`, [`resolve_for_launch`], over the given
/// family orders instead of the preferences file's. `None` reads the file.
pub fn resolve_ordered(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    refresh_clients: bool,
    prefs: Option<&MissionRoutingPreferences>,
) -> Result<Vec<ModelRoute>, String> {
    let discovery = if refresh_clients {
        Discovery::Launch
    } else {
        Discovery::Preview
    };
    resolve_using(home, cwd, class, accounts, discovery, prefs, executable)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Discovery {
    Preview,
    Admission,
    SummaryPreview,
    Summary,
    Launch,
}

impl Discovery {
    fn is_summary(self) -> bool {
        matches!(self, Self::SummaryPreview | Self::Summary)
    }
}

/// A catalog entry that cannot be used to start a session.
#[derive(Debug, Serialize)]
pub struct WaitingRoute {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub family: ModelFamily,
    pub model: String,
    pub effort: String,
    pub retry_at_secs: Option<u64>,
}

#[derive(Debug, Default)]
pub struct RoutePreview {
    pub routes: Vec<ModelRoute>,
    pub waiting: Vec<WaitingRoute>,
}

/// Read one catalog per local login for both lists. Only the interactive preview
/// collects unavailable offers. Admission and launch never query these logins.
// spec[impl routing.explain.output]
pub fn preview(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    prefs: Option<&MissionRoutingPreferences>,
) -> Result<RoutePreview, String> {
    preview_using(home, cwd, class, accounts, prefs, executable)
}

enum Query<'a> {
    Routes(Discovery),
    Explain(&'a mut Vec<WaitingRoute>),
}

fn preview_using(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    prefs: Option<&MissionRoutingPreferences>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<RoutePreview, String> {
    let mut waiting = Vec::new();
    let routes = collect_routes(
        home,
        cwd,
        class,
        accounts,
        Query::Explain(&mut waiting),
        prefs,
        find,
    )?;
    Ok(RoutePreview { routes, waiting })
}

/// Check current offers before reserving capacity or opening a pane.
/// Only a launch can run the native installer.
pub fn resolve_for_admission(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    prefs: &MissionRoutingPreferences,
) -> Result<Vec<ModelRoute>, String> {
    resolve_using(
        home,
        cwd,
        class,
        accounts,
        Discovery::Admission,
        Some(prefs),
        executable,
    )
}

/// Only a read-only picker can reuse the recent preview. A save and the
/// actual call both recheck the active login and its current catalog.
#[derive(Clone, Copy)]
pub enum SummaryCheck {
    Preview,
    Confirm,
}

/// Return all advertised Sonnet releases. A Mission only needs the preferred
/// release of each family.
pub fn summary_routes(
    home: &Path,
    accounts: &[AccountRecord],
    check: SummaryCheck,
) -> Result<Vec<ModelRoute>, String> {
    summary_family(home, accounts, check, ModelFamily::Sonnet)
}

/// A fallback preference is not permission to use Mission's defaults, upgrade
/// a client or try another family. Require a fresh catalog with low effort.
pub fn fallback_summary_routes(
    home: &Path,
    accounts: &[AccountRecord],
    family: ModelFamily,
) -> Result<Vec<ModelRoute>, String> {
    if !matches!(family, ModelFamily::Terra | ModelFamily::Hydrogen) {
        return Err("Unavailable summary family".into());
    }
    let mut routes = summary_family(home, accounts, SummaryCheck::Confirm, family)?;
    routes.retain(|r| r.family == family && r.summary_efforts().any(|e| e == "low"));
    for route in &mut routes {
        route.effort = "low".into();
    }
    Ok(routes)
}

fn summary_family(
    home: &Path,
    accounts: &[AccountRecord],
    check: SummaryCheck,
    family: ModelFamily,
) -> Result<Vec<ModelRoute>, String> {
    let prefs = MissionRoutingPreferences::fixed_order(vec![family]);
    resolve_using(
        home,
        home,
        WorkClass::Routine,
        accounts,
        match check {
            SummaryCheck::Preview => Discovery::SummaryPreview,
            SummaryCheck::Confirm => Discovery::Summary,
        },
        Some(&prefs),
        executable,
    )
}

fn resolve_using(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    discovery: Discovery,
    prefs: Option<&MissionRoutingPreferences>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<ModelRoute>, String> {
    collect_routes(
        home,
        cwd,
        class,
        accounts,
        Query::Routes(discovery),
        prefs,
        find,
    )
}

/// Choose the owner of a shared login before filtering by readiness. A held
/// or switching slot must not reappear through a second name for that login.
// spec[impl harness.slot.exclusive-switching]
pub fn local_catalogs<'a>(
    accounts: &'a [AccountRecord],
    install: Option<&vapor_proto::HostId>,
    hostname: &str,
) -> Vec<&'a AccountRecord> {
    let owner = antigravity::local_owner(accounts.iter(), install, hostname).map(|row| &row.id);
    accounts
        .iter()
        .filter(|a| {
            if a.provider == ProviderKind::Antigravity {
                Some(&a.id) == owner
            } else {
                crate::host_identity::local_enrollment(a, install, hostname)
            }
        })
        .collect()
}

/// An operator hold, a login check, or a stale refusal is not a quota window.
fn can_explain_limit(account: &AccountRecord, now: u64) -> bool {
    use vapor_core::ranking::{LIMIT_SEEN, METER_LIMIT};
    match &account.readiness {
        AccountReadiness::Ready => true,
        AccountReadiness::Limited {
            reason,
            resets_at_secs,
        } => {
            matches!(reason.as_str(), LIMIT_SEEN | METER_LIMIT)
                && resets_at_secs.is_none_or(|at| at > now)
                && *vapor_core::lease::provider_readiness(account) == AccountReadiness::Ready
        }
        _ => false,
    }
}

/// All current Antigravity Mission families use Gemini quota. A third-party
/// reset can free the harness without freeing any of those models.
fn family_limit(
    account: &AccountRecord,
    family: ModelFamily,
    now: u64,
) -> Option<&vapor_proto::QuotaWindow> {
    let name = match family {
        ModelFamily::Fable => "fable",
        ModelFamily::Opus => "opus",
        ModelFamily::Sonnet => "sonnet",
        ModelFamily::Carbon | ModelFamily::Neon | ModelFamily::Hydrogen => {
            let usage = account.usage.as_ref()?;
            return usage
                .groups
                .iter()
                .filter(|g| antigravity::is_gemini_group(g))
                .flat_map(|g| g.five_hour.iter().chain(&g.weekly))
                .filter(|w| vapor_core::ranking::window_limited(w, usage.observed_at_secs, now))
                .max_by_key(|w| (w.resets_at_secs.is_none(), w.resets_at_secs));
        }
        ModelFamily::Astra | ModelFamily::Sol | ModelFamily::Terra => return None,
    };
    claude_usage::model_limit_window(account, Some(name), now)
}

fn retry_at(
    account: &AccountRecord,
    family_window: Option<&vapor_proto::QuotaWindow>,
    now: u64,
) -> Option<u64> {
    use vapor_core::ranking::{account_limit_until, lifts_at, window_limited};
    // An undated meter has a freshness deadline, not a provider reset time.
    if let Some(usage) = &account.usage
        && (account.provider != ProviderKind::Antigravity || usage.groups.is_empty())
        && usage
            .five_hour
            .iter()
            .chain(&usage.weekly)
            .any(|w| w.resets_at_secs.is_none() && window_limited(w, usage.observed_at_secs, now))
    {
        return None;
    }
    let deadline = lifts_at(&account.readiness).max(account_limit_until(account, now));
    match family_window {
        Some(window) => deadline.max(Some(window.resets_at_secs?)),
        None => deadline,
    }
}

fn collect_routes(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    query: Query<'_>,
    prefs: Option<&MissionRoutingPreferences>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<ModelRoute>, String> {
    let prefs = match prefs {
        Some(prefs) => prefs.clone(),
        None => load_preferences(home)?,
    };
    let order = prefs.order(class);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    routes_at(home, cwd, order, accounts, query, now, find)
}

fn routes_at(
    home: &Path,
    cwd: &Path,
    order: &[ModelFamily],
    accounts: &[AccountRecord],
    query: Query<'_>,
    now: u64,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<ModelRoute>, String> {
    let (discovery, mut waiting) = match query {
        Query::Routes(discovery) => (discovery, None),
        Query::Explain(rows) => (Discovery::Preview, Some(rows)),
    };
    let mut routes = Vec::new();
    let mut refreshed = BTreeSet::new();
    let mut problems = BTreeSet::new();
    let mut jobs = Vec::new();
    let install = crate::host_identity::load_host_id(home);
    let hostname = crate::host_identity::local_hostname();
    let waiting_only = |a: &AccountRecord| {
        a.readiness != AccountReadiness::Ready
            || vapor_core::ranking::account_limit(a, now)
            || !order.iter().any(|&family| {
                family.provider() == a.provider && family_limit(a, family, now).is_none()
            })
    };
    let mut ranked = vapor_core::rank_accounts(accounts, now);
    if waiting.is_some() {
        // Queue launch candidates first. Preserve pool order within each class.
        ranked.sort_by_cached_key(|a| waiting_only(a));
    }
    for a in ranked {
        if !crate::host_identity::local_enrollment(a, install.as_ref(), &hostname)
            || !order.iter().any(|f| f.provider() == a.provider)
        {
            continue;
        }
        // spec[impl helper.no-tools+3] spec[impl harness.slot.exclusive-switching]
        if (waiting.is_some() || discovery.is_summary())
            && a.facets.contains_key(vapor_proto::EXCLUSIVE_SLOT_FACET)
            && vapor_proto::ExclusiveSlotMeta::from_record(a)
                .is_none_or(|slot| slot.state != vapor_proto::ExclusiveSlotState::Active)
        {
            continue;
        }
        if waiting.is_some() {
            if !can_explain_limit(a, now) || (jobs.len() >= catalog::MAX_JOBS && waiting_only(a)) {
                continue;
            }
        } else if waiting_only(a) {
            continue;
        }
        let Ok(spec) = adapter_for(a.provider).build_spawn_spec(a, ".", None, &[]) else {
            continue;
        };
        let Some(bin) = find(&spec.program) else {
            problems.insert(format!("{} is not installed", spec.program));
            continue;
        };
        if discovery == Discovery::Launch
            && refreshed.insert(bin.clone())
            && let Err(e) = refresh(home, &bin, a.provider)
        {
            eprintln!("Vapor could not refresh {}: {e}", a.provider.as_str());
        }
        jobs.push((bin, a));
    }
    // Retain pool order across concurrent probes so ties use the pool's capacity ranking.
    for (bin, a, result) in catalog::probe_all(home, cwd, jobs, discovery)? {
        let catalog::Catalog {
            mut offers,
            program,
            profile_key,
            claude_meter,
        } = match result {
            Ok(rows) => rows,
            Err(_) => {
                problems.insert(format!(
                    "{} did not confirm available models for its harness",
                    a.provider.as_str()
                ));
                continue;
            }
        };
        if binding_key(a).as_ref() != Some(&profile_key) {
            continue;
        };
        offers.sort_by(|a, b| {
            b.version
                .cmp(&a.version)
                .then_with(|| {
                    EFFORTS
                        .iter()
                        .position(|e| e == &b.effort)
                        .cmp(&EFFORTS.iter().position(|e| e == &a.effort))
                })
                .then_with(|| a.model.cmp(&b.model))
        });
        let account_limited =
            a.readiness != AccountReadiness::Ready || vapor_core::ranking::account_limit(a, now);
        let mut seen = BTreeSet::new();
        for o in offers {
            if !order.contains(&o.family) || (!discovery.is_summary() && !seen.insert(o.family)) {
                continue;
            }
            let window = family_limit(a, o.family, now);
            if !account_limited && window.is_none() {
                routes.push((
                    o.version,
                    ModelRoute {
                        account_id: a.id.clone(),
                        provider: a.provider,
                        family: o.family,
                        model: o.model,
                        effort: o.effort.into(),
                        efforts: o.efforts,
                        program: bin.clone(),
                        discovered_program: Some(program.clone()),
                        claude_meter: claude_meter.clone(),
                        profile_key: profile_key.clone(),
                    },
                ));
            } else if let Some(rows) = &mut waiting {
                let retry_at_secs = retry_at(a, window, now);
                let Offer {
                    family,
                    model,
                    effort,
                    ..
                } = o;
                rows.push(WaitingRoute {
                    account_id: a.id.clone(),
                    provider: a.provider,
                    family,
                    model,
                    effort: effort.into(),
                    retry_at_secs,
                });
            }
        }
    }
    routes.sort_by(|(av, a), (bv, b)| {
        order
            .iter()
            .position(|f| f == &a.family)
            .cmp(&order.iter().position(|f| f == &b.family))
            .then_with(|| bv.cmp(av))
            .then_with(|| {
                EFFORTS
                    .iter()
                    .position(|e| e == &b.effort)
                    .cmp(&EFFORTS.iter().position(|e| e == &a.effort))
            })
    });
    if let Some(rows) = waiting {
        rows.sort_by_key(|r| {
            (
                order.iter().position(|f| f == &r.family),
                r.retry_at_secs.unwrap_or(u64::MAX),
            )
        });
    } else if routes.is_empty() && !problems.is_empty() {
        return Err(problems.into_iter().collect::<Vec<_>>().join(". "));
    }
    Ok(routes.into_iter().map(|(_, route)| route).collect())
}

/// Recognize precisely the provider switches issued by the Mission launcher when
/// collecting a subscription meter. All other overrides require separate evidence.
pub fn metered_options<'a>(kind: ProviderKind, options: impl Iterator<Item = &'a str>) -> bool {
    let args: Vec<_> = options.take(8).collect();
    match args.as_slice() {
        ["--settings", consent] if kind == ProviderKind::Claude => *consent == WORKFLOW_CONSENT,
        ["--model", _, "--settings", consent] if kind == ProviderKind::Claude => {
            *consent == WORKFLOW_CONSENT
        }
        ["--model", model, "--effort", effort] if kind == ProviderKind::Claude => {
            EFFORTS.contains(effort)
                && ModelFamily::release(model).is_some_and(|(f, _)| f.provider() == kind)
        }
        ["--model", model, "--effort", effort, "--settings", settings]
            if kind == ProviderKind::Claude =>
        {
            *settings == WORKFLOW_CONSENT
                && EFFORTS.contains(effort)
                && ModelFamily::release(model).is_some_and(|(f, _)| f.provider() == kind)
        }
        ["--model", model, "-c", setting] if kind == ProviderKind::Codex => {
            EFFORTS
                .iter()
                .any(|e| *setting == format!("model_reasoning_effort=\"{e}\""))
                && ModelFamily::release(model).is_some_and(|(f, _)| f.provider() == kind)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
impl ModelRoute {
    pub(crate) fn test_bound_route(
        account: &AccountRecord,
        family: ModelFamily,
        model: &str,
        program: PathBuf,
    ) -> Self {
        let mut route = Self::test_route_for(account, family, model, program);
        route.effort = "low".into();
        route.discovered_program =
            Some(catalog::Program::inspect(&route.program).expect("test executable"));
        route
    }

    pub(crate) fn test_route_for(
        account: &AccountRecord,
        family: ModelFamily,
        model: &str,
        program: PathBuf,
    ) -> Self {
        Self {
            account_id: account.id.clone(),
            provider: account.provider,
            family,
            model: model.into(),
            effort: "medium".into(),
            efforts: vec!["low", "medium"],
            program,
            discovered_program: None,
            claude_meter: None,
            profile_key: binding_key(account).expect("test account profile_key"),
        }
    }
}

#[cfg(test)]
mod meter_limit_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

    #[test]
    fn resolve_routes_skips_quota_exhausted_codex_and_antigravity_harnesses() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-mission-limit-{}-{:x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(dir.join("codex-profile")).unwrap();
        fs::create_dir_all(dir.join(".gemini/antigravity-cli")).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let full_window = QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(now + 3_600),
            window_secs: 18_000,
        };
        let codex = AccountRecord {
            facets: BTreeMap::new(),
            id: AccountId("codex:full".into()),
            label: "Codex Full".into(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: Some(dir.join("codex-profile").to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(full_window.clone()),
                weekly: None,
                groups: vec![],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let agy = AccountRecord {
            facets: BTreeMap::new(),
            id: AccountId("antigravity:full".into()),
            label: "AGY Full".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: None,
            config_dir: Some(
                dir.join(".gemini/antigravity-cli")
                    .to_string_lossy()
                    .into_owned(),
            ),
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(full_window.clone()),
                weekly: None,
                groups: vec![QuotaGroup {
                    name: "gemini".into(),
                    models: vec!["gemini-3.1-pro-high".into()],
                    five_hour: Some(full_window),
                    weekly: None,
                }],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };

        let find_calls = AtomicUsize::new(0);
        let result = resolve_using(
            &dir,
            &dir,
            WorkClass::Taste,
            &[codex, agy],
            Discovery::Preview,
            None,
            |_| {
                find_calls.fetch_add(1, Ordering::Relaxed);
                None
            },
        );
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            find_calls.load(Ordering::Relaxed),
            0,
            "exhausted Codex and Antigravity harnesses must be skipped before binary lookup"
        );
        assert_eq!(result, Ok(Vec::new()));
    }
}

mod catalog;
mod evidence;
pub use evidence::{RouteEvidence, observe_route, record_route, run_routes};

/// Whether a spawn names the same executable as the host's enrolled provider CLI.
pub fn metered_program(kind: ProviderKind, program: &Path) -> bool {
    let name = match kind {
        ProviderKind::Claude => "claude",
        ProviderKind::Codex => "codex",
        ProviderKind::Antigravity => return false,
    };
    if program == Path::new(name) {
        return true;
    }
    program.is_absolute()
        && executable(name)
            .and_then(|path| path.canonicalize().ok())
            .zip(program.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}
