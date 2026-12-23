// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the old terminal draws from: its session list, documents, workflow links, local
//! apps, and its connection to the daemon. It goes when that terminal goes.

pub mod icons;
pub mod local_apps;
pub mod markdown;
#[cfg(feature = "native-session")]
pub mod network_session;
pub mod pool_projection;
pub mod presenter;
mod project_labels;
pub mod sessions_table;
pub mod workflow_preview;

pub use presenter::{
    InputMode, KeyIntent, KeyStroke, PresentedSessionRow, PresentedSessionSection, SessionBrowser,
    SessionBucket, SessionPresentation, WorkspaceTab, resolve_key_intent,
};
