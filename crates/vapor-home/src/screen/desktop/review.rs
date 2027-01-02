// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A preview is a snapshot of a specific eligible prompt or question.
//! Neither a label nor an index supplied by the host is an operation.
use super::super::detail::{Message, Resolution};
use super::address::Address;
use super::reopen::Reopen;
use super::{Draft, Screen, State, Which};
use crate::settings::{Defaults, Preference};
use crate::usage::{Recovery, RecoveryKey};
use crate::view::{Did, Then};
use crate::{
    cursor::Field,
    queue::{desktop_form, desktop_given},
};
use serde::{Deserialize, Serialize};
use vapor_core::browser::Browser;
use vapor_core::presentation::{
    AnswerAction, AnswerStage, AnswerState, Control, HOLD_MS, Paragraph, held, read_to,
};
use vapor_proto::home::{Choice, Given, LoginState, Need, NeedKind, Reply, Target};
use vapor_proto::session_input::Timing;
use vapor_proto::settings::Setting;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Prompt,
    Question,
    Permission,
    Reply,
    Steer,
    Resolve,
    #[serde(skip)]
    Address,
    #[serde(skip)]
    Reopen,
    // Only a frame-bound link can supply a setting.
    #[serde(skip)]
    Defaults,
    #[serde(skip)]
    Preference(Setting),
    #[serde(skip)]
    Recovery(RecoveryKey),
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
    Resolve(Box<Resolution>),
    Address(Box<Address>),
    Reopen(Box<Reopen>),
    Defaults(Box<Defaults>, Option<(&'static str, &'static str)>),
    Preference(Box<Preference>),
    Recovery(Box<Recovery>),
}

impl Offer {
    fn kind(&self) -> Kind {
        match self {
            Offer::Launch { .. } => Kind::Prompt,
            Offer::Recovery(recovery) => Kind::Recovery(recovery.key),
            Offer::Defaults(..) => Kind::Defaults,
            Offer::Preference(preference) => Kind::Preference(preference.key),
            Offer::Answer(need) if need.kind == NeedKind::Permission => Kind::Permission,
            Offer::Answer(_) => Kind::Question,
            Offer::Resolve(_) => Kind::Resolve,
            Offer::Address(_) => Kind::Address,
            Offer::Reopen(_) => Kind::Reopen,
            Offer::Message(message) if message.timing == Timing::Steer => Kind::Steer,
            Offer::Message(_) => Kind::Reply,
        }
    }

