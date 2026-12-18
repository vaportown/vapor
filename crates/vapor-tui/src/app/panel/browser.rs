// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A pin is a reference, never a grant. Inspect only a local session that
//! still owns the tab. Bind every action to the page the person just saw.

mod view;

pub(super) const EXPAND: &str = "e Expand tab here";

use super::{App, Kind, Panel, SessionSource, Subject, Tab};
use crate::graphics::KittyImage;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tiny_skia::Pixmap;
use vapor_proto::{TaskOrigin, TaskRecord, TaskState};

pub(crate) use view::Target;
pub(super) use view::View;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
}

impl Link {
    fn matches(&self, row: &TaskRecord) -> bool {
        let valid =
            |s: &str| (1..=256).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic());
        (self.session_id.is_some() || self.task_id.is_some())
            && self
                .session_id
                .as_ref()
                .is_none_or(|id| valid(id) && row.session_id.as_ref().is_some_and(|s| s.0 == *id))
            && self
                .task_id
                .as_ref()
                .is_none_or(|id| valid(id) && *id == row.id)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    tab_id: String,
    document_id: String,
    link: Link,
    origin: String,
    profile: String,
    request_id: Option<String>,
    request_kind: Option<String>,
    can_pick: bool,
    can_preview: bool,
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn web_origin(origin: &str) -> bool {
    let Some(host) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    if host.is_empty() || origin.len() > 320 {
        return false;
    }
    let address = if let Some(ipv6) = host.strip_prefix('[') {
        let Some((ip, port)) = ipv6.split_once(']') else {
            return false;
        };
        return ip.parse::<std::net::Ipv6Addr>().is_ok()
            && (port.is_empty() || port.strip_prefix(':').is_some_and(port_number));
    } else if let Some((name, port)) = host.split_once(':') {
        if !port_number(port) {
            return false;
        }
        name
    } else {
        host
    };
    address.bytes().any(|c| c.is_ascii_alphanumeric())
        && address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn port_number(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|n| n != 0)
}

impl Page {
    fn same_document(&self, other: &Self) -> bool {
        self.tab_id == other.tab_id
            && self.document_id == other.document_id
            && self.origin == other.origin
            && self.profile == other.profile
            && self.link == other.link
            && self.request_id == other.request_id
            && self.request_kind == other.request_kind
    }

