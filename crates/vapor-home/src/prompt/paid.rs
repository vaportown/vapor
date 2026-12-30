// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Review one paid choice in the draft. Only the action in a displayed
//! footer can spend. A worker completion can change the offer, never send it.

use super::{Prompt, Under};
use crate::ends;
use crate::fit::Token;
use crate::openrouter::launch::{Charge, Check, Prepare, Preview, Quote, Selection};
use crate::picker::{self, Hit};
use crate::run::Event;
use crate::view::{CellWidth, Code, Cx, Did, Foot, Head, Key, Line, Piece, Tap, Tone, Which, flow};
use std::sync::{Arc, OnceLock, mpsc::Sender};
use vapor_proto::home::{Choice, Cost, Home, Target};

/// All the terms precede this row in the fixed part of the prompt. A short
/// pane can hide the tail, so the footer needs this row before it can act.
pub(crate) const LAST: &str = "paid-folder";
pub(crate) const ACTION: &str = "paid-action/";

pub(crate) const RESOLVE: Key = Key {
    ctrl: true,
    ..Key::plain(Code::Char('r'))
};

pub(crate) fn shortcut(tap: &Tap) -> Option<Key> {
    match Hit::read(tap)? {
        Hit::StartPaid(_) | Hit::RefreshPaid(_) => Some(Key::plain(Code::Enter)),
        Hit::Resolve(_) => Some(RESOLVE),
        _ => None,
    }
}

type Answer = Result<Preview, String>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Paid {
    pub(crate) source: Option<(Prepare, Sender<Event>)>,
    revision: u64,
    selection: Option<Selection>,
    pending: Option<Arc<OnceLock<Answer>>>,
    answer: Option<Answer>,
}

