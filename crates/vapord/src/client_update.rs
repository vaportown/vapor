// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keeps Antigravity's and Codex's clients up to date, because a new model may need a new client.
//!
//! In every session Vapor switches off Antigravity's own updater and Codex's question about
//! updates. So the daemon runs `agy update` and `codex update` in the background, and nothing
//! waits for them.

use crate::home::models::logins;
use crate::state::DaemonState;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use vapor_os::process::{kill_group, own_group};
use vapor_proto::home::Secs;
use vapor_proto::{AccountReadiness, AccountRecord, ProviderKind};
use vapor_providers::client_update::{CLIENTS, Update, program};
use vapor_telemetry::fsutil::write_private_atomic;
use vapor_update::version::Version;

/// How often to look whether an update is due.
const LOOK: Duration = Duration::from_secs(10 * 60);
/// The least time between two updates, also after one that failed.
const EVERY: Secs = 6 * 3_600;
/// A client has 300 MB, and the connection may be slow.
const PATIENCE: Duration = Duration::from_secs(30 * 60);
/// A busy computer starts such a large program slowly.
const VERSION: Duration = Duration::from_secs(30);
/// The first release of Antigravity's client whose update leaves the old program in place while
/// a session runs it.
const KEEPS_OLD: Version = Version {
    major: 1,
    minor: 6,
    patch: 2,
    pre: Vec::new(),
};

/// It starts a client, so a daemon that doesn't read usage must not run it.
pub(crate) async fn keep(state: DaemonState) {
    loop {
        // Before the first look, too: the sessions that outlived the last daemon need a moment
        // to tell this one that they are open.
        sleep(LOOK).await;
        for (client, _) in CLIENTS {
            let (home, now) = (state.effective_home_dir(), DaemonState::now_secs());
            look(client, &home, &logins(&state, now), now).await;
        }
    }
}

/// Updates a client if that is due and disturbs no session. `logins` are this computer's.
async fn look(client: ProviderKind, home: &Path, logins: &[AccountRecord], now: Secs) {
    let ours = |login: &&AccountRecord| login.provider == client;
    let signed_in = logins.iter().filter(ours).any(|login| {
        matches!(
            login.readiness,
            AccountReadiness::Ready | AccountReadiness::Limited { .. }
        )
    });
    let recent = |last: Update| now.checked_sub(last.began).is_some_and(|age| age < EVERY);
    if !signed_in || Update::last(client, home).is_some_and(recent) {
        return;
    }
    let Some(program) = program(client, home) else {
        return;
    };
    let run = |word: &str| {
        let mut command = std::process::Command::new(&program);
        command.arg(word).current_dir(home).env("HOME", home);
        if client == ProviderKind::Codex {
            command.envs(codex_places(home));
        }
        command.stdin(Stdio::null()).stderr(Stdio::null());
        // It finishes also when the daemon ends. Half an update could leave no client at all.
        own_group(&mut command);
        Command::from(command)
    };
    let open = logins.iter().filter(ours).any(|l| l.active_sessions > 0);
    if client == ProviderKind::Antigravity && open {
        let said = timeout(VERSION, run("--version").kill_on_drop(true).output()).await;
        let said = said.ok().and_then(Result::ok);
        let version = said.and_then(|s| Version::parse(&String::from_utf8_lossy(&s.stdout)));
        if version.is_none_or(|version| version < KEEPS_OLD) {
            return;
        }
    }
    let note = |worked| {
        let update = Update { began: now, worked };
        let bytes = serde_json::to_vec(&update).unwrap_or_default();
        write_private_atomic(&Update::file(client, home), &bytes)
    };
    // Without this note, every look would begin another one.
    if note(None).is_err() {
        return;
    }
    let worked = match run("update").stdout(Stdio::null()).spawn() {
        Ok(mut update) => match timeout(PATIENCE, update.wait()).await {
            Ok(ended) => ended.is_ok_and(|status| status.success()),
            Err(_) => {
                if let Some(group) = update.id() {
                    let _ = kill_group(group);
                }
                let _ = update.wait().await;
                false
            }
        },
        Err(_) => false,
    };
    let _ = note(Some(worked));
}