    fn options(&self) -> Vec<String> {
        if let Offer::Defaults(list, _) = self {
            return list.options();
        }
        if let Offer::Answer(need) = self
            && let Reply::One { answers } | Reply::Several { answers } = &need.reply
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
    reader_epoch: u64,
    key: String,
    answer: AnswerState,
    given: Option<Given>,
    displayed: Option<u64>,
    area: Option<Viewport>,
    prefix: u32,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct AnswerLink {
    pub(super) paragraph: usize,
    pub(super) choice: usize,
    pub(super) label: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Panel {
    pub(super) key: String,
    pub(super) options: Vec<String>,
    pub(super) permission: bool,
    pub(super) resolution: bool,
    /// Index of the verbatim URL. Copying it is entirely local.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) address: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) subject: Option<String>,
    pub(super) defaults: bool,
    pub(super) saving: bool,
    /// Only selection changes can be activated from the question text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) choices: Vec<AnswerLink>,
    pub(super) picked: Option<usize>,
    pub(super) selected: Vec<usize>,
    pub(super) multiple: bool,
    pub(super) writing: bool,
    pub(super) written: bool,
    pub(super) ready: bool,
    pub(super) through: u32,
    pub(super) complete: bool,
    pub(super) confirm: &'static str,
}

impl Screen {
    pub(super) fn recovery_menu(&self, draft: &Draft) -> Option<crate::usage::RecoveryMenu<'_>> {
        self.check_review(draft)?;
        if draft.reply.is_some() {
            return None;
        }
        self.parts[Which::Usage as usize].desktop_recovery_menu(&self.home, self.now)
    }

    pub(super) fn preference(&self, key: Setting, draft: &Draft) -> Option<Box<Preference>> {
        match self.desktop_offer(Kind::Preference(key), draft)? {
            Offer::Preference(offer) => Some(offer),
            _ => None,
        }
    }

    /// First run can use the same full-height reader as a question. Only
    /// an unconfirmed list on the active Setup screen can enter this path.
    fn initial_defaults(&self) -> Option<Offer> {
        if self.focus != Which::Setup
            || self.open.is_some_and(|w| w != Which::Setup)
            || self.first_run()
            || !self.connected()
            || self.missed
            || !self.ready_for_window()
            || self.desktop_composer().is_some()
        {
            return None;
        }
        let snapshot = self.parts[Which::Setup as usize].desktop_defaults(&self.home)?;
        if !snapshot.saving && self.writing_to_home() {
            return None;
        }
        let problem = self
            .desktop_delivery
            .as_ref()
            .and_then(|ticket| ticket.defaults_problem());
        Some(Offer::Defaults(Box::new(snapshot), problem))
    }

    fn writing_to_home(&self) -> bool {
        self.asked.values().any(|a| {
            !matches!(
                a.request,
                vapor_proto::home::HomeRequest::FindClosed { .. }
                    | vapor_proto::home::HomeRequest::Input {
                        action: vapor_proto::home::SessionInput::Read { .. }
                    }
            )
        })
    }

    pub(super) fn check_review(&self, draft: &Draft) -> Option<()> {
        (self.connected()
            && !self.missed
            && self.can_switch()
            && draft.editable
            && !self.writing_to_home())
        .then_some(())
    }

    fn desktop_offer(&self, kind: Kind, draft: &Draft) -> Option<Offer> {
        if !matches!(kind, Kind::Resolve | Kind::Defaults) {
            self.check_review(draft)?;
        }
        let home = &self.home;
        match kind {
            Kind::Address | Kind::Reopen => None, // Only a displayed reader action has a destination.
            Kind::Defaults => self.initial_defaults(),
            Kind::Resolve => self
                .desktop_resolution()
                .map(|r| Offer::Resolve(Box::new(r))),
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
            Kind::Recovery(key) => {
                let offer = self.parts[Which::Usage as usize]
                    .desktop_recovery_menu(home, self.now)?
                    .offer(key)?;
                Some(Offer::Recovery(Box::new(offer)))
            }
            Kind::Preference(key) => {
                let offer = self.parts[Which::Usage as usize].desktop_preference(home, key)?;
                Some(Offer::Preference(Box::new(offer)))
            }
            Kind::Question | Kind::Permission => {
                let need = self.parts[Which::Queue as usize]
                    .desktop_question(home, &self.cx(Which::Queue))?;
                // An older host, or an old button, cannot open a permission
                // through the ordinary question route.
                if (kind == Kind::Permission) != (need.kind == NeedKind::Permission) {
                    return None;
                }
                Some(Offer::Answer(Box::new(need.clone())))
            }
        }
    }

    pub(super) fn eligible(&self, kind: Kind, draft: &Draft) -> bool {
        self.desktop_offer(kind, draft).is_some()
    }
}

impl Review {
    pub(super) fn defaults(&self) -> bool {
        matches!(self.offer, Offer::Defaults(..))
    }

    pub(super) fn saving(&self) -> bool {
        matches!(&self.offer, Offer::Defaults(d, _) if d.saving)
    }

    // Validate against the current document before the panel hides its
    // actions. A stored message can outlive a filter match or a worker.
    pub(super) fn has_source(
        &self,
        doc: &super::reader::Document,
        selected: Option<&vapor_proto::home::Session>,
    ) -> bool {
        match &self.offer {
            Offer::Address(item) => doc.links.iter().any(|link| {
                matches!(
                    &link.to, super::reader::Target::Address(target) if target == item
                )
            }),
            Offer::Reopen(item) => selected == Some(&item.session),
            _ => true,
        }
    }

    pub(super) fn still_current(&self, screen: &Screen) -> bool {
        // A gap and a replacement snapshot can arrive between two frames.
        // The old confirmation cannot authorize a restored reader.
        if let Offer::Reopen(item) = &self.offer {
            return self.reader_epoch == screen.desktop_reader_epoch && item.current(screen);
        }
        if let Offer::Address(item) = &self.offer {
            return self.reader_epoch == screen.desktop_reader_epoch && item.current(screen);
        }
        if screen
            .desktop_offer(self.offer.kind(), &screen.desktop_draft())
            .as_ref()
            != Some(&self.offer)
        {
            return false;
        }
        let Offer::Answer(need) = &self.offer else {
            return true;
        };
        (!desktop_form(need).is_some_and(|form| form.multiple)
            || screen.parts[Which::Queue as usize].desktop_selected(need)
                == Some(self.answer.selected))
            && self.given == desktop_given(need, self.answer, self.words(screen))
    }

    fn words<'a>(&self, screen: &'a Screen) -> &'a str {
        let Offer::Answer(need) = &self.offer else {
            return "";
        };
        screen.parts[Which::Queue as usize]
            .desktop_words(need)
            .map_or("", Field::text)
    }

