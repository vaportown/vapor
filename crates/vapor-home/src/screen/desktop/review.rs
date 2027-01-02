// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A preview is a snapshot of a specific eligible prompt or question.
//! Neither a label nor an index supplied by the host is an operation.
use super::super::detail::Message;
use super::{Draft, Screen, State, Which};
use serde::{Deserialize, Serialize};
use vapor_core::presentation::{Control, HOLD_MS, Paragraph, held, read_to};
use vapor_proto::home::{Choice, LoginState, Need, Reply, Target};
use vapor_proto::session_input::Timing;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Prompt,
    Question,
    Reply,
    Steer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Offer {
    Launch {
        choice: Choice,
        title: String,
        release: Option<String>,
        logins: Vec<(String, String)>,
        prompt: String,
    },
    Answer(Box<Need>),
    Message(Box<Message>),
}

impl Offer {
    fn kind(&self) -> Kind {
        match self {
            Offer::Launch { .. } => Kind::Prompt,
            Offer::Answer(_) => Kind::Question,
            Offer::Message(message) if message.timing == Timing::Steer => Kind::Steer,
            Offer::Message(_) => Kind::Reply,
        }
    }

    fn options(&self) -> Vec<String> {
        if let Offer::Answer(need) = self
            && let Reply::One { answers } = &need.reply
        {
            return answers.iter().map(|a| a.label.clone()).collect();
        }
        Vec::new()
    }
}

/// The host measures the fully visible interval of the laid-out text in
/// logical points. A different wrapping width starts another reading.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Viewport {
    pub width: u32,
    pub height: u32,
    pub top: u32,
    pub bottom: u32,
}

pub(super) struct Review {
    offer: Offer,
    key: String,
    picked: Option<usize>,
    displayed: Option<u64>,
    area: Option<Viewport>,
    prefix: u32,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Panel {
    pub(super) key: String,
    pub(super) options: Vec<String>,
    pub(super) picked: Option<usize>,
    pub(super) ready: bool,
    pub(super) through: u32,
    pub(super) complete: bool,
    pub(super) confirm: &'static str,
}

impl Screen {
    fn desktop_offer(&self, kind: Kind, draft: &Draft) -> Option<Offer> {
        if !self.connected()
            || self.missed
            || !self.can_switch()
            || !draft.editable
            || self.asked.values().any(|a| {
                !matches!(
                    a.request,
                    vapor_proto::home::HomeRequest::FindClosed { .. }
                        | vapor_proto::home::HomeRequest::Input {
                            action: vapor_proto::home::SessionInput::Read { .. }
                        }
                )
            })
        {
            return None;
        }
        let home = &self.home;
        match kind {
            Kind::Reply | Kind::Steer => {
                let message = self.desktop_message(kind == Kind::Steer)?;
                Some(Offer::Message(Box::new(message)))
            }
            _ if draft.reply.is_some() => None,
            Kind::Prompt => {
                let part = &self.parts[Which::Prompt as usize];
                let choice = part.desktop_start(home, &self.cx(Which::Prompt))?;
                let Target::Model(family) = choice.target else {
                    return None;
                };
                let model = home
                    .models
                    .iter()
                    .flat_map(|row| &row.models)
                    .find(|m| m.family == family)?;
                let order = model.order_for(choice.effort, choice.ultra);
                let mut logins = Vec::new();
                for id in order {
                    if choice.login.as_ref().is_some_and(|selected| selected != id) {
                        continue;
                    }
                    let login = home
                        .usage
                        .logins
                        .iter()
                        .find(|l| l.client == family.client() && l.id == *id)?;
                    if login.state != LoginState::Ready || login.name.is_empty() {
                        return None;
                    }
                    logins.push((id.clone(), login.name.clone()));
                }
                if logins.is_empty() {
                    return None;
                }
                Some(Offer::Launch {
                    choice,
                    logins,
                    title: draft.model.clone(),
                    release: model.release.clone(),
                    prompt: draft.text.trim_end().trim_start_matches('\n').into(),
                })
            }
            Kind::Question => {
                let need = self.parts[Which::Queue as usize]
                    .desktop_question(home, &self.cx(Which::Queue))?;
                Some(Offer::Answer(Box::new(need.clone())))
            }
        }
    }