impl Paid {
    fn read(&mut self, choice: Selection, check: Check) {
        let Some((prepare, wake)) = self.source.clone() else {
            return;
        };
        // A second selection can arrive during a slow read. Keep one worker.
        // Its wake checks the most recent choice after discarding its answer.
        if self.pending.is_some() {
            self.clear();
            return;
        }
        self.revision += 1;
        self.selection = Some(choice.clone());
        self.answer = None;
        let slot = Arc::new(OnceLock::new());
        self.pending = Some(slot.clone());
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = slot.set(prepare(choice, check));
                let _ = wake.send(Event::Learned);
            })
            .is_err()
        {
            self.pending = None;
            self.answer = Some(Err(
                "Could not check OpenRouter. Press Enter to retry.".into()
            ));
        }
    }

    /// A result belongs only to the selection that started the read. Once
    /// discarded, its wake can neither show old terms nor reopen a list.
    pub(super) fn completed(&mut self) {
        if let Some(answer) = self.pending.as_ref().and_then(|slot| slot.get()) {
            self.answer = self.selection.as_ref().map(|selected| match answer {
                Ok(Preview::Ready(quote)) if quote.review.model != selected.model => {
                    Err("The OpenRouter model changed. Check again.".into())
                }
                _ => answer.clone(),
            });
            self.pending = None;
        }
    }

    pub(super) fn clear(&mut self) {
        self.answer = None;
        self.selection = None;
    }

    fn foot(&self, cx: &Cx, blank: bool, auto_folder: bool, folder: &str) -> Foot {
        let enter = ends::key(cx, "Enter", "↵");
        let mut left = Vec::new();
        if folder_in_foot(cx, folder) {
            left.push(Token::new(Tone::Changed, folder).tap(Hit::Folders.tap()));
        }
        let hint = if auto_folder {
            Token::new(Tone::Dim, "Esc undo folder")
                .or(10, "Esc undo")
                .tap(Hit::Undo.tap())
        } else {
            Token::new(Tone::Dim, "Tab models")
                .or(10, "⇥ models")
                .tap(Hit::Models.tap())
        };
        left.push(hint.or(20, ""));
        let action = match &self.answer {
            None => Token::new(Tone::Dim, "Please wait"),
            Some(Ok(Preview::Ready(_))) if blank => Token::new(Tone::Dim, "Type a prompt"),
            Some(Ok(Preview::Ready(_))) => Token::new(Tone::Changed, format!("{enter} start paid"))
                .tap(Hit::StartPaid(self.revision).tap()),
            Some(Ok(Preview::Resolve { charge, .. })) => {
                left = vec![
                    Token::new(Tone::Dim, format!("{enter} check"))
                        .tap(Hit::RefreshPaid(self.revision).tap()),
                ];
                let action = match charge {
                    Charge::MissingReceipt { .. } => "count hold",
                    Charge::Overrun { .. } => "resume",
                };
                Token::new(Tone::Changed, format!("Ctrl+R {action}"))
                    .tap(Hit::Resolve(self.revision).tap())
            }
            Some(Err(_) | Ok(Preview::Busy)) => Token::new(Tone::Dim, format!("{enter} retry"))
                .tap(Hit::RefreshPaid(self.revision).tap()),
        };
        Foot {
            left,
            right: vec![action],
        }
    }

    fn lines(&self, cx: &Cx, selection: &Selection, folder: &str) -> Vec<Line> {
        let mut rows = Vec::new();
        let width = usize::from(cx.width);
        let mut show = |tone, text: &str| {
            rows.extend(Line::flow("paid", tone, text, width));
        };
        match &self.answer {
            None => show(Tone::Dim, "Checking OpenRouter…"),
            Some(Err(why)) => show(Tone::Low, why),
            Some(Ok(Preview::Busy)) => show(
                Tone::Dim,
                "OpenRouter is busy. Retry when the request finishes.",
            ),
            Some(Ok(Preview::Ready(quote))) => {
                let id = selection.model.as_str();
                let hold = format!("OpenRouter {} hold/request", quote.hold);
                let rates = format!(
                    "≤{} in · ≤{} out / 1M tokens",
                    quote.input_per_million, quote.output_per_million
                );
                let billing = if width < 65 {
                    "May cost more. Linked hosts may bill."
                } else {
                    "Costs can exceed the hold. Linked providers may also bill you."
                };
                let retention = if quote.strict_zdr {
                    "ZDR · No upstream prompt retention."
                } else {
                    "ZDR · Hosts may keep data for safety."
                };
                let steps = if !quote.review.continue_turns {
                    format!("≤{} steps/prompt · continuation off", quote.steps)
                } else if width < 60 {
                    format!("≤{} steps · A retry may cost extra", quote.steps)
                } else {
                    format!(
                        "≤{} steps/prompt · continuation on · A retry may cost extra",
                        quote.steps
                    )
                };
                if id.width() > usize::from(Head::room(cx.width)) {
                    show(Tone::Title, id);
                }
                if hold.width() + 3 + rates.width() <= width {
                    show(Tone::Changed, &format!("{hold} · {rates}"));
                } else {
                    show(Tone::Title, &hold);
                    show(Tone::Changed, &rates);
                }
                show(Tone::Text, billing);
                let weekly = quote.weekly_left.as_deref().map_or_else(
                    || "No weekly limit".to_owned(),
                    |left| format!("{left} left this week"),
                );
                if weekly.width() + 3 + retention.width() <= width {
                    show(Tone::Text, &format!("{weekly} · {retention}"));
                } else {
                    show(Tone::Text, &weekly);
                    show(Tone::Text, retention);
                }
                let tools = permissions(quote);
                if tools.width() + 3 + steps.width() <= width {
                    show(Tone::Text, &format!("{tools} · {steps}"));
                } else {
                    show(Tone::Text, tools);
                    show(Tone::Text, &steps);
                }
            }
            Some(Ok(Preview::Resolve { charge, .. })) => {
                match charge {
                    Charge::MissingReceipt {
                        model,
                        hold,
                        prior_week,
                    } => {
                        let week = if *prior_week {
                            "an earlier week"
                        } else {
                            "this week"
                        };
                        show(Tone::Caution, "OpenRouter charge unknown");
                        show(Tone::Title, model);
                        show(
                            Tone::Text,
                            &format!("Count the {hold} hold toward\n{week}'s allowance?"),
                        );
                    }
                    Charge::Overrun { model, charge } => {
                        show(Tone::Caution, "OpenRouter charge exceeded the hold");
                        show(Tone::Title, model);
                        show(
                            Tone::Text,
                            &format!("Resume after reviewing the {charge} charge?"),
                        );
                    }
                }
                show(Tone::Text, "Check https://openrouter.ai/activity");
                show(Tone::Text, "No payment or session starts.");
            }
        }
        if !folder_in_foot(cx, folder) || matches!(self.answer, Some(Ok(Preview::Resolve { .. }))) {
            rows.extend(flow(folder, width, 0).into_iter().map(|(line, join)| {
                let line = Piece::tap(Tone::Changed, line, Hit::Folders.tap());
                Line::new("paid", vec![line]).joined(join)
            }));
        }
        if let Some(last) = rows.last_mut() {
            last.key = LAST.into();
        }
        rows
    }
}