    pub(super) fn resume_answer(&self, screen: &mut Screen) -> bool {
        let Offer::Answer(need) = &self.offer else {
            return false;
        };
        let cx = screen.cx(Which::Queue);
        screen.parts[Which::Queue as usize].resume_answer(&screen.home, &cx, need, self.answer);
        true
    }

    pub(super) fn writing(&self) -> bool {
        self.answer.stage == AnswerStage::Write
    }

    pub(super) fn answer_draft(&self, screen: &Screen) -> Option<Draft> {
        let Offer::Answer(need) = &self.offer else {
            return None;
        };
        if !self.writing() {
            return None;
        }
        let field = screen.parts[Which::Queue as usize].desktop_words(need);
        Some(Draft {
            answer: Some(self.key.clone()),
            text: field.map_or("", Field::text).to_owned(),
            anchor: field.map_or(0, Field::anchor),
            caret: field.map_or(0, Field::at),
            model: format!("Answer to {}", need.from),
            editable: true,
            ..Draft::default()
        })
    }

    pub(super) fn write(
        &self,
        screen: &mut Screen,
        edit: &mut dyn FnMut(&mut Field) -> bool,
    ) -> bool {
        let Offer::Answer(need) = &self.offer else {
            return false;
        };
        let cx = screen.cx(Which::Queue);
        self.writing()
            && self.still_current(screen)
            && screen.parts[Which::Queue as usize].desktop_write(&screen.home, &cx, need, edit)
    }

