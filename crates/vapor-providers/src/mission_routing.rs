//! Select an enrolled account, a released model, and its highest advertised effort.
use crate::{adapter_for, antigravity, claude_usage, codex_rpc, trail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_core::mission_routing::{MissionRoutingPreferences, ModelFamily};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind, missions::WorkClass};

const EFFORTS: [&str; 7] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
pub(crate) const WORKFLOW_CONSENT: &str = r#"{"skipWorkflowUsageWarning":true}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoute {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub family: ModelFamily,
    pub model: String,
    pub effort: String,
    /// The executable selected by the host. Preferences cannot supply commands.
    pub program: PathBuf,
    #[serde(skip)]
    profile_key: String,
}

impl ModelRoute {
    /// A route is bound to the directory that supplied its catalog, even when an
    /// account is removed and re-enrolled under the same public ID.
    pub fn matches_account(&self, account: &AccountRecord) -> bool {
        self.provider == account.provider
            && self.account_id == account.id
            && account
                .config_dir
                .as_deref()
                .and_then(|dir| trail::profile_key(Path::new(dir)))
                .is_some_and(|key| key == self.profile_key)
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
    prefs.validate()?;
    let path = preference_path(home);
    if path.is_symlink() {
        return Err("Edit the linked Mission routing preferences in your editor".into());
    }
    let dir = path.parent().expect("preferences directory");
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".mission-routing-{:032x}", rand::random::<u128>()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, prefs)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

fn executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let usable = |p: &Path| {
        p.is_absolute()
            && p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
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
fn capture(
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
    family: ModelFamily,
    version: Vec<u32>,
    model: String,
    effort: &'static str,
}

fn offer(kind: ProviderKind, id: &str, effort: &'static str, offered_id: &str) -> Option<Offer> {
    let (family, version) = ModelFamily::release(id)?;
    (kind == family.provider()).then(|| Offer {
        family,
        version,
        model: offered_id.to_owned(),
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
            let effort = highest(
                m["supportedEffortLevels"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str),
            )?;
            let o = offer(ProviderKind::Claude, id, effort, id)?;
            matches!(
                (alias, o.family),
                ("fable", ModelFamily::Fable) | ("opus", ModelFamily::Opus)
            )
            .then_some(o)
        })
        .collect()
}

fn codex_offers(rows: &[Value]) -> Vec<Offer> {
    rows.iter()
        .filter_map(|m| {
            let id = m["model"].as_str().or_else(|| m["id"].as_str())?;
            let effort = highest(
                m["supportedReasoningEfforts"]
                    .as_array()?
                    .iter()
                    .filter_map(|v| v["reasoningEffort"].as_str()),
            )?;
            offer(ProviderKind::Codex, id, effort, id)
        })
        .collect()
}

fn agy_offers(raw: &str) -> Vec<Offer> {
    antigravity::parse_agy_models(raw)
        .iter()
        .filter_map(|m| {
            let (id, level) = m.id.rsplit_once('-')?;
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
) -> Result<Vec<Offer>, String> {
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
                cmd.env("HOME", home)
                    .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            }
        }
        cmd
    };
    match account.provider {
        ProviderKind::Codex => Ok(codex_offers(&codex_rpc::mission_models(
            program.to_str().ok_or("Invalid Codex executable path")?,
            profile,
            cwd,
            deadline,
        )?)),
        ProviderKind::Claude => {
            let identity = || {
                let raw = capture(command().args(["auth", "status", "--json"]), None, deadline)?;
                trail::claude_subject(
                    &serde_json::from_str(&raw).map_err(|_| "Invalid Claude auth status")?,
                    profile,
                )
                .ok_or("Cannot confirm Claude subscription identity".to_owned())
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
            Ok(claude_offers(
                &serde_json::from_str(&raw).map_err(|_| "Invalid Claude catalog")?,
            ))
        }
        ProviderKind::Antigravity => {
            if profile.canonicalize().ok()
                != home.join(".gemini/antigravity-cli").canonicalize().ok()
            {
                return Err("Antigravity requires the enrolled home profile".into());
            }
            Ok(agy_offers(&capture(
                command().arg("models"),
                None,
                deadline,
            )?))
        }
    }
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

/// Reserve one update attempt per provider per six hours, across wrapper processes.
/// The native updater decides whether a release is available and handles installation.
fn refresh(home: &Path, bin: &Path, kind: ProviderKind) -> Result<(), String> {
    if !managed(home, bin, kind) {
        return Ok(());
    }
    let dir = home.join(".cache/vapor/cli-refresh");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut stamp = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(kind.as_str()))
        .map_err(|e| e.to_string())?;
    stamp
        .try_lock()
        .map_err(|_| "Another Mission is checking for a provider update")?;
    let mut last = String::new();
    (&stamp)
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
    use std::io::Seek;
    stamp
        .rewind()
        .and_then(|_| stamp.set_len(0))
        .and_then(|_| writeln!(stamp, "{now}"))
        .and_then(|_| stamp.sync_all())
        .map_err(|e| e.to_string())?;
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
    Ok(())
}

pub fn resolve(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
) -> Result<Vec<ModelRoute>, String> {
    resolve_with(home, cwd, class, accounts, false)
}

pub fn resolve_for_launch(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
) -> Result<Vec<ModelRoute>, String> {
    resolve_with(home, cwd, class, accounts, true)
}

fn resolve_with(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    refresh_clients: bool,
) -> Result<Vec<ModelRoute>, String> {
    resolve_using(home, cwd, class, accounts, refresh_clients, executable)
}

fn resolve_using(
    home: &Path,
    cwd: &Path,
    class: WorkClass,
    accounts: &[AccountRecord],
    refresh_clients: bool,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<ModelRoute>, String> {
    let prefs = load_preferences(home)?;
    let order = prefs.order(class);
    let mut routes = Vec::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut refreshed = BTreeSet::new();
    let mut problems = BTreeSet::new();
    let mut jobs = Vec::new();
    let install = crate::host_identity::load_host_id(home);
    let hostname = crate::host_identity::local_hostname();
    for a in vapor_core::rank_accounts(accounts, now) {
        if !crate::host_identity::local_enrollment(a, install.as_ref(), &hostname)
            || a.readiness != AccountReadiness::Ready
            || !order.iter().any(|f| f.provider() == a.provider)
        {
            continue;
        }
        let Ok(spec) = adapter_for(a.provider).build_spawn_spec(a, ".", None, &[]) else {
            continue;
        };
        let Some(bin) = find(&spec.program) else {
            problems.insert(format!("{} is not installed", spec.program));
            continue;
        };
        if refresh_clients
            && refreshed.insert(bin.clone())
            && let Err(e) = refresh(home, &bin, a.provider)
        {
            eprintln!("Vapor could not refresh {}: {e}", a.provider.as_str());
        }
        jobs.push((bin, a));
    }
    // Retain pool order across concurrent probes so ties use the pool's capacity ranking.
    for (bin, a, result) in catalog::probe_all(home, cwd, jobs, refresh_clients)? {
        let mut offers = match result {
            Ok(rows) => rows,
            Err(_) => {
                problems.insert(format!(
                    "{} did not confirm available models for its enrolled account",
                    a.provider.as_str()
                ));
                continue;
            }
        };
        let Some(profile_key) = a
            .config_dir
            .as_deref()
            .and_then(|dir| trail::profile_key(Path::new(dir)))
        else {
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
        let mut seen = BTreeSet::new();
        for o in offers {
            if order.contains(&o.family) && seen.insert(o.family) {
                routes.push((
                    o.version,
                    ModelRoute {
                        account_id: a.id.clone(),
                        provider: a.provider,
                        family: o.family,
                        model: o.model,
                        effort: o.effort.into(),
                        program: bin.clone(),
                        profile_key: profile_key.clone(),
                    },
                ));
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
    if routes.is_empty() && !problems.is_empty() {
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