/// Leave room for the longest action plus the gap. A longer folder
/// gets as many rows of its own as it needs.
fn folder_in_foot(cx: &Cx, folder: &str) -> bool {
    folder.width() + "  Ctrl+R count hold".len() <= usize::from(cx.width)
}

fn permissions(quote: &Quote) -> &'static str {
    match (
        quote.read_only,
        quote.review.permissions == vapor_proto::session_approval::PermissionMode::Auto,
    ) {
        (true, true) => "Auto-approve read-only tools",
        (true, false) => "Approve read-only tools each time",
        (false, true) => "Auto-approve edits, commands, and web",
        (false, false) => "Review edits, commands, and web",
    }
}

pub(super) enum Draft {
    Selected(Selection),
    NeedsModel,
    NeedsFolder,
}

impl Prompt {
    /// A recovered session can inherit tighter permissions. Its pane reviews
    /// those limits, as do older hosts without a quote reader.
    pub(super) fn paid_choice(&self, choice: &Choice, home: &Home) -> Option<Draft> {
        self.paid.source.as_ref()?;
        let Target::Model(family) = choice.target else {
            return None;
        };
        if Cost::for_family(family) != Cost::PerRequest
            || picker::retired(choice)
            || choice.searches_openrouter()
            || self.pick.unselected(home)
            || self.field.session().is_some()
            || self.pick.instead(home).is_some()
            || picker::needs_connection(choice, home)
        {
            return None;
        }
        let Some(model) = choice
            .openrouter_model
            .clone()
            .or_else(|| picker::find(home, family)?.release.clone()?.try_into().ok())
        else {
            return Some(Draft::NeedsModel);
        };
        if vapor_core::choice::deepseek_flash(model.as_str()) {
            return Some(Draft::NeedsModel);
        }
        let Some(folder) = choice.folder.as_ref().filter(|path| {
            std::path::Path::new(path).is_absolute() && !path.chars().any(char::is_control)
        }) else {
            return Some(Draft::NeedsFolder);
        };
        Some(Draft::Selected(Selection {
            model,
            folder: folder.clone(),
        }))
    }

    pub(super) fn update_paid(&mut self, home: &Home, check: Check) {
        if self.paid.source.is_none() || !matches!(self.under, Under::Nothing) {
            return;
        }
        let choice = self.pick.choice(home);
        let Some(Draft::Selected(selection)) = self
            .paid_choice(&choice, home)
            .filter(|_| !self.blank() || self.pick.explicit())
        else {
            self.paid.clear();
            return;
        };
        if self.paid.selection.as_ref() != Some(&selection)
            || (check == Check::Refresh && self.paid.pending.is_none())
        {
            self.paid.read(selection, check);
        }
    }

    fn paid_panel(&self, home: &Home, cx: &Cx) -> Option<Draft> {
        if self.paid.source.is_none()
            || !matches!(self.under, Under::Nothing)
            || self.voice.is_open()
            || self.asked(home).is_some()
            || !cx.focused
            || self.blank() && !self.pick.explicit()
        {
            return None;
        }
        let draft = self.paid_choice(&self.pick.choice(home), home)?;
        if picker::refusal(&self.pick, home, cx).is_some() {
            return None;
        }
        if let Draft::Selected(selection) = &draft
            && (self.asks(&self.field, &self.pick, home)
                || self
                    .paid
                    .selection
                    .as_ref()
                    .is_some_and(|current| current != selection))
        {
            return None;
        }
        Some(draft)
    }

    /// Another Enter starts the session. It lacks nothing, and a paid one has its price.
    pub(super) fn can_start(&self, home: &Home, cx: &Cx) -> bool {
        let choice = self.pick.choice(home);
        let priced = |draft| match draft {
            Draft::Selected(selection) => {
                self.paid.selection == Some(selection)
                    && matches!(self.paid.answer, Some(Ok(Preview::Ready(_))))
            }
            Draft::NeedsModel | Draft::NeedsFolder => false,
        };
        !self.pick.unselected(home)
            && !picker::needs_connection(&choice, home)
            && picker::refusal(&self.pick, home, cx).is_none()
            && self.paid_choice(&choice, home).is_none_or(priced)
    }