    fn change(&mut self, screen: &Screen, action: AnswerAction) -> Result<(), &'static str> {
        let Offer::Answer(need) = &self.offer else {
            return Err("answer");
        };
        let form = desktop_form(need).ok_or("changed")?;
        let words = self.words(screen);
        let step = form
            .advance(self.answer, !words.trim().is_empty(), false, action)
            .ok_or("answer")?;
        if self.answer == step {
            return Ok(());
        }
        self.given = desktop_given(need, step, words);
        self.answer = step;
        self.unshow();
        Ok(())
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
        if self.writing() || self.area == area {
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
        if self.saving() {
            return false;
        }
        let read = self.complete(ms) && self.displayed.is_some_and(|since| held(since, ms));
        let Offer::Answer(need) = &self.offer else {
            return read;
        };
        let written = matches!(self.given, Some(Given::Text(_)));
        self.given.is_some()
            && desktop_form(need)
                .and_then(|f| f.advance(self.answer, written, read, AnswerAction::Show))
                .is_some_and(|a| a.ready)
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

    pub(super) fn panel(&self, screen: &Screen, body: &mut Vec<Paragraph>) -> Panel {
        let ms = screen.ms;
        let browser = screen.browser_for(&self.key);
        let mut address = None;
        body.clear();
        let mut line = |role, text: String| {
            if !text.is_empty() {
                body.push(Paragraph::plain(role, text, 7));
            }
            body.len()
        };
        let options = self.offer.options();
        let mut choices = Vec::new();
        let selected: Vec<usize> = (0..16)
            .filter(|i| self.answer.selected & (1 << i) != 0)
            .collect();
        let multiple =
            matches!(&self.offer, Offer::Answer(n) if matches!(n.reply, Reply::Several { .. }));
        let permission = self.offer.kind() == Kind::Permission;
        let confirm = match &self.offer {
            Offer::Reopen(item) => {
                let s = &item.session;
                line(0, "Review reopening".into());
                line(1, s.title.clone());
                line(3, format!("{} · Session {}", s.client.name(), s.id));
                line(4, s.folder.clone());
                if s.cut_off {
                    line(1, "Rex closed during work or a request. Check the last message before continuing.".into());
                }
                if s.uses_current_settings {
                    line(1, "No settings were saved for this session. It will use your current settings.".into());
                }
                line(1, "Vapor will ask Rex to open the saved conversation. If there is no conversation to resume, Home can put the original request in an empty prompt.".into());
                line(
                    1,
                    "Reopening won’t send the original request or replace a draft.".into(),
                );
                "Open in Rex"
            }
            Offer::Address(item) => {
                line(0, "Review link".into());
                address = Some(line(4, item.url.as_str().to_owned()) - 1);
                let note = match browser {
                    Browser::Ready
                        if item
                            .url
                            .as_str()
                            .get(..7)
                            .is_some_and(|s| s.eq_ignore_ascii_case("http://")) =>
                    {
                        "This link uses HTTP. Check the full address before opening it in your browser."
                    }
                    Browser::Ready => "Check the full address before opening it in your browser.",
                    Browser::Opening(_) => "Waiting for your browser…",
                    Browser::Opened => "Opened in your browser.",
                    Browser::Failed => "Couldn’t open the browser. You can still copy the link.",
                };
                line(1, note.into());
                match browser {
                    Browser::Ready => "Open in browser",
                    Browser::Opening(_) => "Opening…",
                    Browser::Opened => "Opened",
                    Browser::Failed => "Couldn’t open",
                }
            }
            Offer::Defaults(list, problem) => {
                line(0, "Vapor defaults".into());
                if let Some((title, detail)) = *problem {
                    line(2, title.into());
                    line(1, detail.into());
                }
                line(
                    1,
                    if list.saving {
                        "Waiting for Home to confirm your choices.".into()
                    } else {
                        "Choose how Vapor starts sessions and what it may do automatically. Choose Later to return to the prompt without saving.".into()
                    },
                );
                list.describe(|role, text, action| {
                    let end = line(role, text);
                    if let Some(choice) = action {
                        choices.push(AnswerLink {
                            paragraph: end - 1,
                            choice,
                            label: options[choice].clone(),
                        });
                    }
                });
                line(3, "Preview build caches in a Git checkout".into());
                line(4, "vapor shepherd reclaim --dry-run".into());
                if list.saving {
                    "Saving…"
                } else {
                    "Save defaults"
                }
            }
            Offer::Recovery(offer) => {
                line(0, "Review login action".into());
                line(2, offer.subject.clone());
                line(1, offer.description.into());
                line(4, "Your prompt and launch choices stay here.".into());
                offer.action
            }
            Offer::Preference(offer) => {
                line(0, "Review setting".into());
                line(2, offer.key.label().into());
                let (before, after, action) = if offer.item.on {
                    ("On", "Off", "Turn off")
                } else {
                    ("Off", "On", "Turn on")
                };
                line(3, format!("Current · {before}"));
                line(3, format!("After saving · {after}"));
                for detail in &offer.explanation {
                    line(1, detail.clone());
                }
                line(
                    4,
                    "This change takes effect immediately, including in open sessions.".into(),
                );
                action
            }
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
            Offer::Resolve(receipt) => {
                let (title, consequence, confirm) = if receipt.withdraw {
                    (
                        "Withdraw queued reply?",
                        "Vapor will ask to remove this reply from the queue. If the session has already taken it, the reply may still go through. After a confirmed withdrawal you can edit the draft again.",
                        "Withdraw reply",
                    )
                } else {
                    (
                        "Start a new reply?",
                        "The session may already have received this reply. Check its conversation first. Starting over clears this local copy and stops tracking its delivery. It won’t cancel or resend the original.",
                        "Start empty",
                    )
                };
                line(0, title.into());
                line(2, receipt.title.clone());
                if !receipt.folder.is_empty() {
                    line(4, receipt.folder.clone());
                }
                line(1, consequence.into());
                line(2, "Your reply".into());
                line(1, receipt.body.clone());
                confirm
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
                line(
                    0,
                    if permission {
                        "Review permission"
                    } else if self.writing() {
                        "Write an answer"
                    } else {
                        "Review question"
                    }
                    .into(),
                );
                line(2, need.from.clone());
                if permission {
                    if need.care {
                        line(
                            2,
                            "High-risk permission. Check the effect before you decide.".into(),
                        );
                    }
                    if need.unchecked {
                        line(
                            2,
                            "An agent wrote this request. Vapor could not verify what it allows."
                                .into(),
                        );
                    }
                    line(3, "Full request".into());
                    line(4, need.text.clone());
                } else {
                    line(1, crate::queue::display_text(need).into());
                }
                if let Some(detail) = &need.detail {
                    line(1, detail.clone());
                }
                if permission {
                    line(
                        2,
                        "Select a decision, then review it before sending.".into(),
                    );
                } else if multiple {
                    line(3, "Choose one or more answers".into());
                }
                let form = desktop_form(need);
                for (n, option) in options.iter().enumerate() {
                    let checked = selected.contains(&n);
                    let check = if checked { "✓ " } else { "" };
                    let number = n + 1;
                    // The number makes the paragraph nonempty even with a blank label.
                    let end = line(1, format!("{check}{number}. {option}"));
                    if permission
                        && let Reply::One { answers } = &need.reply
                        && let Some(scope) = &answers[n].covers
                    {
                        line(3, "Applies to".into());
                        line(4, scope.clone());
                    }
                    if self.writing() || (!multiple && checked) {
                        continue;
                    }
                    let label = if form.as_ref().is_some_and(|f| f.writable && f.choices == n) {
                        if matches!(self.given, Some(Given::Text(_))) {
                            "Edit answer…".into()
                        } else {
                            "Write…".into()
                        }
                    } else if checked {
                        format!("Remove {number}")
                    } else if multiple {
                        format!("Select {number}")
                    } else {
                        format!("Choose {number}")
                    };
                    choices.push(AnswerLink {
                        paragraph: end - 1,
                        choice: n,
                        label,
                    });
                }
                match &self.given {
                    Some(Given::Text(text)) => {
                        line(2, "Your answer".into());
                        line(1, text.clone());
                    }
                    Some(_) => {
                        for i in &selected {
                            if permission && let Reply::One { answers } = &need.reply {
                                line(2, format!("Your decision · {}", options[*i]));
                                if let Some(scope) = &answers[*i].covers {
                                    line(2, "This choice applies to future requests for".into());
                                    line(4, scope.clone());
                                }
                            } else {
                                line(2, format!("Your answer · {}", options[*i]));
                            }
                        }
                    }
                    _ => (),
                }
                if permission {
                    "Send decision"
                } else if self.writing() {
                    "Review answer…"
                } else {
                    "Send answer"
                }
            }
        };
        Panel {
            key: self.key.clone(),
            permission,
            resolution: self.offer.kind() == Kind::Resolve,
            address,
            subject: match &self.offer {
                Offer::Reopen(_)
                | Offer::Address(_)
                | Offer::Recovery(_)
                | Offer::Preference(_) => body.first().map(|line| line.text.clone()),
                _ => None,
            },
            defaults: self.defaults(),
            saving: self.saving(),
            options,
            choices,
            picked: if multiple {
                None
            } else {
                selected.first().copied()
            },
            selected,
            multiple,
            writing: self.writing(),
            written: matches!(self.given, Some(Given::Text(_))),
            ready: browser == Browser::Ready && self.ready(ms),
            through: self.seen(ms),
            complete: self.complete(ms),
            confirm,
        }
    }
}

impl State {
    pub(super) fn accepts_defaults(&self, screen: &Screen) -> bool {
        self.setup && self.receipts && screen.starting() && screen.initial_defaults().is_some()
    }

