// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only checkouts already trusted on this computer can be offered by the prompt.

use super::{No, models};
use crate::state::DaemonState;
use std::path::{Path, PathBuf};
use vapor_proto::ProviderKind;
use vapor_proto::home::{ProjectMatch, Refusal};
use vapor_providers::folder_trust;

// [approvals.judge] Never turn an inferred destination into a new trust decision.
pub(super) fn list(state: &DaemonState) -> Vec<ProjectMatch> {
    let Some(logins) = models::try_logins(state, DaemonState::now_secs()) else {
        return Vec::new();
    };
    let home = state.effective_home_dir();
    let folders = |provider| {
        logins
            .iter()
            .filter(move |a| a.provider == provider)
            .filter_map(|a| a.config_dir.as_ref().map(PathBuf::from))
            .collect::<Vec<_>>()
    };
    let roots = folder_trust::approved_roots(
        &home,
        &folders(ProviderKind::Claude),
        &folders(ProviderKind::Codex),
    );
    let Ok(home) = home.canonicalize() else {
        return Vec::new();
    };
    if roots.len() > 4096 {
        return Vec::new();
    }
    roots
        .into_iter()
        .filter_map(|folder| {
            let root = Path::new(&folder);
            let relative = root.strip_prefix(&home).ok()?;
            if relative.as_os_str().is_empty()
                || relative
                    .iter()
                    .any(|p| p.to_str().is_none_or(|s| s.starts_with('.')))
                || folder.len() > 4096
                || folder.chars().any(char::is_control)
            {
                return None;
            }
            let identity = vapor_os::paths::checkout_identity(root)?;
            Some(ProjectMatch { folder, identity })
        })
        .collect()
}

pub(super) fn changed() -> No {
    No::new(
        Refusal::Changed,
        "The project changed or lost trust. Choose a folder to start this draft.",
    )
}

pub(super) async fn valid(state: &DaemonState, project: ProjectMatch) -> bool {
    let state = state.clone();
    crate::blocking::run(move || list(&state).contains(&project))
        .await
        .unwrap_or(false)
}

// Independent of subscription probes. Warm the first screen on startup,
// then avoid rereading settings while every screen is closed.
pub(crate) async fn keep(state: DaemonState) {
    let mut previous = None;
    loop {
        let reader = state.clone();
        let (projects, catalog) = crate::blocking::run(move || {
            let defaults = reader
                .clients_home()
                .map(|home| vapor_providers::defaults::read(&home));
            (
                list(&reader),
                Some((super::connections::catalog(&reader), defaults)),
            )
        })
        .await
        .unwrap_or_default();
        {
            let mut offered = state.home_signal().projects.lock().unwrap();
            // Another terminal can edit the connections without contacting this daemon.
            if *offered != projects || previous != catalog {
                *offered = projects;
                previous = catalog;
                super::touch(&state);
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        let signal = state.home_signal();
        let opened = signal.screen_opened.notified();
        if !signal.looks.any() {
            opened.await;
        }
    }
}
