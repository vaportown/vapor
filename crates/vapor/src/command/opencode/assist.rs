// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A coding agent can prepare the client and request a view. Only the
//! separate desktop terminal runs personal commands and receives replies.

use super::{
    AutoSelection, DEFAULTS, Wallet, account, checkout, install, profile, profile_path, root,
    wallet::BUSY,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use vapor_os::{
    paths::{self, Platform},
    private_file, update,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command) enum Page {
    Choose,
    Connect,
    Login,
    Auto,
    BenchmarkedAuto(u8),
    Credits,
    Local,
}

impl Page {
    fn command(self) -> Cow<'static, str> {
        let arg = match self {
            Self::Choose => "opencode",
            Self::Connect | Self::Login => "opencode login",
            Self::Auto => "opencode --auto",
            Self::BenchmarkedAuto(percent) => {
                return format!("opencode --min-terminal-score {percent}").into();
            }
            Self::Credits => "opencode credits",
            Self::Local => "opencode --local",
        };
        arg.into()
    }

    // The launcher acknowledges the terminal before it runs the command.
    // No saved state can confirm which Ollama model the person will choose.
    fn next_step(self) -> &'static str {
        match self {
            Self::Choose => "Choose Ollama or paid OpenRouter in that terminal.",
            Self::Local => "Choose an Ollama model and review the folder in that terminal.",
            Self::Connect | Self::Login => {
                "Check vapor opencode status for a saved OpenRouter sign-in."
            }
            Self::Auto | Self::BenchmarkedAuto(_) => {
                "Review the OpenRouter models and maximum holds before starting."
            }
            Self::Credits => "Check the OpenRouter account before approving a purchase.",
        }
    }
}

/// This is a local snapshot, never a claim that a saved sign-in is valid.
/// No account identifier, limit amount, receipt, or credential leaves here.
struct Snapshot {
    installed: bool,
    connected: bool,
    limit: bool,
    busy: bool,
    review: Option<&'static str>,
}

pub(super) fn inspect_wallet(root: &Path) -> Result<Wallet, String> {
    match fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() && private_file::is_private(&m) == Some(true) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Err("The OpenCode profile must be a private folder.".into()),
    }
    Ok(Wallet(root.to_owned()))
}

impl Snapshot {
    // spec[impl harness.credentials.untouched]
    fn inspect(root: &Path) -> Result<Self, String> {
        let wallet = inspect_wallet(root)?;
        let installed = install::release()?.managed(root).is_some();
        let ledger = wallet.snapshot()?;
        Ok(Self {
            installed,
            connected: ledger.connection.is_some(),
            limit: ledger.limit.is_some(),
            busy: wallet.busy()?,
            review: account::review(&ledger),
        })
    }

    fn json(&self) -> Value {
        json!({
            "version":1, "opencode":install::VERSION, "installed":self.installed,
            "openrouter":if self.connected { "saved" } else { "disconnected" },
            "weekly_limit_set":self.limit, "busy":self.busy,
            "review_required":self.review.is_some(),
            "defaults": DEFAULTS.map(|m| json!({"id":m.id,"name":m.name,"tier":m.tier,"work":m.work})),
        })
    }
}

pub(super) fn status(json: bool) -> Result<i32, String> {
    let state = Snapshot::inspect(&profile_path()?)?;
    if json {
        println!("{}", state.json());
    } else {
        let installed = if state.installed {
            "verified"
        } else {
            "not installed"
        };
        let sign_in = if state.connected {
            "sign-in saved"
        } else {
            "disconnected"
        };
        println!(
            "OpenCode {} · Vapor copy {installed}\n\
             Ollama · local models checked at launch\n\
             No OpenRouter sign-in needed. Run one from your project.\n\
             In a personal terminal  vapor opencode --local\n\
             Through an agent        vapor opencode setup local\n\n\
             OpenRouter · {sign_in} · billed per request",
            install::VERSION
        );
        if state.busy {
            println!("{BUSY}");
        } else if let Some(message) = state.review {
            println!("{message}");
        } else if !state.installed || !state.connected {
            println!("Run vapor opencode setup to prepare OpenRouter.");
        }
        println!("Open-weight defaults · availability depends on OpenRouter");
        for m in DEFAULTS {
            println!("  {:?} · {} · {}", m.tier, m.name, m.id);
        }
    }
    Ok(0)
}