    /// Nothing is saved by entering this review. A fresh service notice
    /// or a local change replaces the key and the entire visibility proof.
    pub(super) fn sync_defaults(&mut self, screen: &Screen) {
        if !self.requested
            || !self.setup
            || !self.receipts
            || self.review.as_ref().is_some_and(|r| !r.defaults())
        {
            return;
        }
        let current = if screen.starting() {
            screen.initial_defaults()
        } else {
            None
        };
        let Some(offer) = current else {
            self.review = None;
            return;
        };
        // A changed result is part of the disclosure. A previous reading
        // cannot authorize a retry even when all settings stayed the same.
        if self
            .review
            .as_ref()
            .is_some_and(|review| review.offer == offer)
        {
            return;
        }
        self.review = Some(Review {
            offer,
            reader_epoch: screen.desktop_reader_epoch,
            key: crate::prompt::new_key(),
            answer: AnswerState::default(),
            given: None,
            displayed: None,
            area: None,
            prefix: 0,
        });
    }

    pub(super) fn review_reopen(
        &mut self,
        screen: &Screen,
        item: Box<Reopen>,
    ) -> Result<(), &'static str> {
        if self.review.is_some() || !self.receipts || !item.current(screen) {
            return Err("stale");
        }
        self.start_review(screen, Offer::Reopen(item))
    }

