// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor doctor` says what keeps Vapor from working on this computer, and what fixes it.
//!
//! It only looks. Agents run it too, so it needs no token of the person's, and it names a
//! login by its ID instead of its address.

pub(crate) mod codex;
mod files;

use crate::client::VaporClient;
use crate::onboarding::logins;
use crate::rex::settings::remote_control;
use crate::shared::label;
use serde::Serialize;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use vapor_home::first_run::rex_trouble;
use vapor_proto::home::Rex;
use vapor_proto::settings::Saved;
use vapor_proto::{AccountRecord, PoolSnapshot, ProviderKind};
use vapor_providers::client_update::{self, Update};
use vapor_providers::judge::{ApprovalMode, ApprovalSettings};
use vapor_providers::onboarding::duplicate_readiness;

/// Where Vapor Browser listens.
pub const DEFAULT_BROWSER_URL: &str = "http://127.0.0.1:7846";

/// The API revision of the oldest Rex that the daemon can use. A test compares it with the
/// daemon's own.
const OLDEST_REX: u64 = 26;

/// From fine to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    /// Vapor works, but not as well as it could.
    Warn,
    /// Something doesn't work until it is fixed.
    Error,
}

impl CheckStatus {
    const fn marker(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Warn => "⚠",
            Self::Error => "✗",
        }
    }
}

/// One thing that `vapor doctor` looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// `daemon`, `rex`, `logins`, `codex`, `antigravity`, `permissions`, or `settings`.
    pub name: &'static str,
    pub status: CheckStatus,
    pub says: String,
    /// What to do about it. Every problem has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// The words can hold names and reasons that somebody else chose.
impl Check {
    fn fine(name: &'static str, says: impl AsRef<str>) -> Self {
        Self {
            name,
            status: CheckStatus::Ok,
            says: label(says.as_ref()),
            fix: None,
        }
    }

    fn warn(name: &'static str, says: impl AsRef<str>, fix: impl AsRef<str>) -> Self {
        Self {
            status: CheckStatus::Warn,
            fix: Some(label(fix.as_ref())),
            ..Self::fine(name, says)
        }
    }

