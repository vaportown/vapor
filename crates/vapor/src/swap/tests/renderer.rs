// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session looks the same on every login, and no login loses its fullscreen to Vapor.

use super::super::renderer::{CLASSIC, FULLSCREEN, patience};
use super::*;

/// Claude Code 2.1.357 while it starts: its note, and its answer to a hangup. On a busy Mac that
/// takes a while, which a test gives in seconds.
const STARTS: &str = r#"#!/bin/sh
note="$CLAUDE_CONFIG_DIR/starting"
[ -n "$CLAUDE_CODE_NO_FLICKER$CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN" ] || : > "$note"
trap 'sleep "${ENDS_AFTER:-0}"; rm -f "$note"; exit 0' HUP
: > "$CLAUDE_CONFIG_DIR/ready"
while :; do sleep 0.02; done
"#;

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn starts(dir: &Path, env: &[(&str, &str)]) -> LivePty {
    let program = dir.join("claude");
    write_script(&program, STARTS);
    let _ = fs::remove_file(dir.join("ready"));
    let folder = ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap());
    let env = env.iter().chain([&folder]);
    let mut spec = SpawnSpec {
        program: program.to_string_lossy().into_owned(),
        argv: Vec::new(),
        env: env.map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        cwd: dir.to_string_lossy().into_owned(),
        initial_prompt_via_queue: false,
    };
    let login = claude_account("claude:a", dir, AccountReadiness::Ready);
    let size = TermSize { rows: 24, cols: 80 };
    let program = SessionProgram::prepare(&login, &mut spec).unwrap();
    let pty = LivePty::spawn(&spec, program, login, size, Default::default()).unwrap();
    eventually("the client starts", || dir.join("ready").exists());
    pty
}

#[test]
fn a_client_that_ends_while_it_starts_takes_its_note_back() {
    let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let notes = dirs.each_ref().map(|dir| dir.path().join("starting"));
    let clients = dirs
        .each_ref()
        .map(|dir| starts(dir.path(), &[("ENDS_AFTER", "0.5")]));
    assert!(notes.iter().all(|note| note.exists()));
    // The session's own client, once the next one is there, and a login that the move passes over.
    let [own, mut passed_over] = clients;
    own.end();
    passed_over.kill_and_reap();
    assert!(!notes[1].exists(), "the client was killed");
    eventually("the old client was killed", || !notes[0].exists());
}

#[test]
fn only_a_client_that_has_just_started_gets_more_time_to_end() {
    let grace = Duration::from_secs(2);
    let started = Instant::now();
    let gets = |provider, age| {
        let now = started + Duration::from_secs(age);
        patience(provider, started, now, grace) - now
    };
    assert_eq!(
        gets(ProviderKind::Claude, 1),
        Duration::from_secs(11),
        "the note goes after ten seconds"
    );
    assert_eq!(gets(ProviderKind::Claude, 60), grace);
    assert_eq!(gets(ProviderKind::Codex, 1), grace);
}

/// The next login can have another renderer in its settings, or none after failed starts.
#[test]
fn the_next_client_draws_as_the_last_one_did() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_account("claude:b", dir.path(), AccountReadiness::Ready);
    let codex = codex_account("codex:c", "C", dir.path(), false);
    for (screen, told) in [("\x1b[?1049h", FULLSCREEN), ("", CLASSIC)] {
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy());
        config.primer = false;
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let gets = |login: &AccountRecord, first| -> Vec<String> {
            let env = runner.build_spawn_spec(login, first).unwrap().env;
            let names = env.into_iter().filter(|(_, value)| value == "1");
            let ours = names.filter(|(name, _)| [FULLSCREEN, CLASSIC].contains(&&**name));
            ours.map(|(name, _)| name).collect()
        };
        assert!(gets(&claude, true).is_empty(), "the login decides at first");
        let mut active = starts(dir.path(), &[]);
        active.modes.feed(screen.as_bytes());
        runner.note_the_screen(&active);
        active.kill_and_reap();
        assert_eq!(gets(&claude, false), [told]);
        // The way back from another client leads to the same picture.
        assert!(gets(&codex, false).is_empty());
        active.provider = ProviderKind::Codex;
        runner.note_the_screen(&active);
        assert_eq!(gets(&claude, false), [told]);
        // Such a client leaves no note behind, however it ends.
        let _ = fs::remove_file(dir.path().join("starting"));
        starts(dir.path(), &[(told, "1")]).kill_and_reap();
        assert!(!dir.path().join("starting").exists());
    }
}