    pub(super) fn eligible(&self, kind: Kind, draft: &Draft) -> bool {
        self.desktop_offer(kind, draft).is_some()
    }
}

impl Review {
    fn still_current(&self, screen: &Screen) -> bool {
        screen
            .desktop_offer(self.offer.kind(), &screen.desktop_draft())
            .as_ref()
            == Some(&self.offer)
    }

    fn seen(&self, ms: u64) -> u32 {
        let (Some(area), Some(since)) = (self.area, self.displayed) else {
            return 0;
        };
        read_to(self.prefix, area.top, area.bottom, area.height, since, ms).unwrap_or(0)
    }

    fn complete(&self, ms: u64) -> bool {
        self.area.is_some_and(|area| self.seen(ms) == area.height)
    }

    fn show(&mut self, area: Option<Viewport>, ms: u64) {
        if self.area == area {
            return;
        }
        let Some(next) = area.filter(|v| v.width > 0 && v.top < v.bottom && v.bottom <= v.height)
        else {
            self.unshow();
            return;
        };
        self.prefix = if self
            .area
            .is_some_and(|old| old.width == next.width && old.height == next.height)
        {
            self.seen(ms)
        } else {
            0
        };
        self.displayed = Some(ms);
        self.area = Some(next);
    }

    fn ready(&self, ms: u64) -> bool {
        self.complete(ms)
            && self.displayed.is_some_and(|since| held(since, ms))
            && (self.offer.kind() != Kind::Question || self.picked.is_some())
    }

    pub(super) fn wake(&self, ms: u64) -> Option<u64> {
        self.displayed
            .map(|start| start.saturating_add(HOLD_MS))
            .filter(|at| *at > ms)
    }

    pub(super) fn matches(&self, key: &str) -> bool {
        self.key == key
    }

    pub(super) fn unshow(&mut self) {
        self.displayed = None;
        self.area = None;
        self.prefix = 0;
    }

    pub(super) fn panel(&self, ms: u64, body: &mut Vec<Paragraph>) -> Panel {
        body.clear();
        let mut line = |role, text: String| {
            if !text.is_empty() {
                body.push(Paragraph { role, text, gap: 7 });
            }
        };
        let options = self.offer.options();
        let confirm = match &self.offer {
            Offer::Launch {
                title,
                release,
                choice,
                logins,
                prompt,
            } => {
                line(0, "Review new session".into());
                line(2, title.clone());
                if let Some(name) = release {
                    line(4, name.clone());
                }
                line(4, choice.folder.clone().unwrap_or_default());
                let names = logins
                    .iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                line(
                    1,
                    format!("Included in subscription · Login order · {names}"),
                );
                line(3, "Prompt".into());
                line(1, prompt.clone());
                "Start session"
            }
            Offer::Message(message) => {
                let (heading, explanation, confirm) = match message.timing {
                    Timing::Reply => (
                        "Review reply",
                        "Send this message to the session.",
                        "Send reply",
                    ),
                    Timing::Queue => (
                        "Review queued reply",
                        "The session will receive this after the current turn.",
                        "Queue reply",
                    ),
                    Timing::Steer => (
                        "Review steering",
                        "This changes the current turn. The session can act on it immediately.",
                        "Steer this turn",
                    ),
                };
                line(0, heading.into());
                line(2, message.title.clone());
                line(3, message.client.into());
                line(4, message.folder.clone());
                line(1, explanation.into());
                line(1, message.body.clone());
                confirm
            }
            Offer::Answer(need) => {
                line(0, "Review question".into());
                line(2, need.from.clone());
                line(1, crate::queue::display_text(need).into());
                if let Some(detail) = &need.detail {
                    line(1, detail.clone());
                }
                for (n, option) in options.iter().enumerate() {
                    line(1, format!("{}. {option}", n + 1));
                }
                if let Some(n) = self.picked {
                    line(2, format!("Your answer · {}", options[n]));
                }
                "Send answer"
            }
        };
        Panel {
            key: self.key.clone(),
            options,
            picked: self.picked,
            ready: self.ready(ms),
            through: self.seen(ms),
            complete: self.complete(ms),
            confirm,
        }
    }
}

impl State {
    pub(super) fn review_offer(
        &mut self,
        screen: &Screen,
        frame: u64,
        revision: u64,
        kind: Kind,
    ) -> Result<(), &'static str> {
        if self.review.is_some() || self.revision != revision {
            return Err("stale");
        }
        let view = self.check_frame(screen, frame)?;
        let offer = screen.desktop_offer(kind, &view.draft).ok_or("terminal")?;
        self.review = Some(Review {
            offer,
            key: crate::prompt::new_key(),
            picked: None,
            displayed: None,
            area: None,
            prefix: 0,
        });
        Ok(())
    }

