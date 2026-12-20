// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A coding agent can prepare the client and request a view. Only the
//! separate desktop terminal runs personal commands and receives replies.

use super::{
    AutoSelection, DEFAULTS, Wallet, account, checkout, install, profile, profile_path, root,
    wallet::BUSY,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use vapor_os::{
    paths::{self, Platform},
    private_file, update,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command) enum Page {
    Connect,
    Login,
    Auto,
    BenchmarkedAuto(u8),
    Credits,
    Local,
}

impl Page {
    fn argument(self) -> Cow<'static, str> {
        let arg = match self {
            Self::Connect | Self::Login => "login",
            Self::Auto => "--auto",
            Self::BenchmarkedAuto(percent) => {
                return format!("--min-terminal-score {percent}").into();
            }
            Self::Credits => "credits",
            Self::Local => "--local",
        };
        arg.into()
    }

    // The launcher acknowledges the terminal before it runs the command.
    // No saved state can confirm which Ollama model the person will choose.
    fn next_step(self) -> &'static str {
        match self {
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

pub(super) fn setup(page: Page) -> Result<i32, String> {
    if let Page::BenchmarkedAuto(percent) = page {
        AutoSelection::TerminalScore(percent).check()?;
    }
    if page != Page::Local {
        let wallet = inspect_wallet(&profile_path()?)?;
        if wallet.busy()? {
            println!("{BUSY} Check vapor opencode status.");
            return Ok(0);
        }
        let state = wallet.snapshot()?;
        if let Some(message) = account::review(&state) {
            return Err(message.into());
        }
        if page == Page::Connect {
            profile(&root()?, true)?;
            if state.connection.is_some() {
                println!("OpenCode installed. OpenRouter sign-in saved.");
                return Ok(0);
            }
        }
    }
    present(page).map_err(|_| format!(
        "Could not confirm a separate terminal. Check for an open window. If needed, run vapor opencode {} in a personal terminal.",
        page.argument()
    ))?;
    println!(
        "Requested a separate terminal for vapor opencode {}.\n{}",
        page.argument(),
        page.next_step()
    );
    Ok(0)
}

const SCRIPT: &str = "OpenCode.command";

// A fixed file name is the only argument the desktop sees. The executable
// and project are links in a private directory, never interpolated into shell
// input. An optional score is rendered from the parsed integer. Acknowledge
// only after resolving both links, so the caller can remove the directory.
fn prepare(dir: &Path, exe: &Path, project: &Path, page: Page) -> io::Result<PathBuf> {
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
    update::symlink(exe, &dir.join("client"))?;
    update::symlink(project, &dir.join("project"))?;
    let path = dir.join(SCRIPT);
    let script = format!(
        r#"#!/bin/sh
set -eu
dir=${{0%/*}}
client=$(/usr/bin/readlink "$dir/client")
cd -P "$dir/project"
/bin/mkdir "$dir/ready"
exec "$client" opencode {}
"#,
        page.argument()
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

fn present(page: Page) -> io::Result<()> {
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
    let stage = tempfile::Builder::new()
        .prefix("vapor-")
        .permissions(private_file::directory_permissions()?)
        .tempdir_in(base)?;
    let script = prepare(
        stage.path(),
        &update::running_program()?.canonicalize()?,
        &std::env::current_dir()?,
        page,
    )?;
    let mut child = terminal(platform, &script)?.spawn()?;
    let ready = stage.path().join("ready");
    let start = Instant::now();
    while !ready.is_dir() {
        if child.try_wait()?.is_some_and(|status| !status.success())
            || start.elapsed() > Duration::from_secs(10)
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_providers::opencode::allowance::{Receipt, Usd};

    #[test]
    fn only_login_handoffs_refer_to_saved_setup() {
        assert!(Page::Local.next_step().contains("Ollama"));
        for page in [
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
    fn desktop_receives_only_a_fixed_action_and_handles_project_names_as_data() {
        if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("repo $(printf other) ' & $HOME");
        fs::create_dir(&project).unwrap();
        let exe = root.path().join("client $(printf unexpected) '");
        fs::write(&exe, "#!/bin/sh\npwd -P\nprintf '%s\\n' \"$@\"\n").unwrap();
        fs::set_permissions(&exe, private_file::directory_permissions().unwrap()).unwrap();
        for (page, action) in [
            (Page::Connect, "login"),
            (Page::Login, "login"),
            (Page::Auto, "--auto"),
            (Page::BenchmarkedAuto(55), "--min-terminal-score\n55"),
            (Page::Local, "--local"),
            (Page::Credits, "credits"),
        ] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let script = prepare(directory.path(), &exe, &project, page).unwrap();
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
                .output()
                .unwrap();
            assert!(result.status.success());
            assert_eq!(
                String::from_utf8(result.stdout).unwrap(),
                format!(
                    "{}\nopencode\n{action}\n",
                    project.canonicalize().unwrap().display()
                )
            );
            assert!(directory.path().join("ready").is_dir());
        }
        let directory = tempfile::tempdir_in(root.path()).unwrap();
        let vanished = root.path().join("missing");
        let script = prepare(directory.path(), &exe, &vanished, Page::Auto).unwrap();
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