    fn valid(&self) -> bool {
        uuid(&self.document_id)
            && (1..=128).contains(&self.profile.len())
            && self.profile.bytes().all(|b| (32..=126).contains(&b))
            && (web_origin(&self.origin)
                || (matches!(self.origin.as_str(), "Private tab" | "about:blank")
                    && !self.can_preview
                    && !self.can_pick))
            && match (&self.request_id, self.request_kind.as_deref()) {
                (None, None) => true,
                (Some(s), Some("pick" | "handoff")) => {
                    !self.can_pick
                        && !self.can_preview
                        && s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                }
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Inspect,
    Validate,
    Focus,
    Point,
}

const LIFETIME: Duration = Duration::from_secs(30);
const MAX_GAP: Duration = Duration::from_secs(5);

// Monotonic clocks do not count sleep on every platform. A delayed action
// must also fail if wall time advanced during sleep or moved backwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    tick: Instant,
    wall: SystemTime,
}

impl Stamp {
    fn now() -> Self {
        Self {
            tick: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn within(self, now: Instant, limit: Duration) -> bool {
        now.saturating_duration_since(self.tick) < limit
            && self.wall.elapsed().is_ok_and(|elapsed| elapsed < limit)
    }
}

#[cfg(test)]
#[test]
fn browser_actions_expire_across_suspension_and_clock_changes() {
    let now = Stamp::now();
    assert!(now.within(now.tick, MAX_GAP));
    assert!(!now.within(now.tick + MAX_GAP, MAX_GAP));
    assert!(
        !Stamp {
            wall: now.wall - MAX_GAP,
            ..now
        }
        .within(now.tick, MAX_GAP)
    );
    assert!(
        !Stamp {
            wall: now.wall + LIFETIME,
            ..now
        }
        .within(now.tick, LIFETIME)
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    subject: Subject,
    source: SessionSource,
    pid: u32,
    origin: TaskOrigin,
    revision: u64,
    pin: Tab,
    action: Action,
    issued: Option<Stamp>,
    seen: Option<Page>,
    graphics: bool,
}

fn live(row: &TaskRecord) -> bool {
    !matches!(row.state, TaskState::Exited | TaskState::Failed)
        && row.pid.is_some_and(|pid| pid != 0)
        && row.session_id.as_ref().is_some_and(|s| !s.0.is_empty())
}

#[derive(Deserialize)]
struct Reply<T> {
    ok: bool,
    error: Option<String>,
    data: Option<T>,
}

fn payload<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if bytes.len() > 768 * 1024 {
        return None;
    }
    let reply: Reply<T> = serde_json::from_slice(bytes).ok()?;
    (reply.ok && reply.error.is_none()).then_some(reply.data)?
}

pub struct Answer {
    page: Page,
    pixels: Option<Arc<Picture>>,
    action: Action,
}

#[derive(Debug)]
struct Picture {
    raster: Pixmap,
    kitty: Option<KittyImage>,
}

impl Query {
    fn start(panel: &Panel, pin: &Tab, row: &TaskRecord, graphics: bool) -> Option<Self> {
        let id = pin.target.as_ref()?.strip_prefix("tab_")?;
        if !live(row)
            || pin.app != App::Browser
            || !pin.pinned
            || panel.subject.kind != Kind::Session
            || row.id != panel.subject.id
            || !(1..=60).contains(&id.len())
            || !id.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self {
            subject: panel.subject.clone(),
            source: SessionSource::capture(row),
            pid: row.pid?,
            origin: row.origin,
            revision: panel.revision,
            pin: pin.clone(),
            action: Action::Inspect,
            issued: None,
            seen: None,
            graphics,
        })
    }

    pub fn subject(&self) -> &Subject {
        &self.subject
    }

    pub fn still_pinned(&self, panel: &Panel) -> bool {
        panel.valid()
            && panel.subject == self.subject
            && panel.revision == self.revision
            && panel.tabs.contains(&self.pin)
    }

    fn owns(&self, rows: &[TaskRecord], link: Option<&Link>) -> bool {
        let local = |row: &&TaskRecord| {
            live(row)
                && row
                    .host_id
                    .as_ref()
                    .is_some_and(|h| h.0 == self.subject.host_id)
        };
        let mut matches = rows
            .iter()
            .filter(local)
            .filter(|row| link.map_or_else(|| row.id == self.subject.id, |link| link.matches(row)));
        matches.next().is_some_and(|row| {
            self.source.matches(row) && row.pid == Some(self.pid) && row.origin == self.origin
        }) && matches.next().is_none()
    }

    /// Check the current daemon rows and the unique Browser tab again before
    /// acting. The opaque document ID also changes on same-origin navigation.
    pub fn resolve(&self, rows: &[TaskRecord], bytes: &[u8]) -> Option<Page> {
        let pages: Vec<Page> = payload(bytes)?;
        let mut matches = pages
            .into_iter()
            .filter(|p| Some(&p.tab_id) == self.pin.target.as_ref());
        let page = matches.next()?;
        (matches.next().is_none()
            && page.valid()
            && self.owns(rows, None)
            && self.owns(rows, Some(&page.link))
            && self
                .seen
                .as_ref()
                .is_none_or(|seen| seen.same_document(&page)))
        .then_some(page)
    }

    pub fn timely(&self) -> bool {
        let limit = match self.action {
            Action::Focus | Action::Point => MAX_GAP,
            Action::Inspect | Action::Validate => LIFETIME,
        };
        self.issued.is_some_and(|t| t.within(Instant::now(), limit))
    }

    pub fn command(&self, page: &Page) -> Option<Vec<u8>> {
        if !self.timely()
            || self.pin.target.as_ref() != Some(&page.tab_id)
            || !page.valid()
            || self
                .seen
                .as_ref()
                .is_some_and(|old| !old.same_document(page))
        {
            return None;
        }
        let action = match self.action {
            Action::Inspect if page.can_preview => "preview",
            Action::Focus if self.seen.as_ref() == Some(page) => "focus",
            Action::Point if page.can_pick && self.seen.as_ref() == Some(page) => "point",
            _ => return None,
        };
        let mut data = serde_json::json!({
            "link":page.link, "tabId":page.tab_id, "documentId":page.document_id, "action":action
        });
        if let Some(id) = &page.request_id {
            data["requestId"] = id.clone().into();
        }
        serde_json::to_vec(&serde_json::json!({"sessionTabAction":data})).ok()
    }

    // A successful point request makes the Browser busy while the person
    // chooses an element. During that interval preview and pick are disabled.
    pub fn unchanged(&self, page: &Page, latest: &Page) -> bool {
        page == latest
            || (self.action == Action::Point
                && page.same_document(latest)
                && !latest.can_preview
                && !latest.can_pick)
    }

    pub fn finish(&self, mut page: Page, bytes: Option<&[u8]>) -> Option<Answer> {
        if !self.timely() {
            return None;
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ResultPage {
            tab: Page,
            preview: Option<String>,
            selection_id: Option<String>,
        }
        let mut pixels = None;
        if let Some(bytes) = bytes {
            let result: ResultPage = payload(bytes)?;
            if !self.unchanged(&page, &result.tab) || self.command(&page).is_none() {
                return None;
            }
            page = result.tab;
            match self.action {
                Action::Inspect => {
                    if let Some(encoded) = result.preview {
                        if encoded.len() > (256 * 1024_usize).div_ceil(3) * 4 {
                            return None;
                        }
                        let image = STANDARD.decode(encoded).ok()?;
                        if image.len() > 256 * 1024 {
                            return None;
                        }
                        let raster = super::super::original::browser_picture(&image)?;
                        let kitty = if self.graphics {
                            KittyImage::new(255, &raster)
                        } else {
                            None
                        };
                        pixels = Some(Arc::new(Picture { raster, kitty }));
                    }
                }
                Action::Point if !result.selection_id.is_some_and(|id| uuid(&id)) => return None,
                _ => {}
            }
        } else {
            match self.action {
                Action::Inspect if !page.can_preview => {}
                Action::Validate if self.seen.as_ref() == Some(&page) => {}
                _ => return None,
            }
        }
        Some(Answer {
            page,
            pixels,
            action: self.action,
        })
    }
}