    fn error(name: &'static str, says: impl AsRef<str>, fix: impl AsRef<str>) -> Self {
        Self {
            status: CheckStatus::Error,
            ..Self::warn(name, says, fix)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// The worst status among the checks.
    pub overall: CheckStatus,
    pub checks: Vec<Check>,
}

pub async fn collect_doctor_report() -> DoctorReport {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let home = home.unwrap_or_default();
    let mut checks = examine(
        VaporClient::local_from_env(),
        &home,
        &service_file(&home),
        crate::rex::find_rex_binary(),
    )
    .await;
    if home.as_os_str().is_empty() {
        checks.push(Check::warn(
            "settings",
            "Vapor can't find your settings files.",
            "Set HOME to your home folder.",
        ));
    } else {
        let variable = std::env::var("VAPOR_APPROVALS").ok();
        checks.push(permissions(&home, variable.as_deref()));
        checks.extend(settings_problem(&home));
        #[cfg(unix)]
        checks.extend(proxy_problem(&home));
    }
    let worst = checks.iter().map(|check| check.status).max();
    DoctorReport {
        overall: worst.unwrap_or(CheckStatus::Ok),
        checks,
    }
}

async fn examine(
    client: Result<VaporClient, String>,
    home: &Path,
    service_file: &Path,
    rex: Option<PathBuf>,
) -> Vec<Check> {
    let daemon = async {
        let client = match client {
            Ok(client) => client,
            Err(why) => {
                let says = format!("Vapor can't use the address in VAPOR_DAEMON_URL: {why}.");
                return (
                    Check::error("daemon", says, "Unset VAPOR_DAEMON_URL."),
                    vec![],
                );
            }
        };
        let health = client.health_info().await.ok().flatten();
        let version = health.map(|health| health.version);
        let gone = crate::daemon::missing_program(service_file);
        let daemon = service(version.as_deref(), service_file.is_file(), gone.as_deref());
        let logins = match version {
            None => Vec::new(),
            Some(_) => match client.snapshot().await {
                Ok(pool) => login_checks(&pool, home),
                Err(why) => vec![Check::error(
                    "logins",
                    format!("Vapor couldn't read its logins: {why}."),
                    "Run `vapor daemon restart`.",
                )],
            },
        };
        (daemon, logins)
    };
    let rex = async {
        let state = ask_rex(rex.clone()).await;
        let runs = rex.filter(|_| state == Some(Rex::Connected));
        let groups = tokio::task::spawn_blocking(move || remote_control(&runs?)).await;
        (state, groups.ok().flatten())
    };
    let ((daemon, logins), (rex, groups)) = tokio::join!(daemon, rex);
    let mut checks = vec![daemon, rex_check(rex)];
    if groups == Some(false) {
        checks.push(Check::warn(
            "rex",
            "Rex doesn't let Vapor switch groups, so a session that you open stays in the \
             background.",
            "In Rex, turn on Remote Control under Settings > General.",
        ));
    }
    checks.extend(logins);
    checks.extend(failed_updates(home));
    checks
}

/// The daemon updates these clients, because their own ways to do it are off in Vapor's sessions.
fn failed_updates(home: &Path) -> Vec<Check> {
    let mut checks = Vec::new();
    for (client, command) in client_update::CLIENTS {
        let worked = Update::last(client, home).and_then(|last| last.worked);
        if worked == Some(false) && client_update::program(client, home).is_some() {
            let name = logins::name(client);
            checks.push(Check::warn(
                client.as_str(),
                format!("Vapor's last update of {name} failed, so new models may be missing."),
                format!("Run `{command} update`."),
            ));
        }
    }
    checks
}

/// The file that makes the system start the daemon when the person logs in.
pub(crate) fn service_file(home: &Path) -> PathBuf {
    if crate::systemd::applies() {
        crate::systemd::unit_path(home)
    } else {
        crate::daemon::default_plist_path(home)
    }
}

fn service(running: Option<&str>, installed: bool, gone: Option<&Path>) -> Check {
    const OWN: &str = env!("CARGO_PKG_VERSION");
    if let Some(program) = gone {
        let says = format!(
            "Vapor's service starts {}, which is gone.",
            program.display()
        );
        let fix = "Run `vapor daemon install`.";
        return match running {
            None => Check::error("daemon", says, fix),
            Some(_) => Check::warn("daemon", says, fix),
        };
    }
    let log = if crate::systemd::applies() {
        "`journalctl --user -u vapord`"
    } else {
        "~/Library/Logs/vapord.log"
    };
    match running {
        None if installed => Check::error(
            "daemon",
            "Vapor's daemon isn't running.",
            format!("Run `vapor daemon start`. If it stops again, {log} says why."),
        ),
        None => Check::error(
            "daemon",
            "Vapor's daemon isn't installed.",
            "Run `vapor daemon install`.",
        ),
        Some(version) if version != OWN => Check::warn(
            "daemon",
            format!("The daemon runs Vapor {version}, and this command is Vapor {OWN}."),
            "Run `vapor daemon restart`.",
        ),
        Some(_) if !installed => Check::warn(
            "daemon",
            "Vapor's daemon is running, but nothing starts it when you log in.",
            "Run `vapor daemon install`.",
        ),
        Some(_) => Check::fine(
            "daemon",
            format!("Vapor {OWN} is running, and it starts when you log in."),
        ),
    }
}

/// Asks Rex itself how it is. The daemon tells that only to the person's own screen. `None`
/// means that Rex gave no answer that Vapor understands.
pub(crate) async fn ask_rex(program: Option<PathBuf>) -> Option<Rex> {
    let Some(program) = program else {
        return Some(Rex::NotInstalled);
    };
    let asked = tokio::process::Command::new(program)
        .args(["--autostart=false", "--timeout=2s"])
        .args(["api", "call", "server.status"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(4), asked).await;
    let out = out.ok()?.ok()?;
    rex_says(
        out.status.code(),
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

fn rex_says(code: Option<i32>, out: &str, error: &str) -> Option<Rex> {
    let revision = serde_json::from_str::<serde_json::Value>(out)
        .ok()
        .and_then(|status| status["api_revision"].as_u64());
    // How a Rex that lacks the request or an option refuses it.
    let unknown = ["unknown command", "unknown flag", "unknown method"];
    match (code, revision) {
        (Some(0), Some(OLDEST_REX..)) => Some(Rex::Connected),
        (Some(0), Some(_)) => Some(Rex::TooOld),
        _ if unknown.iter().any(|words| error.contains(words)) => Some(Rex::TooOld),
        (Some(4), _) => Some(Rex::NotRunning),
        _ => None,
    }
}

fn rex_check(rex: Option<Rex>) -> Check {
    match rex.map(rex_trouble) {
        Some(None) => Check::fine("rex", "Rex is running."),
        Some(Some((says, fix))) => Check::error("rex", says, fix),
        None => Check::error("rex", "Rex didn't answer.", "Quit Rex, and open it again."),
    }
}

fn login_checks(pool: &PoolSnapshot, home: &Path) -> Vec<Check> {
    let (mut checks, mut set_up) = (Vec::new(), 0);
    for client in ProviderKind::ALL {
        let rows = logins::rows(pool.clone(), client, home);
        if !rows.is_empty() && logins::program(client, home).is_none() {
            checks.push(Check::error(
                "logins",
                format!(
                    "{} isn't installed, so its logins can't start a session.",
                    logins::name(client)
                ),
                format!("Install it from {}.", logins::install_page(client)),
            ));
            continue;
        }
        if !rows.is_empty() && vapor_core::health::usage_failed(pool, client) {
            checks.push(Check::warn(
                "usage",
                format!("Vapor couldn't refresh usage for {}. Mission workers may have to wait.", client.product_name()),
                "Open Usage and refresh the login. If this network requires a proxy, check `vapor daemon proxy`.",
            ));
        }
        for row in &rows {
            match login_check(row) {
                Some(check) => checks.push(check),
                None => set_up += 1,
            }
        }
        checks.extend(files::checks(&rows, home));
        let codex = client == ProviderKind::Codex && !rows.is_empty();
        if codex && client_update::program(client, home).is_none() {
            checks.push(Check::fine(
                "codex",
                "Vapor doesn't update this copy of Codex. Run `codex update` to get new models.",
            ));
        }
    }
    match set_up {
        0 if checks.is_empty() => checks.push(Check::error(
            "logins",
            "No harness is set up.",
            "Run `vapor` to add one.",
        )),
        0 => {}
        1 => checks.insert(0, Check::fine("logins", "1 login is set up.")),
        many => checks.insert(
            0,
            Check::fine("logins", format!("{many} logins are set up.")),
        ),
    }
    checks
}

/// What a person has to know about this login, or nothing when it works.
fn login_check(row: &AccountRecord) -> Option<Check> {
    let id = &row.id.0;
    if let Some(reason) = logins::hold(&row.readiness) {
        let reason = reason.trim_end_matches('.');
        return Some(Check::fine(
            "logins",
            format!("{id} is paused ({reason}). To resume it, run `vapor harness unhold {id}`."),
        ));
    }
    if logins::needed_sign_in(&row.readiness) {
        return Some(Check::error(
            "logins",
            format!("{id} is signed out."),
            format!("Run `vapor harness login {id}`."),
        ));
    }
    if duplicate_readiness(&row.readiness) {
        return Some(Check::warn(
            "logins",
            format!("{id} is the same account as another login, so Vapor doesn't use it."),
            format!("Run `vapor harness rm {id}`."),
        ));
    }
    None
}

/// A missing file uses defaults. A link to a missing file needs repair.
fn settings_text(path: &Path) -> std::io::Result<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(_) if path.is_file() => std::fs::read_to_string(path).map(Some),
        Ok(_) => Err(std::io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(unix)]
fn proxy_problem(home: &Path) -> Option<Check> {
    use vapor_providers::proxy::{Action, configure};
    configure(home, Action::Show)
        .err()
        .map(|why| Check::warn("proxy", "Vapor can't read the saved proxy settings.", why))
}

fn settings_problem(home: &Path) -> Option<Check> {
    // A parser error can quote the contents of the file.
    if let Ok(text) = settings_text(&home.join(Saved::FILE))
        && Saved::read(text.as_deref()).is_ok()
    {
        return None;
    }
    Some(Check::warn(
        "settings",
        format!("Vapor couldn't read ~/{}.", Saved::FILE),
        "Check the link target, file permissions, JSON, and setting values.",
    ))
}

/// How a client's requests for permission are answered in sessions that Vapor starts.
fn permissions(home: &Path, variable: Option<&str>) -> Check {
    let file_problem = || {
        Check::warn(
            "permissions",
            "Vapor couldn't read your permission settings.",
            "Check the link target, permissions, and contents of ~/.config/vapor/approvals.json.",
        )
    };
    let Ok(text) = settings_text(&ApprovalSettings::path(home)) else {
        return file_problem();
    };
    // Serde can read a struct from an array, but the daemon edits fields by name.
    if text
        .as_deref()
        .is_some_and(|file| !file.trim_start().starts_with('{'))
    {
        return file_problem();
    }
    let resolve = |value| ApprovalSettings::resolve(text.as_deref().map(Ok), value);
    let (settings, problems) = resolve(variable);
    if !problems.is_empty() {
        // Diagnose the file separately. The error itself can contain either value.
        if variable.is_none() || !resolve(None).1.is_empty() {
            return file_problem();
        }
        return Check::warn(
            "permissions",
            "Vapor doesn't recognize the permission mode in VAPOR_APPROVALS.",
            "Set VAPOR_APPROVALS to `auto`, `review`, or `off`.",
        );
    }
    Check::fine(
        "permissions",
        match settings.mode {
            ApprovalMode::Auto => {
                "Vapor allows the permission requests that it finds safe, and leaves the others to you."
            }
            ApprovalMode::Review | ApprovalMode::Off => {
                "You answer every permission request yourself."
            }
        },
    )
}

/// One sentence for each check, and under a problem what fixes it.
pub fn format_doctor_report(report: &DoctorReport) -> String {
    let mut text = String::new();
    for check in &report.checks {
        let _ = writeln!(text, "{} {}", check.status.marker(), check.says);
        if let Some(fix) = &check.fix {
            let _ = writeln!(text, "  {fix}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vapor_core::ranking::hold_readiness;
    use vapor_proto::AccountReadiness;
    use vapor_test_support::write_executable;

    fn says(checks: &[Check]) -> String {
        format_doctor_report(&DoctorReport {
            overall: CheckStatus::Ok,
            checks: checks.to_vec(),
        })
    }

    fn login(id: &str, readiness: AccountReadiness) -> AccountRecord {
        let mut row = logins::record(
            &logins::Place {
                client: ProviderKind::Claude,
                folder: None,
            },
            &logins::Account {
                email: "someone@example.com".into(),
                subject: None,
            },
        );
        row.id.0 = id.into();
        row.readiness = readiness;
        row
    }

    #[test]
    fn each_state_of_the_daemon_has_one_next_step() {
        let own = env!("CARGO_PKG_VERSION");
        let step = |running, installed| {
            let check = service(running, installed, None);
            (check.status, check.fix)
        };
        let run = |command: &str| Some(format!("Run `vapor daemon {command}`."));
        assert_eq!(step(Some(own), true), (CheckStatus::Ok, None));
        assert_eq!(
            step(Some(own), false),
            (CheckStatus::Warn, run("install")),
            "nothing would start it after the next login"
        );
        assert_eq!(
            step(Some("0.0.1"), true),
            (CheckStatus::Warn, run("restart"))
        );
        assert_eq!(step(None, false), (CheckStatus::Error, run("install")));
        let (status, fix) = step(None, true);
        assert_eq!(status, CheckStatus::Error);
        assert!(fix.unwrap().starts_with("Run `vapor daemon start`."));
        // Also while an old copy runs, because a restart would only end it.
        for (running, mark) in [(None, "✗"), (Some("0.0.1"), "⚠")] {
            assert_eq!(
                says(&[service(running, true, Some(Path::new("/old/vapord")))]),
                format!(
                    "{mark} Vapor's service starts /old/vapord, which is gone.\n  \
                     Run `vapor daemon install`.\n"
                )
            );
        }
    }

    #[test]
    fn rex_says_whether_vapor_can_use_it() {
        let ok = |revision: u64| format!(r#"{{"pid":1,"api_revision":{revision}}}"#);
        let none = "Error: no Rex server is running at /tmp/rex.sock, and autostart is disabled";
        for (code, out, error, rex) in [
            (0, ok(OLDEST_REX), "", Some(Rex::Connected)),
            (0, ok(OLDEST_REX - 1), "", Some(Rex::TooOld)),
            (4, String::new(), none, Some(Rex::NotRunning)),
            (
                2,
                String::new(),
                "Error: unknown command \"api\" for \"rex\"",
                Some(Rex::TooOld),
            ),
            (1, String::new(), "Error: permission denied", None),
            (0, "hello".into(), "", None),
        ] {
            assert_eq!(rex_says(Some(code), &out, error), rex, "{out} {error}");
        }
        let daemon = include_str!("../../vapord/src/rex_link.rs");
        assert!(
            daemon.contains(&format!("const OLDEST: u32 = {OLDEST_REX};")),
            "the daemon asks for another Rex than doctor"
        );
    }

    #[test]
    fn a_login_that_cannot_work_names_the_command_that_repairs_it() {
        let limited = |reason: &str, until| AccountReadiness::Limited {
            resets_at_secs: until,
            reason: reason.into(),
        };
        for fine in [AccountReadiness::Ready, limited("5h", Some(9))] {
            assert_eq!(login_check(&login("a", fine)), None);
        }
        let shown = |readiness| says(&[login_check(&login("claude:a", readiness)).unwrap()]);
        let signed_out = "✗ claude:a is signed out.\n  Run `vapor harness login claude:a`.\n";
        assert_eq!(shown(AccountReadiness::SignedOut), signed_out);
        let unverified = limited(vapor_providers::claude_auth::UNVERIFIED, None);
        assert_eq!(shown(unverified), signed_out);
        assert_eq!(
            shown(limited("Duplicate provider seat", None)),
            "⚠ claude:a is the same account as another login, so Vapor doesn't use it.\n  \
             Run `vapor harness rm claude:a`.\n"
        );
        // A pause in an older release could have any reason.
        for until in [None, Some(9)] {
            assert_eq!(
                shown(hold_readiness("for \x1b[2Jwork.".into(), until)),
                "✓ claude:a is paused (for  [2Jwork). To resume it, run `vapor harness unhold claude:a`.\n"
            );
        }
    }

    /// Puts a client where its own installer does.
    fn install(home: &Path, client: ProviderKind) {
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        if client != ProviderKind::Codex {
            return write_executable(bin.join(client.command()), "", 0o755);
        }
        let own = home.join(".codex/packages/standalone");
        let program = own.join("releases/0.180.0-mac/bin/codex");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        write_executable(&program, "", 0o755);
        std::fs::write(own.join("auto-update-version"), "0.180.0-mac").unwrap();
        vapor_os::update::symlink(&program, &bin.join("codex")).unwrap();
    }

    #[test]
    fn a_failed_update_shows_until_the_next_one_works() {
        for (client, name, command) in [
            (ProviderKind::Antigravity, "Antigravity", "agy"),
            (ProviderKind::Codex, "Codex", "codex"),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let home = folder.path();
            let last = |worked: &str| {
                let file = Update::file(client, home);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, format!(r#"{{"began":1,"worked":{worked}}}"#)).unwrap();
                says(&failed_updates(home))
            };
            assert_eq!(last("false"), "", "it was removed since");
            install(home, client);
            assert_eq!(
                last("false"),
                format!(
                    "⚠ Vapor's last update of {name} failed, so new models may be missing.\n  \
                     Run `{command} update`.\n"
                )
            );
            assert_eq!(last("null") + &last("true") + &last("?"), "");
        }
    }

    /// Vapor's sessions don't ask about updates, so nothing else would say it.
    #[test]
    fn doctor_names_only_a_failed_usage_read_until_it_recovers() {
        for client in ProviderKind::ALL {
            let mut row = login("example-private-id", AccountReadiness::Ready);
            row.provider = client;
            row.usage = Some(Default::default());
            let mut pool = PoolSnapshot {
                generated_at_secs: 20,
                accounts: vec![row],
                leases: Vec::new(),
                metadata: Default::default(),
            };
            let folder = tempfile::tempdir().unwrap();
            install(folder.path(), client);
            let reading = |pool: &PoolSnapshot| says(&login_checks(pool, folder.path()));
            assert!(!reading(&pool).contains("refresh usage"));
            vapor_core::health::mark_failed_usage(&mut pool, |_| true);
            let diagnostic = reading(&pool);
            assert!(
                diagnostic.contains(&format!("refresh usage for {}", client.product_name())),
                "{diagnostic}"
            );
            assert!(diagnostic.contains("vapor daemon proxy"));
            assert!(!diagnostic.contains("someone@example.com"));
            assert!(!format!("{:?}", pool.metadata).contains("example-private-id"));
            vapor_core::health::mark_failed_usage(&mut pool, |_| false);
            assert!(!reading(&pool).contains("refresh usage"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn doctor_warns_about_a_broken_proxy_without_echoing_it() {
        let home = tempfile::tempdir().unwrap();
        assert!(proxy_problem(home.path()).is_none());
        let dir = home.path().join(".config/vapor");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("managed-proxy.json"), "secret.example.invalid").unwrap();
        let shown = says(&[proxy_problem(home.path()).unwrap()]);
        assert!(shown.contains("proxy"));
        assert!(!shown.contains("secret.example.invalid"));
    }

    #[test]
    fn doctor_names_the_command_for_a_codex_that_vapor_does_not_update() {
        let mut row = login("codex:a", AccountReadiness::Ready);
        row.provider = ProviderKind::Codex;
        let pool = PoolSnapshot {
            generated_at_secs: 0,
            accounts: vec![row],
            leases: Vec::new(),
            metadata: Default::default(),
        };
        let one = "✓ 1 login is set up.\n";
        let folder = tempfile::tempdir().unwrap();
        install(folder.path(), ProviderKind::Codex);
        assert_eq!(says(&login_checks(&pool, folder.path())), one);

        let other = tempfile::tempdir().unwrap();
        let bin = other.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_executable(bin.join("codex"), "", 0o755);
        assert_eq!(
            says(&login_checks(&pool, other.path())),
            format!(
                "{one}✓ Vapor doesn't update this copy of Codex. Run `codex update` to get new \
                 models.\n"
            )
        );
    }

    #[test]
    fn doctor_names_unreadable_settings_without_quoting_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(Saved::FILE);
        assert!(settings_problem(dir.path()).is_none());
        std::fs::create_dir_all(&file).unwrap();
        assert!(settings_problem(dir.path()).is_some());
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, r#"{"claim-resets":"private value"}"#).unwrap();
        let warning = settings_problem(dir.path()).unwrap();
        assert_eq!(warning.status, CheckStatus::Warn);
        assert!(warning.says.contains(Saved::FILE));
        assert!(!says(&[warning]).contains("private value"));
        std::fs::write(file, r#"{"claim-resets":false}"#).unwrap();
        assert!(settings_problem(dir.path()).is_none());
    }

    #[test]
    fn broken_settings_for_permissions_name_the_place_to_correct() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let file = ApprovalSettings::path(home);
        assert_eq!(permissions(home, None).status, CheckStatus::Ok);
        let off = permissions(home, Some("off"));
        assert_eq!(off.status, CheckStatus::Ok);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"  {"mode":"review"}"#).unwrap();
        assert_eq!(permissions(home, None), off);
        let variable = permissions(home, Some("private value"));
        assert_eq!(variable.status, CheckStatus::Warn);
        assert!(variable.fix.as_ref().unwrap().contains("VAPOR_APPROVALS"));
        assert!(!says(&[variable]).contains("private value"));

        for invalid in [
            "{",
            r#"{"mode":"private value VAPOR_APPROVALS"}"#,
            r#"["auto",null,null,null,null,null,null,null]"#,
        ] {
            std::fs::write(&file, invalid).unwrap();
            let warning = permissions(home, Some("auto"));
            assert_eq!(warning.status, CheckStatus::Warn);
            assert!(warning.fix.as_ref().unwrap().contains("approvals.json"));
            assert!(!says(&[warning]).contains("private value"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn doctor_distinguishes_a_dangling_link_from_a_missing_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let settings = home.join(Saved::FILE);
        let approvals = ApprovalSettings::path(home);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("choices", &settings).unwrap();
        std::os::unix::fs::symlink("permissions", &approvals).unwrap();
        assert!(settings_problem(home).is_some());
        assert_eq!(permissions(home, None).status, CheckStatus::Warn);
        std::fs::write(settings.with_file_name("choices"), "{}").unwrap();
        std::fs::write(approvals.with_file_name("permissions"), "{}").unwrap();
        assert!(settings_problem(home).is_none());
        assert_eq!(permissions(home, None).status, CheckStatus::Ok);
        assert!(settings.is_symlink() && approvals.is_symlink());
    }

    /// Answers `GET /v1/health` and `GET /v1/snapshot` like a daemon with these logins.
    async fn daemon(rows: Vec<AccountRecord>) -> VaporClient {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let pool = PoolSnapshot {
            generated_at_secs: 0,
            accounts: rows,
            leases: Vec::new(),
            metadata: Default::default(),
        };
        let pool = serde_json::to_string(&pool).unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut asked = [0; 4096];
                let length = socket.read(&mut asked).await.unwrap_or(0);
                let asked = String::from_utf8_lossy(&asked[..length]).into_owned();
                let (status, body) = match asked.split(' ').nth(1) {
                    Some("/v1/health") => {
                        let version = env!("CARGO_PKG_VERSION");
                        let body = format!(r#"{{"status":"ok","version":"{version}"}}"#);
                        ("200 OK", body)
                    }
                    Some("/v1/snapshot") => ("200 OK", pool.clone()),
                    _ => ("404 Not Found", String::new()),
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        VaporClient::new(&at, None).unwrap()
    }

    #[tokio::test]
    async fn doctor_looks_at_the_daemon_rex_and_the_logins() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path();
        let place = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            write_executable(&path, text, 0o755);
            path
        };
        let installed = place(home.join("service"), "");
        place(home.join(".local/bin/claude"), "#!/bin/sh\n");
        // It answers only the exact requests, and never when it could start a server.
        let rex = home.join("rex");
        vapor_test_support::write_ready_script(
            &rex,
            r#"#!/bin/sh
case "$*" in
'--autostart=false --timeout=2s api call server.status') echo '{"api_revision":31}' ;;
'--autostart=false --timeout=5s do -e '*) echo '{"remote_control":false}' ;;
esac
"#,
            0o755,
        );

        let rows = vec![
            login("claude:a", AccountReadiness::Ready),
            login("claude:b", AccountReadiness::SignedOut),
        ];
        let client = daemon(rows).await;
        let checks = examine(Ok(client), home, &installed, Some(rex)).await;
        let own = env!("CARGO_PKG_VERSION");
        assert_eq!(
            says(&checks),
            format!(
                "✓ Vapor {own} is running, and it starts when you log in.\n\
                 ✓ Rex is running.\n\
                 ⚠ Rex doesn't let Vapor switch groups, so a session that you open stays in the \
                 background.\n  \
                 In Rex, turn on Remote Control under Settings > General.\n\
                 ✓ 1 login is set up.\n\
                 ✗ claude:b is signed out.\n  Run `vapor harness login claude:b`.\n"
            )
        );

        // Without a daemon nobody knows the logins, so doctor says nothing about them.
        let gone = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let checks = examine(Ok(gone), home, &home.join("missing"), None).await;
        let names: Vec<_> = checks.iter().map(|check| check.name).collect();
        assert_eq!(names, ["daemon", "rex"]);
        assert!(says(&checks).contains("Run `vapor daemon install`."));

        let nobody = daemon(Vec::new()).await;
        let checks = examine(Ok(nobody), home, &installed, None).await;
        let last = "✗ No harness is set up.\n  Run `vapor` to add one.\n";
        assert!(says(&checks).ends_with(last));
    }
}