/// Where Codex's installer finds its copy. It would write to the person's shell profile if
/// another folder came first on the path. The last one keeps the update away from Codex's
/// background server. A restart could end work there, and that server updates itself.
fn codex_places(home: &Path) -> [(&'static str, OsString); 4] {
    let bin = home.join(".local/bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let first = std::iter::once(bin.clone()).chain(std::env::split_paths(&path));
    [
        ("CODEX_HOME", home.join(".codex").into()),
        ("CODEX_INSTALL_DIR", bin.into()),
        ("PATH", std::env::join_paths(first).unwrap_or(path)),
        ("CODEX_EXEC_SERVER_URL", "none".into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;
    use vapor_test_support::{copy_executable, write_executable};

    const NOW: Secs = 1_000_000;
    /// The release that Codex's installer keeps up to date.
    const NEWEST: &str = ".codex/packages/standalone/auto-update-version";

    /// A home folder with a client in it, which writes down each of its updates.
    struct Place(tempfile::TempDir);

    impl Place {
        /// Antigravity's client as its installer leaves it.
        fn new(version: &str) -> Self {
            Self::with(&format!(
                "case $1 in
                 --version) echo {version} ;;
                 update) echo one >> updates; test ! -e offline ;;
                 *) exit 2 ;;
                 esac"
            ))
        }

        fn with(script: &str) -> Self {
            let place = Self(tempfile::tempdir().unwrap());
            fs::create_dir_all(place.path(".local/bin")).unwrap();
            write_executable(
                place.path(".local/bin/agy"),
                format!("#!/bin/sh\n{script}\n"),
                0o755,
            );
            place
        }

        /// Codex as its installer leaves it.
        fn codex() -> Self {
            let place = Self(tempfile::tempdir().unwrap());
            let bin = place.path(".codex/packages/standalone/releases/0.180.0-mac/bin");
            fs::create_dir_all(&bin).unwrap();
            fs::create_dir_all(place.path(".local/bin")).unwrap();
            let script = "#!/bin/sh
                test $1 = update || exit 2
                echo $CODEX_HOME $CODEX_INSTALL_DIR ${PATH%%:*} $CODEX_EXEC_SERVER_URL >> updates";
            write_executable(bin.join("codex"), script, 0o755);
            symlink(bin.join("codex"), place.path(".local/bin/codex")).unwrap();
            fs::write(place.path(NEWEST), "0.180.0-mac").unwrap();
            place
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.0.path().join(name)
        }

        /// Looks at each client, and returns how many updates have run so far.
        async fn look(&self, logins: &[AccountRecord], now: Secs) -> usize {
            for (client, _) in CLIENTS {
                look(client, self.0.path(), logins, now).await;
            }
            let updates = fs::read_to_string(self.path("updates")).unwrap_or_default();
            updates.lines().count()
        }

        fn last(&self) -> Option<Update> {
            Update::last(ProviderKind::Antigravity, self.0.path())
        }
    }

    fn login(provider: &str, readiness: &str, open: u32) -> AccountRecord {
        let login = json!({
            "id": format!("{provider}:a"), "label": "a", "provider": provider,
            "readiness": readiness, "active_sessions": open,
            "active_frontier_sessions": 0, "supports_images": true,
        });
        serde_json::from_value(login).unwrap()
    }

    fn ready() -> [AccountRecord; 1] {
        [login("antigravity", "ready", 0)]
    }

    #[tokio::test]
    async fn it_updates_at_most_every_six_hours_also_after_a_failure() {
        let place = Place::new("1.6.3");
        fs::write(place.path("offline"), "").unwrap();
        assert_eq!(place.look(&ready(), NOW).await, 1);
        assert_eq!(place.last().unwrap().worked, Some(false));

        fs::remove_file(place.path("offline")).unwrap();
        assert_eq!(place.look(&ready(), NOW + EVERY - 1).await, 1);
        assert_eq!(place.look(&ready(), NOW + EVERY).await, 2);
        let last = Update {
            began: NOW + EVERY,
            worked: Some(true),
        };
        assert_eq!(place.last(), Some(last));
        // Where nothing can be written down, it would run at every look.
        fs::remove_dir_all(place.path(".cache")).unwrap();
        fs::write(place.path(".cache"), "").unwrap();
        assert_eq!(place.look(&ready(), NOW + 9 * EVERY).await, 2);
    }

    #[tokio::test]
    async fn it_updates_only_for_a_login_and_only_the_installers_own_copy() {
        let place = Place::new("1.6.3");
        let out = [
            login("antigravity", "signed_out", 0),
            login("claude", "ready", 0),
        ];
        assert_eq!(place.look(&out, NOW).await, 0);

        let (agy, other) = (place.path(".local/bin/agy"), place.path("agy"));
        fs::rename(&agy, &other).unwrap();
        assert_eq!(place.look(&ready(), NOW).await, 0);
        symlink(&other, &agy).unwrap();
        assert_eq!(place.look(&ready(), NOW).await, 0);
        assert_eq!(place.last(), None, "nothing failed");
        fs::rename(&other, &agy).unwrap();
        assert_eq!(place.look(&ready(), NOW).await, 1);
    }

    #[tokio::test]
    async fn an_older_client_waits_until_no_session_of_it_is_open() {
        let open = [login("antigravity", "ready", 1)];
        for (version, updates) in [("1.6.1", 0), ("?", 0), ("1.6.2", 1)] {
            let place = Place::new(version);
            assert_eq!(place.look(&open, NOW).await, updates, "{version}");
            assert_eq!(place.look(&ready(), NOW).await, 1, "{version}");
        }
    }

    #[tokio::test]
    async fn codex_is_updated_beside_an_open_session_and_only_there() {
        let open = [login("codex", "ready", 1)];
        let place = Place::codex();
        assert_eq!(place.look(&ready(), NOW).await, 0, "nobody uses it");
        assert_eq!(place.look(&open, NOW).await, 1);
        assert_eq!(place.look(&open, NOW + EVERY - 1).await, 1);
        let (own, bin) = (place.path(".codex"), place.path(".local/bin"));
        let (own, bin) = (own.display(), bin.display());
        assert_eq!(
            fs::read_to_string(place.path("updates")).unwrap(),
            format!("{own} {bin} {bin} none\n"),
        );
    }

    /// A package manager would leave no program for a moment.
    #[tokio::test]
    async fn codex_from_elsewhere_or_at_a_chosen_release_stays_as_it_is() {
        let login = [login("codex", "ready", 0)];
        let place = Place::codex();
        for chosen in [Some("0.179.0-mac"), None] {
            match chosen {
                Some(release) => fs::write(place.path(NEWEST), release).unwrap(),
                None => fs::remove_file(place.path(NEWEST)).unwrap(),
            }
            assert_eq!(place.look(&login, NOW).await, 0, "{chosen:?}");
        }
        fs::write(place.path(NEWEST), "0.180.0-mac").unwrap();
        let program = place.path(".local/bin/codex");
        copy_executable(&program, place.path("codex"));
        fs::remove_file(&program).unwrap();
        symlink(place.path("codex"), &program).unwrap();
        assert_eq!(place.look(&login, NOW).await, 0);
        assert_eq!(Update::last(ProviderKind::Codex, place.0.path()), None);
    }

    /// The clock moves only while this thread is free. So this also shows that an update holds
    /// up nothing else.
    #[tokio::test(start_paused = true)]
    async fn an_update_that_hangs_is_ended_and_counts_as_failed() {
        let place = Place::with("exec sleep 600");
        place.look(&ready(), NOW).await;
        assert_eq!(place.last().unwrap().worked, Some(false));
    }
}
