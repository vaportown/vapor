// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What tests of missions share.

use vapor_proto::{ProviderKind, TaskRecord, TaskState};

/// Set up a small local repository without polling for each command to finish.
pub(crate) fn git(at: &std::path::Path, args: &[&str]) -> String {
    let mut git = std::process::Command::new("git");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        git.env_remove(name);
    }
    let out = git
        .current_dir(at)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "maintenance.auto=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

/// The record of a session of Claude Code that works.
pub(crate) fn task(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        prompt: String::new(),
        title: id.into(),
        provider: ProviderKind::Claude,
        cwd: "/work/app".into(),
        project: "app".into(),
        rex_session: String::new(),
        rex_window: None,
        rex_block: None,
        account_id: None,
        session_id: None,
        pid: None,
        state: TaskState::Working,
        headline: String::new(),
        created_at_secs: 0,
        updated_at_secs: 0,
        host_id: None,
        tier: None,
        model: None,
        attention: None,
        origin: Default::default(),
        facets: Default::default(),
    }
}
