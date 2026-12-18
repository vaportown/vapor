// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ordered references for a shared conversation panel. Resolving content
//! always requires the corresponding application's own access check.
pub mod design;

use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "conversation-panel-v1";

/// A 1 MiB transcript can double when JSON escapes quotes, line endings
/// and backslashes. Reserve room for the title, subject and timestamps.
pub const NOTE_SAVE_BYTES: usize = 2 * 1024 * 1024 + 4096;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Session,
    Mission,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Forum,
    Browser,
    Music,
    Links,
    Notes,
    Files,
    Custom,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub host_id: String,
    pub kind: Kind,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub app: App,
    #[serde(default = "pinned")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// A session can publish only in the task's own project. Reuse the same
/// request_id and input after a lost acknowledgement. A pin is a separate edit.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub subject: Subject,
    pub request_id: String,
    pub project: String,
    pub title: Option<String>,
    pub thread_id: Option<String>,
    pub body_md: String,
}

/// Acknowledges a publication from a specific wrapper without disclosing
/// its session identifier in the response or in a synchronized post.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationReceipt {
    pub subject: Subject,
    pub request_id: String,
    pub provider: crate::ProviderKind,
    pub session_created_at_secs: u64,
    pub post: crate::ForumPost,
}

impl Publication {
    pub const MAX_BYTES: usize = 16 * 1024;

    pub fn valid(&self) -> bool {
        use crate::selection_effects::{identity_text, request_id};
        self.subject.kind == Kind::Session
            && self.subject.valid()
            && request_id(&self.request_id)
            && identity_text(&self.project, 256)
            && self.project.trim() == self.project
            && !self.body_md.trim().is_empty()
            && self.body_md.len() <= Self::MAX_BYTES
            && !self.body_md.contains('\0')
            && match (&self.title, &self.thread_id) {
                (Some(title), None) => identity_text(title, 256) && title.trim() == title,
                (None, Some(id)) => crate::valid_forum_post_id(id),
                _ => false,
            }
    }
}

fn pinned() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Panel {
    #[serde(flatten)]
    pub subject: Subject,
    pub revision: u64,
    pub tabs: Vec<Tab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
}

fn reference(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}
impl Subject {
    pub fn valid(&self) -> bool {
        reference(&self.host_id) && reference(&self.id)
    }
}
impl Tab {
    pub fn valid_id(id: &str) -> bool {
        reference(id) && id.len() <= 128 && !id.contains(':')
    }

    pub fn valid(&self) -> bool {
        Self::valid_id(&self.id)
            && !self.title.is_empty()
            && self.title == self.title.trim()
            && self.title.chars().count() <= 64
            && !self.title.chars().any(|c| {
                c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            && self.target.as_deref().is_none_or(reference)
    }
}
impl Panel {
    pub fn initial(subject: Subject) -> Self {
        let tabs = match subject.kind {
            Kind::Session => vec![Tab {
                id: "forum".into(),
                app: App::Forum,
                title: "Forum".into(),
                pinned: true,
                target: None,
            }],
            Kind::Mission => vec![],
        };
        Self {
            subject,
            revision: 0,
            tabs,
            focus: None,
        }
    }
    pub fn valid(&self) -> bool {
        self.subject.valid()
            && self.revision < i64::MAX as u64
            && self.tabs.len() <= 32
            && self
                .tabs
                .iter()
                .enumerate()
                .all(|(i, t)| t.valid() && !self.tabs[..i].iter().any(|other| other.id == t.id))
            && self
                .focus
                .as_ref()
                .is_none_or(|id| self.tabs.iter().any(|tab| &tab.id == id))
    }
}

#[test]
// spec[verify field.agent.tabs+2]
fn references_are_ordered_and_never_resolve_from_a_url() {
    let mut p = Panel::initial(Subject {
        host_id: "local".into(),
        kind: Kind::Session,
        id: "session-1".into(),
    });
    let encoded = serde_json::to_value(&p).unwrap();
    assert_eq!(encoded["kind"], "session");
    assert_eq!(serde_json::from_value::<Panel>(encoded).unwrap(), p);
    p.focus = Some("forum".into());
    assert!(p.valid());
    p.tabs.push(p.tabs[0].clone());
    assert!(!p.valid());
    p.tabs[1].id = "paper".into();
    p.tabs[1].app = App::Links;
    p.tabs[1].target = Some("https://example.org".into());
    assert!(!p.valid());
    p.tabs[1].target = Some("article-17".into());
    assert!(p.valid());
    p.tabs.remove(0);
    assert!(!p.valid());
    p.focus = None;
    assert!(p.valid());
}