    pub(super) fn expire(&mut self, screen: &Screen) {
        if self
            .review
            .as_ref()
            .is_some_and(|review| !self.current(screen) || !review.still_current(screen))
        {
            self.review = None;
            self.error = Some("changed");
            self.changed = true;
        }
    }

    fn matching_review(
        &mut self,
        screen: &Screen,
        frame: u64,
        key: &str,
    ) -> Result<&mut Review, &'static str> {
        if !self.current(screen) || frame != self.frame {
            return Err("stale");
        }
        self.review
            .as_mut()
            .filter(|r| r.key == key && r.still_current(screen))
            .ok_or("changed")
    }

    pub(super) fn exposed(
        &mut self,
        screen: &Screen,
        frame: u64,
        key: &str,
        area: Option<Viewport>,
    ) -> Result<(), &'static str> {
        self.matching_review(screen, frame, key)?
            .show(area, screen.ms);
        Ok(())
    }

    pub(super) fn choose(
        &mut self,
        screen: &Screen,
        frame: u64,
        key: &str,
        index: usize,
    ) -> Result<(), &'static str> {
        let review = self.matching_review(screen, frame, key)?;
        if index >= review.offer.options().len() {
            return Err("answer");
        }
        if review.picked != Some(index) {
            review.picked = Some(index);
            review.unshow();
        }
        Ok(())
    }

    pub(super) fn confirm(
        &mut self,
        screen: &mut Screen,
        frame: u64,
        key: &str,
    ) -> Result<(), &'static str> {
        let access = self.available(screen);
        if !access.accepts(Control::Confirm, frame, self.frame) {
            return Err("not_ready");
        }
        self.check_frame(screen, frame)?;
        let review = self.matching_review(screen, frame, key)?;
        if !review.ready(screen.ms) {
            return Err("not_ready");
        }
        let review = self.review.take().ok_or("stale")?;
        let (part, did) = match review.offer {
            Offer::Message(message) => {
                let shown = review.displayed.ok_or("not_ready")?;
                if !screen.desktop_send(&message, shown) {
                    return Err("changed");
                }
                screen.stale = true;
                // Stay with the original draft and its delivery receipt.
                // The session reader reconciles any lost reply.
                return Ok(());
            }
            Offer::Launch { choice, .. } => {
                let part = Which::Prompt;
                let cx = screen.cx(part);
                (
                    part,
                    screen.parts[part as usize].desktop_launch(&screen.home, &cx, &choice),
                )
            }
            Offer::Answer(need) => {
                let part = Which::Queue;
                let cx = screen.cx(part);
                let index = review.picked.ok_or("answer")?;
                (
                    part,
                    screen.parts[part as usize].desktop_answer(&screen.home, &cx, &need, index),
                )
            }
        };
        let did = did.ok_or("changed")?;
        // Consume the offer before any effect escapes. Hand the existing Home
        // its own Ask and let that same instance show pending, failure or reply.
        screen.leave_surface();
        self.requested = false;
        self.acknowledged = false;
        screen.done(part, did);
        Ok(())
    }

    pub(super) fn has_permission(&self, ms: u64) -> bool {
        self.review.as_ref().is_some_and(|r| r.ready(ms))
    }
}
