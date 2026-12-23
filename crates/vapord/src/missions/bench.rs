// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What tests of missions share.

use vapor_proto::{ProviderKind, TaskRecord, TaskState};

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