enum Gate {
    Ready { connected: bool },
    Busy,
    Review(&'static str),
}

// Check for a live request first. A hold in that request must not invite recovery.
fn paid_gate() -> Result<Gate, String> {
    let wallet = inspect_wallet(&profile_path()?)?;
    if wallet.busy()? {
        return Ok(Gate::Busy);
    }
    let state = wallet.snapshot()?;
    Ok(match account::review(&state) {
        Some(message) => Gate::Review(message),
        None => Gate::Ready {
            connected: state.connection.is_some(),
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::command) enum Source {
    Choose,
    Ollama,
    OpenRouter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Requested,
    Busy,
    ReviewRequired,
    Blocked,
    Unconfirmed,
}

#[derive(Serialize)]
struct Handoff {
    version: u8,
    source: Source,
    status: Status,
}

fn request(
    source: Source,
    gate: impl FnOnce() -> Result<Gate, String>,
    launch: impl FnOnce(Page) -> io::Result<Status>,
) -> Handoff {
    let status = match source {
        Source::Choose => launch(Page::Choose).unwrap_or(Status::Blocked),
        Source::Ollama => launch(Page::Local).unwrap_or(Status::Blocked),
        Source::OpenRouter => match gate() {
            Ok(Gate::Ready { .. }) => launch(Page::Auto).unwrap_or(Status::Blocked),
            Ok(Gate::Busy) => Status::Busy,
            Ok(Gate::Review(_)) => Status::ReviewRequired,
            Err(_) => Status::Blocked,
        },
    };
    Handoff {
        version: 1,
        source,
        status,
    }
}

const PROJECT_ID: &str = "VAPOR_OPENCODE_PROJECT_ID";

// Read "." for the CLI. The process still holds the
// directory even if someone replaces that path while a terminal starts.
fn project_id(path: &Path) -> io::Result<(u64, u64)> {
    private_file::directory_identity(&fs::metadata(path)?)
        .ok_or_else(|| io::ErrorKind::Unsupported.into())
}

pub(super) fn handoff(source: Source) -> Result<i32, String> {
    crate::client::require_person_context("OpenCode")?;
    let response = match project_id(Path::new(".")) {
        Ok((device, inode))
            if std::env::var_os(PROJECT_ID).is_none_or(|value| {
                value == std::ffi::OsStr::new(&format!("{device}:{inode}"))
            }) =>
        {
            request(source, paid_gate, |page| present(page, (device, inode)))
        }
        _ => Handoff {
            version: 1,
            source,
            status: Status::Blocked,
        },
    };
    println!(
        "{}",
        serde_json::to_string(&response).map_err(|_| "Could not report the terminal request.")?
    );
    Ok(0)
}

pub(super) fn setup(page: Page) -> Result<i32, String> {
    if let Page::BenchmarkedAuto(percent) = page {
        AutoSelection::TerminalScore(percent).check()?;
    }
    if !matches!(page, Page::Local | Page::Choose) {
        match paid_gate()? {
            Gate::Busy => {
                println!("{BUSY} Check vapor opencode status.");
                return Ok(0);
            }
            Gate::Review(message) => return Err(message.into()),
            Gate::Ready { connected } if page == Page::Connect => {
                profile(&root()?, true)?;
                if connected {
                    println!("OpenCode installed. OpenRouter sign-in saved.");
                    return Ok(0);
                }
            }
            Gate::Ready { .. } => (),
        }
    }
    let result = project_id(Path::new(".")).and_then(|id| present(page, id));
    if !matches!(result, Ok(Status::Requested)) {
        return Err(format!(
            "Could not confirm a separate terminal. Check for an open window. If needed, run vapor {} in a personal terminal.",
            page.command()
        ));
    }
    println!(
        "Requested a separate terminal for vapor {}.\n{}",
        page.command(),
        page.next_step()
    );
    Ok(0)
}

const SCRIPT: &str = "OpenCode.command";

// A fixed file name is the only argument the desktop sees. The executable
// and project are links in a private directory, never interpolated into shell
// input. Only parsed numbers enter the script. Check the directory we actually
// entered before acknowledging it, while the CLI still holds the original.
fn prepare(
    dir: &Path,
    exe: &Path,
    project: &Path,
    page: Page,
    (device, inode): (u64, u64),
) -> io::Result<PathBuf> {
    if !exe.is_absolute()
        || !project.is_absolute()
        || exe
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(u8::is_ascii_control)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let stat = match Platform::current() {
        Platform::MacOs => "/usr/bin/stat -f '%Ud:%Ui' .",
        Platform::Linux if Path::new("/usr/bin/stat").is_file() => "/usr/bin/stat -c '%d:%i' .",
        Platform::Linux => "/bin/stat -c '%d:%i' .",
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    update::symlink(exe, &dir.join("client"))?;
    update::symlink(project, &dir.join("project"))?;
    let path = dir.join(SCRIPT);
    let script = format!(
        r#"#!/bin/sh
set -eu
dir=${{0%/*}}
client=$(/usr/bin/readlink "$dir/client")
unset {PROJECT_ID}
cd -P "$dir/project"
actual=$({stat})
[ "$actual" = "{device}:{inode}" ]
[ . -ef "$dir/project" ]
/bin/mkdir "$dir/ready"
exec "$client" {}
"#,
        page.command()
    );
    fs::write(&path, script)?;
    fs::set_permissions(&path, private_file::directory_permissions()?)?;
    Ok(path)
}

fn terminal(platform: Platform, path: &Path) -> io::Result<Command> {
    let (program, flags): (&str, &[&str]) = match platform {
        Platform::MacOs => ("/usr/bin/open", &["-b", "com.apple.Terminal"]),
        Platform::Linux if Path::new("/usr/bin/gnome-terminal").is_file() => {
            ("/usr/bin/gnome-terminal", &["--", "/bin/sh"])
        }
        Platform::Linux if Path::new("/usr/bin/x-terminal-emulator").is_file() => {
            ("/usr/bin/x-terminal-emulator", &["-e", "/bin/sh"])
        }
        Platform::Linux => ("/usr/bin/xterm", &["-e", "/bin/sh"]),
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    let mut cmd = checkout::command(Path::new(program));
    cmd.stdin(Stdio::null()).args(flags).arg(path);
    Ok(cmd)
}

// Only failures before a successful spawn can rule out an open terminal.
fn present(page: Page, project: (u64, u64)) -> io::Result<Status> {
    // Do not open a personal window for an alternate home or relay user.
    let home = paths::account_home().ok_or(io::ErrorKind::NotFound)?;
    if std::env::var_os("HOME").as_deref() != Some(home.as_os_str()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let platform = Platform::current();
    let base = if platform == Platform::MacOs {
        "/private/tmp"
    } else {
        "/tmp"
    };
    present_in(Path::new(base), page, project, |script| {
        terminal(platform, script)?.spawn()
    })
}

fn present_in(
    base: &Path,
    page: Page,
    project: (u64, u64),
    launch: impl FnOnce(&Path) -> io::Result<std::process::Child>,
) -> io::Result<Status> {
    // Settings terminates this command when the project view goes away.
    // Remove the temporary links before honoring that request.
    vapor_os::process::with_termination_cleanup(|cancelled| {
        let stage = tempfile::Builder::new()
            .prefix("vapor-")
            .permissions(private_file::directory_permissions()?)
            .tempdir_in(base)?;
        let script = prepare(
            stage.path(),
            &update::running_program()?.canonicalize()?,
            &std::env::current_dir()?,
            page,
            project,
        )?;
        if cancelled.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let child = launch(&script)?;
        Ok(acknowledge(
            child,
            &stage.path().join("ready"),
            Duration::from_secs(10),
            cancelled,
        ))
    })
}

// The script acknowledges the resolved project immediately before exec.
// It cannot confirm that OpenCode started or the person approved anything.
fn acknowledge(
    mut child: std::process::Child,
    ready: &Path,
    limit: Duration,
    cancelled: &AtomicBool,
) -> Status {
    let start = Instant::now();
    while !ready.is_dir() {
        if cancelled.load(Ordering::SeqCst) {
            return Status::Unconfirmed;
        }
        match child.try_wait() {
            Ok(None) => (),
            Ok(Some(status)) if status.success() => (),
            _ => return Status::Unconfirmed,
        }
        if start.elapsed() > limit {
            return Status::Unconfirmed;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Status::Requested
}

#[cfg(test)]
mod lifetime;

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_providers::opencode::allowance::{Receipt, Usd};

    #[test]
    fn local_requests_skip_paid_state_and_report_only_the_terminal_handoff() {
        for status in [Status::Requested, Status::Blocked, Status::Unconfirmed] {
            let choice = request(
                Source::Choose,
                || panic!("choosing a source read the OpenRouter profile"),
                |page| {
                    assert_eq!(page, Page::Choose);
                    Ok(status)
                },
            );
            assert_eq!(
                serde_json::to_value(choice).unwrap(),
                serde_json::json!({"version": 1, "source": "choose", "status": status})
            );
        }
        let local = request(
            Source::Ollama,
            || panic!("queried an OpenRouter profile"),
            |page| {
                assert_eq!(page, Page::Local);
                Ok(Status::Requested)
            },
        );
        assert_eq!(
            serde_json::to_string(&local).unwrap(),
            r#"{"version":1,"source":"ollama","status":"requested"}"#
        );
        let paid = request(
            Source::OpenRouter,
            || Ok(Gate::Ready { connected: false }),
            |page| {
                assert_eq!(page, Page::Auto);
                Ok(Status::Unconfirmed)
            },
        );
        assert_eq!(
            serde_json::to_string(&paid).unwrap(),
            r#"{"version":1,"source":"openrouter","status":"unconfirmed"}"#
        );
        let blocked = request(
            Source::Ollama,
            || panic!("queried an OpenRouter profile"),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        );
        assert_eq!(blocked.status, Status::Blocked);
    }

    #[test]
    fn paid_refusals_never_spawn_or_disclose_the_reason_text() {
        for (gate, reason) in [
            (Ok(Gate::Busy), "busy"),
            (Ok(Gate::Review("private details")), "review_required"),
            (Err("private path".into()), "blocked"),
        ] {
            let response = request(Source::OpenRouter, || gate, |_| panic!("opened a terminal"));
            assert_eq!(
                json!(response),
                json!({"version":1,"source":"openrouter","status":reason})
            );
        }
    }

    #[test]
    fn a_desktop_exit_cannot_confirm_the_project_or_a_completed_launch() {
        if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        for code in ["0", "1"] {
            let mut child = Command::new("/bin/sh")
                .args(["-c", &format!("exit {code}")])
                .env_clear()
                .spawn()
                .unwrap();
            child.wait().unwrap();
            assert_eq!(
                acknowledge(child, &ready, Duration::ZERO, &AtomicBool::new(false)),
                Status::Unconfirmed
            );
        }
        fs::create_dir(&ready).unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 1"])
            .env_clear()
            .spawn()
            .unwrap();
        child.wait().unwrap();
        assert_eq!(
            acknowledge(child, &ready, Duration::ZERO, &AtomicBool::new(false)),
            Status::Requested
        );
    }

    #[test]
    fn only_login_handoffs_refer_to_saved_setup() {
        assert!(Page::Local.next_step().contains("Ollama"));
        for page in [
            Page::Choose,
            Page::Local,
            Page::Credits,
            Page::Auto,
            Page::BenchmarkedAuto(57),
        ] {
            assert!(!page.next_step().contains("opencode status"));
        }
        for page in [Page::Connect, Page::Login] {
            assert!(page.next_step().contains("opencode status"));
        }
    }

    #[test]
    fn a_probe_leaves_an_in_progress_connection_and_its_private_ledger_alone() {
        let dir = tempfile::Builder::new()
            .permissions(private_file::directory_permissions().unwrap())
            .tempdir()
            .unwrap();
        let wallet = Wallet(dir.path().to_path_buf());
        let ledger = dir.path().join("allowance.json");
        let inspect = || Snapshot::inspect(dir.path()).unwrap().json();
        assert_eq!(inspect()["openrouter"], "disconnected");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let lock = wallet.exclusive().unwrap();
        assert_eq!(inspect()["busy"], true);
        wallet
            .update(|l| {
                l.connection = Some("ac".repeat(16));
                l.limit = Usd::budget("18.47");
                l.last = Some(Receipt {
                    generation: Some("gen-fixture-1".into()),
                    charge: Usd::budget("1.11").unwrap(),
                    model: "example/hidden".into(),
                    estimated: false,
                });
                l.paused = true;
                Ok(())
            })
            .unwrap();
        drop(lock);
        let bytes = fs::read(&ledger).unwrap();
        let status = inspect();
        assert_eq!(status["openrouter"], "saved");
        assert_eq!(status["busy"], false);
        assert_eq!(status["weekly_limit_set"], true);
        assert_eq!(status["review_required"], true);
        let text = status.to_string();
        for value in [
            "acacacac",
            "18470000000",
            "1110000000",
            "gen-fixture-1",
            "example/hidden",
        ] {
            assert!(!text.contains(value));
        }
        assert_eq!(fs::read(&ledger).unwrap(), bytes);

        let mut invalid: Value = serde_json::from_slice(&bytes).unwrap();
        invalid["version"] = json!(0);
        fs::write(&ledger, invalid.to_string()).unwrap();
        assert!(Snapshot::inspect(dir.path()).is_err());
    }

    #[test]
    fn a_replacement_project_cannot_acknowledge_or_start_a_terminal() {
        if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
            return;
        }
        for (page, link) in [
            (Page::Local, false),
            (Page::Auto, true),
            (Page::Choose, true),
            (Page::Choose, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("chosen");
            fs::create_dir(&folder).unwrap();
            let id = project_id(&folder).unwrap();
            let script = prepare(root.path(), Path::new("/bin/echo"), &folder, page, id).unwrap();
            fs::rename(&folder, root.path().join("original")).unwrap();
            if link {
                update::symlink(root.path(), &folder).unwrap();
            } else {
                fs::create_dir(&folder).unwrap();
            }
            let result = Command::new("/bin/sh")
                .arg(script)
                .env_clear()
                .output()
                .unwrap();
            assert!(!result.status.success());
            assert!(!root.path().join("ready").exists());
            assert!(result.stdout.is_empty());
        }
    }

    #[test]
    fn desktop_receives_only_a_fixed_action_and_handles_project_names_as_data() {
        if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("予算 β $(printf other) ' & $HOME");
        fs::create_dir(&project).unwrap();
        let exe = root.path().join("client $(printf unexpected) '");
        fs::write(&exe, "#!/bin/sh\n[ -z \"$VAPOR_OPENCODE_PROJECT_ID\" ] || exit 17\npwd -P\nprintf '%s\\n' \"$@\"\n").unwrap();
        fs::set_permissions(&exe, private_file::directory_permissions().unwrap()).unwrap();
        for (page, expected) in [
            (Page::Choose, "opencode"),
            (Page::Connect, "opencode\nlogin"),
            (Page::Login, "opencode\nlogin"),
            (Page::Auto, "opencode\n--auto"),
            (
                Page::BenchmarkedAuto(55),
                "opencode\n--min-terminal-score\n55",
            ),
            (Page::Local, "opencode\n--local"),
            (Page::Credits, "opencode\ncredits"),
        ] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let script = prepare(
                directory.path(),
                &exe,
                &project,
                page,
                project_id(&project).unwrap(),
            )
            .unwrap();
            assert!(private_file::is_private(&script.metadata().unwrap()).unwrap());
            for platform in [Platform::Linux, Platform::MacOs] {
                let cmd = terminal(platform, &script).unwrap();
                assert_eq!(cmd.get_args().last(), Some(script.as_os_str()));
                assert!(
                    !cmd.get_envs()
                        .any(|(k, _)| k.to_string_lossy().starts_with("VAPOR_"))
                );
            }
            let result = Command::new("/bin/sh")
                .arg(&script)
                .env_clear()
                .env(PROJECT_ID, "untrusted")
                .output()
                .unwrap();
            assert!(result.status.success());
            assert_eq!(
                String::from_utf8(result.stdout).unwrap(),
                format!(
                    "{}\n{expected}\n",
                    project.canonicalize().unwrap().display()
                )
            );
            assert!(directory.path().join("ready").is_dir());
        }
        let directory = tempfile::tempdir_in(root.path()).unwrap();
        let vanished = root.path().join("missing");
        let script = prepare(
            directory.path(),
            &exe,
            &vanished,
            Page::Auto,
            project_id(&project).unwrap(),
        )
        .unwrap();
        let result = Command::new("/bin/sh")
            .arg(&script)
            .env_clear()
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(!directory.path().join("ready").exists());
        assert!(!result.stdout.windows(8).any(|s| s == b"opencode"));
    }
}
