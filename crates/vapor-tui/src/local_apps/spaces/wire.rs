// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde::Deserialize;
use serde_json::Value;
use vapor_app_core::local_apps::{AppsRequest, execute};

pub type SpaceTransport = fn(SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String>;

#[derive(Clone, Copy)]
pub enum SpaceRequest<'a> {
    Index,
    Detail { space: &'a str, reader: &'a str },
    Post(&'a [u8]),
}

pub(super) fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => hex(b),
        })
}

fn hex(b: u8) -> bool {
    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
}

pub(super) fn code(value: &str) -> bool {
    value.len() == 36
        && value
            .strip_prefix("vps_")
            .is_some_and(|s| s.bytes().all(hex))
}

impl SpaceRequest<'_> {
    pub fn valid_headers(self) -> bool {
        match self {
            Self::Detail { space, reader } => uuid(space) && code(reader),
            _ => true,
        }
    }
}

#[derive(Clone, Deserialize)]
pub(super) struct Index {
    pub code: String,
    pub spaces: Vec<Summary>,
    pub invites: Vec<Invite>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Summary {
    pub id: String,
    pub name: String,
    pub archived: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Invite {
    pub id: String,
    pub space_id: String,
    pub name: String,
    pub code: Option<String>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Member {
    pub id: String,
    pub label: String,
    pub role: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Post {
    pub id: String,
    pub author: String,
    pub author_label: String,
    pub revision: u64,
    pub title: String,
    pub note: String,
    pub url: String,
    pub date: String,
    pub tag: String,
}

impl Post {
    pub fn fields(&self) -> AppValues {
        AppValues {
            title: self.title.clone(),
            note: self.note.clone(),
            url: self.url.clone(),
            date: self.date.clone(),
            tag: self.tag.clone(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Offer {
    pub author_label: String,
    pub package: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Detail {
    pub id: String,
    pub name: String,
    pub archived: bool,
    pub role: String,
    pub me: String,
    pub generation: String,
    pub audience: u64,
    pub now_ms: u64,
    pub members: Vec<Member>,
    pub invites: Vec<Invite>,
    pub items: Vec<Post>,
    pub offers: Vec<Offer>,
    pub transfer_to: Option<String>,
}

impl Detail {
    pub fn key(&self) -> (String, String) {
        (self.id.clone(), self.generation.clone())
    }
    pub fn owner(&self) -> bool {
        self.role == "owner"
    }
}

#[derive(Clone)]
pub(super) struct Review {
    pub title: String,
    pub lines: Vec<String>,
    pub command: Value,
    pub sign: Option<String>,
    pub uncertain: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    ok: bool,
    space_id: String,
}

pub(crate) enum Job {
    Index,
    Load(String, Option<String>),
    Offer(String),
    Open(String),
    Send,
}

const UNAVAILABLE: &str = "This space or post is unavailable.";
const UNKNOWN: &str =
    "No confirmation. Press y to retry the same change, or check Spaces before trying again.";
const INVALID: &str = "Check your entries and try again.";

impl Job {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Send => "Sending your change…",
            Self::Offer(_) | Self::Open(_) => "Preparing preview…",
            _ => "Loading Spaces…",
        }
    }

    pub fn run(self, page: &mut AppsPage) -> Result<(), String> {
        let transport = page.transport.ok_or(UNAVAILABLE)?;
        match self {
            Self::Index | Self::Load(..) => {
                let result = page.spaces.read(transport, self, &page.library);
                if result.is_err() {
                    // Drop the old snapshot even if the read failed because the
                    // device signed out, changed accounts, or went offline.
                    *page.spaces = Spaces::default();
                }
                result
            }
            Self::Open(file) => {
                page.review(Some(file), None)?;
                *page.spaces = Spaces::default();
                Ok(())
            }
            Self::Offer(app) => {
                let reply = execute(
                    &page.directory,
                    AppsRequest {
                        revision: page.revision,
                        command: Command::PreviewShare {
                            app: app.clone(),
                            selection: None,
                        },
                    },
                )?;
                let r = reply.review.ok_or(INVALID)?;
                let definition =
                    serde_json::to_string_pretty(&r.definition).map_err(|_| INVALID)?;
                page.spaces.confirm(
                    "Share this app design",
                    serde_json::json!({"action":"offer"}),
                    vec![
                        "Members can reuse the signed design. Your items stay on this device."
                            .into(),
                        format!("Publisher  {}", r.publisher),
                        format!("Design hash  {}", r.digest),
                        definition,
                    ],
                )?;
                page.spaces.review.as_mut().ok_or(INVALID)?.sign = Some(app);
                Ok(())
            }
            Self::Send => {
                // Sign only on confirmation. The store compares the exact design
                // and library revision with the preview before releasing bytes.
                if let Some(app) = page.spaces.review.as_ref().and_then(|r| r.sign.clone()) {
                    let mut reply = execute(
                        &page.directory,
                        AppsRequest {
                            revision: page.revision,
                            command: Command::Share {
                                app,
                                selection: None,
                            },
                        },
                    )?;
                    let package = reply.file.take().ok_or(INVALID)?;
                    page.adopt(reply, false);
                    let review = page.spaces.review.as_mut().ok_or(INVALID)?;
                    review.command["package"] = Value::String(package);
                    review.sign = None;
                }
                let next = page.spaces.send(transport)?;
                if next.run(page).is_err() {
                    page.notice = Some(Err("Change saved. Press r to reconnect to Spaces.".into()));
                } else {
                    page.notice = Some(Ok("Change saved.".into()));
                }
                Ok(())
            }
        }
    }
}

fn error(status: u16) -> &'static str {
    match status {
        400 => INVALID,
        401 => "Run vapor login on this device to use Spaces.",
        403 | 404 => UNAVAILABLE,
        409 => "The space or post changed. Refresh and review it again.",
        429 => "Spaces reached a limit. Try again later.",
        _ => "Could not load Spaces. Press r to try again.",
    }
}

impl Spaces {
    fn read(
        &mut self,
        transport: SpaceTransport,
        job: Job,
        library: &[LocalApp],
    ) -> Result<(), String> {
        let selected = self
            .rows(library)
            .into_iter()
            .nth(self.cursor)
            .map(|row| row.action);
        let req = match &job {
            Job::Load(id, _) => SpaceRequest::Detail {
                space: id,
                reader: &self.index.as_ref().ok_or(UNAVAILABLE)?.code,
            },
            _ => SpaceRequest::Index,
        };
        if !req.valid_headers() {
            return Err(UNAVAILABLE.into());
        }
        let (status, raw) = transport(req)?;
        if status != 200 {
            return Err(error(status).into());
        }
        if let Job::Load(space, post) = job {
            let d: Detail = serde_json::from_slice(&raw).map_err(|_| UNAVAILABLE)?;
            if d.id != space
                || !uuid(&d.generation)
                || d.members.len() > 16
                || d.items.len() > 128
                || d.offers.len() > 8
                || d.invites.len() > 16
                || !d.members.iter().any(|m| m.id == d.me)
                || d.items.iter().any(|p| !uuid(&p.id))
            {
                return Err(UNAVAILABLE.into());
            }
            let same = self.detail.as_ref().is_some_and(|old| old.key() == d.key());
            if let Some(id) = post {
                if !d.items.iter().any(|i| i.id == id) {
                    return Err(UNAVAILABLE.into());
                }
                self.go(Panel::Post(id));
            } else if !same
                || !matches!(self.panel, Panel::Post(ref id) if d.items.iter().any(|i|i.id==*id))
            {
                self.go(Panel::Feed);
            }
            self.detail = Some(d);
        } else {
            let index: Index = serde_json::from_slice(&raw).map_err(|_| UNAVAILABLE)?;
            if !code(&index.code)
                || index.spaces.len() > 16
                || index.spaces.iter().any(|s| !uuid(&s.id))
            {
                return Err(UNAVAILABLE.into());
            }
            if self.index.as_ref().is_some_and(|i| i.code != index.code) {
                self.favorites.clear();
                self.views.clear();
            }
            self.detail = None;
            self.index = Some(index);
            self.go(Panel::Home);
        }
        self.fetched = Some(Instant::now());
        self.cursor = self
            .rows(library)
            .iter()
            .position(|row| Some(&row.action) == selected.as_ref())
            .unwrap_or(0);
        Ok(())
    }

    // spec[impl shared-space.post.preview]
    fn send(&mut self, transport: SpaceTransport) -> Result<Job, String> {
        let review = self.review.as_mut().ok_or(INVALID)?;
        let bytes = serde_json::to_vec(&review.command).map_err(|_| INVALID)?;
        let home = matches!(
            review.command["action"].as_str(),
            Some("decline" | "leave" | "archive")
        );
        let Ok((status, raw)) = transport(SpaceRequest::Post(&bytes)) else {
            review.uncertain = true;
            return Err(UNKNOWN.into());
        };
        match status {
            400 | 429 => return Err(error(status).into()),
            409 => {
                // A new audience always needs a new review and request ID. A
                // draft may return only to its original, reauthorized member.
                let old = std::mem::take(self);
                if let (Some(d), Some(editor)) = (old.detail, old.editor)
                    && matches!(editor.action, Action::Add | Action::Edit | Action::Copy(..))
                {
                    let item = match old.panel {
                        Panel::Post(id) => Some(id),
                        _ => None,
                    };
                    let mut fresh = Self {
                        index: old.index,
                        views: old.views,
                        favorites: old.favorites,
                        ..Self::default()
                    };
                    if fresh
                        .read(transport, Job::Load(d.id.clone(), item), &[])
                        .is_ok()
                        && fresh.detail.as_ref().is_some_and(|next| {
                            !next.archived && next.key() == d.key() && next.me == d.me
                        })
                        && (editor.action != Action::Edit
                            || fresh.post().is_some_and(|p| p.author == d.me))
                    {
                        fresh.editor = Some(editor);
                        *self = fresh;
                        return Err("The space or post changed. Review your draft again.".into());
                    }
                }
                return Err(error(status).into());
            }
            401 | 403 | 404 => {
                *self = Self::default();
                return Err(error(status).into());
            }
            _ => {}
        }
        let Ok(receipt) = serde_json::from_slice::<Receipt>(&raw) else {
            review.uncertain = true;
            return Err(UNKNOWN.into());
        };
        if status != 200
            || !receipt.ok
            || !uuid(&receipt.space_id)
            || review.command["spaceId"]
                .as_str()
                .is_some_and(|id| id != receipt.space_id)
        {
            review.uncertain = true;
            return Err(UNKNOWN.into());
        }
        self.go(Panel::Home);
        self.detail = None;
        Ok(if home {
            Job::Index
        } else {
            Job::Load(receipt.space_id, None)
        })
    }
}