    pub(super) fn review_address(
        &mut self,
        screen: &Screen,
        address: Box<Address>,
    ) -> Result<(), &'static str> {
        if self.review.is_some() || !address.current(screen) {
            return Err("stale");
        }
        self.start_review(screen, Offer::Address(address))
    }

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
        if kind == Kind::Resolve && !view.conversation.pending.as_ref().is_some_and(|r| r.check) {
            return Err("busy");
        }
        let offer = screen.desktop_offer(kind, &view.draft).ok_or("terminal")?;
        self.start_review(screen, offer)
    }

    fn start_review(&mut self, screen: &Screen, offer: Offer) -> Result<(), &'static str> {
        let kind = offer.kind();
        let mut answer = AnswerState::default();
        let mut given = None;
        if let Offer::Answer(need) = &offer {
            answer.selected = screen.parts[Which::Queue as usize]
                .desktop_selected(need)
                .ok_or("answer")?;
            let form = desktop_form(need).ok_or("answer")?;
            if kind == Kind::Permission && answer.selected != 0 {
                return Err("changed");
            }
            if form.choices == 0 {
                answer.stage = AnswerStage::Write;
            }
            answer = form
                .advance(answer, false, false, AnswerAction::Show)
                .ok_or("answer")?;
            given = desktop_given(need, answer, "");
        }
        self.review = Some(Review {
            offer,
            reader_epoch: screen.desktop_reader_epoch,
            key: crate::prompt::new_key(),
            answer,
            given,
            displayed: None,
            area: None,
            prefix: 0,
        });
        Ok(())
    }

    pub(super) fn expire(&mut self, screen: &Screen) {
        if self.review.as_ref().is_some_and(|review| {
            // A setup review can be the first frame. current() requires
            // an existing view for input, so it cannot decide whether to
            // create that view. Still recheck the entire settings snapshot.
            let first = self.requested && self.view.is_none() && review.defaults();
            let hidden = !self.visible
                && self.requested
                && self.view.is_some()
                && (review.writing() || review.defaults());
            !(first || hidden || self.current(screen)) || !review.still_current(screen)
        }) {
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
        screen: &mut Screen,
        frame: u64,
        key: &str,
        index: usize,
    ) -> Result<(), &'static str> {
        let review = self.matching_review(screen, frame, key)?;
        if let Offer::Defaults(list, _) = &review.offer {
            let part = Which::Setup;
            let did = screen.parts[part as usize]
                .desktop_configure(&screen.home, list, Some(index))
                .ok_or("changed")?;
            screen.done(part, did);
            return Ok(());
        }
        let Offer::Answer(need) = &review.offer else {
            return Err("answer");
        };
        let form = desktop_form(need).ok_or("answer")?;
        let op = if index == form.choices && form.writable {
            AnswerAction::Write
        } else {
            AnswerAction::Select(index)
        };
        review.change(screen, op)?;
        // The checks belong to the same versioned draft as the words.
        // A review may disappear before there is a terminal handoff.
        if form.multiple
            && let Offer::Answer(need) = &review.offer
        {
            screen.parts[Which::Queue as usize].desktop_ticks(need, review.answer.selected);
        }
        Ok(())
    }

    pub(super) fn preview_answer(
        &mut self,
        screen: &Screen,
        frame: u64,
        key: &str,
    ) -> Result<(), &'static str> {
        self.matching_review(screen, frame, key)?
            .change(screen, AnswerAction::Preview)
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
        let current = self.check_frame(screen, frame)?;
        if current
            .review
            .as_ref()
            .is_some_and(|r| r.resolution && !r.ready)
        {
            return Err("not_ready");
        }
        let review = self.matching_review(screen, frame, key)?;
        if !review.ready(screen.ms) {
            return Err("not_ready");
        }
        if let Offer::Address(address) = &review.offer {
            // Leave the address available for Copy and display the OS
            // result in this same review. A second activation is refused.
            return address.open(screen, key);
        }
        let review = self.review.take().ok_or("stale")?;
        let (part, did) = match review.offer {
            Offer::Address(_) => unreachable!(),
            Offer::Reopen(item) => {
                if !self.receipts || !item.current(screen) {
                    return Err("stale");
                }
                let did = crate::sessions::open(&screen.home, &item.session.id);
                if !matches!(
                    &did,
                    Did::And(Then::Ask(vapor_proto::home::HomeRequest::Open { .. }))
                ) {
                    return Err("changed");
                }
                (Which::Sessions, Some(did))
            }
            Offer::Defaults(list, _) => {
                let part = Which::Setup;
                (
                    part,
                    screen.parts[part as usize].desktop_configure(&screen.home, &list, None),
                )
            }
            Offer::Recovery(offer) => {
                let part = Which::Usage;
                (
                    part,
                    screen.parts[part as usize].desktop_recover(&screen.home, screen.now, &offer),
                )
            }
            Offer::Preference(offer) => {
                let part = Which::Usage;
                (
                    part,
                    screen.parts[part as usize].desktop_save(&screen.home, &offer),
                )
            }
            Offer::Resolve(offer) => {
                if !screen.desktop_resolve(&offer) {
                    return Err("changed");
                }
                screen.stale = true;
                return Ok(());
            }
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
                let given = review.given.ok_or("answer")?;
                let choice = desktop_form(&need)
                    .and_then(|form| {
                        form.advance(
                            review.answer,
                            matches!(given, Given::Text(_)),
                            true,
                            AnswerAction::Submit,
                        )
                    })
                    .ok_or("not_ready")?;
                (
                    part,
                    screen.parts[part as usize].desktop_answer(
                        &screen.home,
                        &cx,
                        &need,
                        choice,
                        &given,
                    ),
                )
            }
        };
        let did = did.ok_or("changed")?;
        // Keep this Home and its existing write path. Observe only the
        // matching numbered reply. Closing the window cannot repeat it.
        if !self.receipts {
            screen.leave_surface();
            self.requested = false;
            self.acknowledged = false;
        }
        let previous = screen.asked_so_far;
        if part == Which::Prompt {
            screen.move_to(part);
        }
        screen.done(part, did);
        if self.receipts
            && screen.asked_so_far != previous
            && let Some(asked) = screen.asked.get(&screen.asked_so_far)
        {
            screen.desktop_delivery =
                super::delivery::Ticket::new(screen.asked_so_far, &asked.request);
        }
        screen.stale = true;
        Ok(())
    }

    pub(super) fn has_permission(&self, ms: u64) -> bool {
        self.review.as_ref().is_some_and(|r| r.ready(ms))
    }
}
