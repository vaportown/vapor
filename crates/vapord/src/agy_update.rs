// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keeps Antigravity's client up to date, because a new model may need a new client.
//!
//! Vapor switches the client's own updater off in every session. So the daemon runs
//! `agy update` in the background, and nothing waits for it.

use crate::home::models::logins;
use crate::state::DaemonState;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use vapor_os::process::{kill_group, own_group};
use vapor_proto::home::Secs;
use vapor_proto::{AccountReadiness, AccountRecord, ProviderKind};
use vapor_providers::agy_update::{Update, program};
use vapor_telemetry::fsutil::write_private_atomic;
use vapor_update::version::Version;

/// How often to look whether an update is due.
const LOOK: Duration = Duration::from_secs(10 * 60);
/// The least time between two updates, also after one that failed.
const EVERY: Secs = 6 * 3_600;
/// The client has 300 MB, and the connection may be slow.
const PATIENCE: Duration = Duration::from_secs(30 * 60);
/// A busy computer starts such a large program slowly.
const VERSION: Duration = Duration::from_secs(30);
/// The first release whose update leaves the old program in place while a session runs it.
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
        let now = DaemonState::now_secs();
        look(&state.effective_home_dir(), &logins(&state, now), now).await;
    }
}

/// Updates the client if that is due and disturbs no session. `logins` are this computer's.
async fn look(home: &Path, logins: &[AccountRecord], now: Secs) {
    let ours = |login: &&AccountRecord| login.provider == ProviderKind::Antigravity;
    let signed_in = logins.iter().filter(ours).any(|login| {
        matches!(
            login.readiness,
            AccountReadiness::Ready | AccountReadiness::Limited { .. }
        )
    });
    let recent = |last: Update| now.checked_sub(last.began).is_some_and(|age| age < EVERY);
    if !signed_in || Update::last(home).is_some_and(recent) {
        return;
    }
    let Some(program) = program(home) else {
        return;
    };
    let client = |word: &str| {
        let mut command = std::process::Command::new(&program);
        command.arg(word).current_dir(home).env("HOME", home);
        command.stdin(Stdio::null()).stderr(Stdio::null());
        // It finishes also when the daemon ends. Half an update could leave no client at all.
        own_group(&mut command);
        Command::from(command)
    };
    if logins.iter().filter(ours).any(|l| l.active_sessions > 0) {
        let said = timeout(VERSION, client("--version").kill_on_drop(true).output()).await;
        let said = said.ok().and_then(Result::ok);
        let version = said.and_then(|s| Version::parse(&String::from_utf8_lossy(&s.stdout)));
        if version.is_none_or(|version| version < KEEPS_OLD) {
            return;
        }
    }
    let note = |worked| {
        let update = Update { began: now, worked };
        let bytes = serde_json::to_vec(&update).unwrap_or_default();
        write_private_atomic(&Update::file(home), &bytes)
    };
    // Without this note, every look would begin another one.
    if note(None).is_err() {
        return;
    }
    let worked = match client("update").stdout(Stdio::null()).spawn() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use vapor_test_support::write_executable;

    const NOW: Secs = 1_000_000;

    /// A home folder with a client in it, which writes down each of its updates.
    struct Place(tempfile::TempDir);

    impl Place {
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

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.0.path().join(name)
        }

        /// Looks, and returns how many updates have run so far.
        async fn look(&self, logins: &[AccountRecord], now: Secs) -> usize {
            look(self.0.path(), logins, now).await;
            let updates = fs::read_to_string(self.path("updates")).unwrap_or_default();
            updates.lines().count()
        }

        fn last(&self) -> Option<Update> {
            Update::last(self.0.path())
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
        std::os::unix::fs::symlink(&other, &agy).unwrap();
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

    /// The clock moves only while this thread is free. So this also shows that an update holds
    /// up nothing else.
    #[tokio::test(start_paused = true)]
    async fn an_update_that_hangs_is_ended_and_counts_as_failed() {
        let place = Place::with("exec sleep 600");
        place.look(&ready(), NOW).await;
        assert_eq!(place.last().unwrap().worked, Some(false));
    }
}