    /// A long ID wraps below the prompt. Shorter IDs fit the heading in full.
    pub(super) fn paid_head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        let Draft::Selected(selection) = self.paid_panel(home, cx)? else {
            return None;
        };
        let id = selection.model.as_str();
        (id.width() <= usize::from(Head::room(cx.width))).then(|| {
            Head::of(Which::Prompt)
                .left(vec![Token::new(Tone::Changed, id)])
                .right(vec![Token::new(Tone::Dim, "OpenCode").or(10, "")])
                .tap(Hit::Models.tap())
        })
    }

    fn paid_folder(&self, selection: &Selection, home: &Home) -> String {
        let folder = picker::short(&selection.folder, self.me.as_deref());
        if self.pick.project(home).is_some() {
            format!("Auto · {folder}")
        } else {
            folder
        }
    }

    pub(super) fn paid_foot(&self, home: &Home, cx: &Cx) -> Option<Foot> {
        let action = match self.paid_panel(home, cx)? {
            Draft::Selected(selection) => {
                let folder = self.paid_folder(&selection, home);
                return Some(self.paid.foot(
                    cx,
                    self.blank(),
                    self.pick.project(home).is_some(),
                    &folder,
                ));
            }
            Draft::NeedsModel => "pick model",
            Draft::NeedsFolder => "pick folder",
        };
        let enter = ends::key(cx, "Enter", "↵");
        Some(Foot {
            left: vec![
                Token::new(Tone::Dim, "Tab models")
                    .or(10, "")
                    .tap(Hit::Models.tap()),
            ],
            right: vec![
                Token::new(Tone::Changed, format!("{enter} {action}")).tap(Hit::Start.tap()),
            ],
        })
    }

    pub(super) fn paid_lines(&self, home: &Home, cx: &Cx) -> Option<Vec<Line>> {
        let problem = match self.paid_panel(home, cx)? {
            Draft::Selected(selection) => {
                let folder = self.paid_folder(&selection, home);
                return Some(self.paid.lines(cx, &selection, &folder));
            }
            Draft::NeedsModel => "OpenRouter model ID unavailable.",
            Draft::NeedsFolder => "Choose a folder for this session.",
        };
        Some(vec![Line::new(
            "paid",
            vec![Piece::new(Tone::Caution, problem)],
        )])
    }

    /// Enter with the names open only closes them. Enter before a quote is visible
    /// cannot authorize a later start, even if dictation is finishing.
    pub(super) fn wait_for_paid(&mut self, draft: Draft, home: &Home) {
        if !matches!(self.under, Under::Nothing) {
            self.under = Under::Nothing;
            return;
        }
        match draft {
            Draft::NeedsModel => self.open_models(home),
            Draft::NeedsFolder => self.open_folders(),
            Draft::Selected(_) => {}
        }
    }

    pub(super) fn paid_action(&mut self, hit: &Hit, home: &Home, cx: &Cx) -> Did {
        let Some(Draft::Selected(selection)) = self.paid_panel(home, cx) else {
            return Did::Done;
        };
        if self.paid.selection.as_ref() != Some(&selection) {
            return Did::Done;
        }
        let result = match (hit, &self.paid.answer) {
            (Hit::StartPaid(id), Some(Ok(Preview::Ready(quote))))
                if *id == self.paid.revision && quote.review.model == selection.model =>
            {
                let review = quote.review.clone();
                if self.new_row() {
                    self.typed(home);
                    Did::Done
                } else {
                    self.start(home, cx, Some(review))
                }
            }
            (Hit::RefreshPaid(id), Some(Err(_) | Ok(Preview::Busy | Preview::Resolve { .. })))
                if *id == self.paid.revision =>
            {
                self.paid.read(selection, Check::Refresh);
                Did::Done
            }
            (Hit::Resolve(id), Some(Ok(Preview::Resolve { revision, .. })))
                if *id == self.paid.revision =>
            {
                self.paid.read(selection, Check::Resolve(*revision));
                Did::Done
            }
            _ => Did::Done,
        };
        self.keep_choice(home, Check::Preview);
        result
    }
}
