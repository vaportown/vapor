// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] [queue.changed] [queue.answer-once]
//! Keep a question bound to one child and one interval without local input.
//! Each arrow requires the expected redraw before another key can leave.

use super::*;
use crate::client::question::Link;
use vapor_notify::{
    menu::Took,
    question::{Answer, Draft, Form, Input, Value},
};
use vapor_vt::{
    FolderStep,
    question::{
        Control, Kind, Question, Recovery, Submit, echo_fits, echo_rows, queue_label,
        read_live_question, read_question,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    start: Instant,
    input: u64,
    size: (usize, usize),
}

struct Offered {
    owner: Owner,
    mode: ReplyMode,
    panel: Question,
    /// The exact pane from which a wrapped draft was expanded. While
    /// editing, the terminal can show this view for as long as needed.
    pane: Option<Box<(Owner, Question)>>,
    id: u64,
    answer: Option<Answer>,
    phase: Phase,
}

// [queue.unsure] The client can change how it takes input without
// redrawing the question. Keep the prompt, even when every key belongs
// to the person typing in the pane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplyMode {
    InPane,
    Buttons,
    Full,
}

impl ReplyMode {
    fn controls(self, input: Input) -> Input {
        match (self, input) {
            (_, Input::Preview) => Input::Preview,
            (Self::InPane, _) | (Self::Buttons, Input::Text) => Input::InPane,
            (Self::Buttons, Input::WithOther(labels) | Input::WithDraft { labels, .. }) => {
                Input::Answers(labels)
            }
            (_, input) => input,
        }
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Ready,
    Restoring(Instant),
    Editing,
    Clearing,
    Moving(usize),
    Typing,
    Scrolling(u64, usize),
    Recovering(u64),
    Sent(u64),
    Unconfirmed,
}

struct WriteIn {
    client: Instant,
    // None once we cannot rule out a saved edit.
    empty: Option<u64>,
}

#[derive(Default)]
pub(super) struct Questions {
    next: u64,
    live: Option<Offered>,
    freeform: Option<Instant>,
    write_in: Option<WriteIn>,
}

/// Render and execute the same ordered set of actions. A scroll cannot
/// send an answer, even if the new list fits on the terminal.
fn window(panel: &Question, selected: usize, total: usize) -> Vec<(String, Step<'static>)> {
    let mut actions = Vec::new();
    if panel.kind != Kind::Async || selected != total {
        actions.push((format!("Choose option {selected}"), Step::Enter));
    }
    if selected > 1 {
        actions.push((
            "Previous option".into(),
            Step::Scroll(FolderStep::MoveUp, selected - 1),
        ));
    }
    if selected < total && !(panel.has_hidden_draft() && selected + 1 == total) {
        actions.push((
            "Next option".into(),
            Step::Scroll(FolderStep::MoveDown, selected + 1),
        ));
    }
    actions
}

// Codex identifies its final write-in by a hint in the description
// column. The label alone can also be an ordinary answer. Use the
// same evidence to offer this control and acknowledge its editor.
fn notes_row(panel: &Question, n: usize) -> Option<usize> {
    if panel.kind != Kind::Request {
        return None;
    }
    let number = format!("{n}. ");
    // The prompt can contain the same number or even the same hint.
    // Use the menu boundary the reader found before removing the pointer.
    let prompt = panel.choice_prompt()?.lines().count();
    let row = prompt
        + panel
            .body
            .lines()
            .skip(prompt)
            .position(|s| s.starts_with(&number))?;
    let hint = "None of the above Optionally, add details in notes (tab)";
    panel
        .body
        .lines()
        .skip(row)
        .flat_map(str::split_whitespace)
        .skip(1)
        .take(hint.split_whitespace().count())
        .eq(hint.split_whitespace())
        .then_some(row)
}

fn can_widen_draft(panel: &Question, size: (usize, usize)) -> bool {
    panel.wrapped_write_in()
        && look::question_size(size).is_some_and(|next| usize::from(next.cols) > size.1)
}

impl Questions {
    pub(super) fn is_quiet(&self) -> bool {
        self.live.is_none() && self.freeform.is_none()
    }

    // The queue count, heading, and footer can all disappear in the
    // redraw we requested. Keep its notification until that view ends.
    pub(super) fn clipped(&self, pty: &LivePty) -> bool {
        self.live.as_ref().is_some_and(|l| {
            l.owner.start == pty.started
                && (l.panel.control == Control::Recover(Recovery::Expand)
                    || l.pane.is_some() && pty.looks.on()
                    || matches!(l.phase, Phase::Restoring(_)))
        })
    }

    fn close(&mut self, link: &Link, pressed: bool) {
        if let Some(old) = self.live.take() {
            link.publish(
                None,
                old.answer.map(|_| Took {
                    id: old.id,
                    pressed,
                }),
            );
        }
    }

    fn form(id: u64, size: (usize, usize), panel: &Question) -> Option<Form> {
        let clipped = panel.control == Control::Recover(Recovery::Expand)
            && look::question_size(size).is_none();
        if clipped && panel.kind != Kind::Request {
            return Some(Form {
                id,
                original:
                    "Codex clipped this question. Vapor cannot enlarge this view any further."
                        .into(),
                input: Input::Preview,
            });
        }
        let mut form = Form {
            id,
            original: panel.original.clone(),
            input: match &panel.control {
                Control::Choices { labels, .. }
                    if panel.kind == Kind::Async && labels.len() > 1 =>
                {
                    Input::WithOther(labels[..labels.len() - 1].to_vec())
                }
                Control::Choices { .. } if panel.kind == Kind::Async => Input::Preview,
                Control::Draft { labels, .. }
                    if panel.write_in().is_some_and(|text| {
                        vapor_notify::question::valid_text(text)
                            && vapor_core::typed_input::check(text).is_ok()
                            && vapor_core::secrets::redact_secrets(text) == text
                            && echo_fits(text, panel, size)
                    }) =>
                {
                    Input::WithDraft {
                        labels: labels.clone(),
                        room: vapor_vt::question::echo_room(panel, size),
                    }
                }
                Control::Draft { labels, .. } if can_widen_draft(panel, size) => {
                    let mut actions = labels.clone();
                    actions.push("Expand question".into());
                    Input::Menu {
                        answers: labels.len(),
                        labels: actions,
                    }
                }
                Control::Choices { labels, .. } if panel.kind == Kind::Confirm => {
                    // Only the known submit button finishes the form.
                    Input::Menu {
                        answers: usize::from(labels == &["Submit", "Go back"]),
                        labels: labels.clone(),
                    }
                }
                Control::Choices { labels, .. } if notes_row(panel, labels.len()).is_some() => {
                    // All but the last button submit the selected answer.
                    Input::Menu {
                        answers: labels.len() - 1,
                        labels: labels.clone(),
                    }
                }
                Control::Choices { labels, .. } | Control::Draft { labels, .. } => {
                    Input::Answers(labels.clone())
                }
                Control::Window { selected, total } => {
                    let actions = window(panel, *selected, *total);
                    let sends = matches!(actions.first(), Some((_, Step::Enter)))
                        && (*selected != *total || notes_row(panel, *selected).is_none());
                    Input::Menu {
                        answers: usize::from(sends),
                        labels: actions.into_iter().map(|(label, _)| label).collect(),
                    }
                }
                Control::Notes { selected } => {
                    Input::WithOther(vec![format!("Choose option {selected} without notes")])
                }
                // A paged prompt can outgrow even the largest redraw.
                // Keep its public title and let the person page in Codex.
                Control::Recover(Recovery::Expand) if clipped => Input::InPane,
                Control::Recover(action) => Input::Choices(vec![
                    match action {
                        Recovery::Expand => "Expand question",
                        Recovery::BackToChoices { .. } => "Back to choices",
                        Recovery::LeaveSearch => "Close history search",
                        Recovery::ClearLine => "Clear draft to cursor",
                    }
                    .into(),
                ]),
                Control::Text => Input::Text,
                Control::Reveal => Input::Reveal,
                Control::QueuedDraft => Input::InPane,
                Control::Preview
                    if matches!(panel.kind, Kind::Claude | Kind::Antigravity | Kind::Queue) =>
                {
                    Input::InPane
                }
                Control::Preview => Input::Preview,
            },
        };
        if matches!(panel.control, Control::Notes { .. }) {
            form.original
                .push_str("\nWrite an answer to add notes to the selected option.");
        }
        let hides = |text: &str| vapor_core::secrets::redact_secrets(text) != text;
        if panel.kind == Kind::Queue {
            // The verified count can still open the editor when the
            // announcement itself must stay in the pane.
            if !form.valid()
                || hides(&form.original)
                || (panel.body != form.original && hides(&panel.body))
            {
                form.original = queue_label(panel.pending?);
            }
        } else {
            // A wrap can break a word in two or leave a space between
            // words. The choices can also join rows into a single label.
            let rows: Vec<_> = panel
                .body
                .lines()
                .map(|row| row.trim_matches([' ', '│']))
                .collect();
            let secret = hides(&form.original)
                || hides(&rows.concat())
                || hides(&rows.join(" "))
                || form
                    .input
                    .labels()
                    .is_some_and(|labels| labels.iter().any(|s| hides(s)));
            if panel.kind == Kind::Claude {
                // Without a form, Home shows the client's redacted report.
                return (form.valid() && !secret).then_some(form);
            }
            if secret {
                form.original = "Hidden because this question may contain a secret.".into();
                form.input = Input::Preview;
            }
        }
        if !form.valid() {
            form.input = Input::Preview;
        }
        form.valid().then_some(form)
    }

    fn show(
        &mut self,
        link: &Link,
        owner: Owner,
        panel: Question,
        temporary: bool,
        mode: ReplyMode,
    ) {
        let Some(id) = self.next.checked_add(1) else {
            return;
        };
        self.next = id;
        let Some(mut form) = Self::form(id, owner.size, &panel) else {
            return;
        };
        // [queue.changed] A different draft can appear during expansion.
        // Keep its named choices, but never start an edit whose only
        // view would disappear when the temporary resize ends.
        if temporary && let Input::WithDraft { labels, .. } = form.input {
            form.input = Input::Answers(labels);
        }
        if panel.freeform_editor() {
            self.freeform = Some(owner.start);
        }
        // [queue.unsure] Older daemons can display the buttons but
        // cannot tell when two of them would wrap to the same label.
        if form.controls() == &Input::InPane {
            form.input = Input::InPane;
        }
        form.input = mode.controls(form.input);
        link.publish(Some(form), None);
        self.live = Some(Offered {
            owner,
            mode,
            panel,
            pane: None,
            id,
            answer: None,
            phase: Phase::Ready,
        });
    }

    // [queue.unsure] A draft survives switching questions, even
    // after a different answer removes a counter. Protect it across
    // the queue until the main prompt returns. Only a client-drawn
    // selection can turn a text editor into a menu.
    fn permits(&self, start: Instant, panel: &Question) -> bool {
        self.freeform != Some(start)
            || panel.kind != Kind::Async
            || panel.freeform_editor()
            || panel.drawn_choice
            || (panel.control == Control::Recover(Recovery::Expand) && panel.body.is_empty())
    }

    // [queue.unsure] Leaving a write-in can put the pointer on a
    // named choice while keeping a draft identical to the hint.
    // Claude Code sends both. Codex appends the next paste.
    fn protect_write_in(&mut self, client: Instant, router: &InputRouter, panel: &mut Question) {
        if panel.kind == Kind::Async && panel.choice_prompt().is_none() {
            // A verified text-only page has a separate editor. An
            // untouched menu can stop tracking keys while it is away.
            // A possible edit stays private across a round trip.
            if panel.control == Control::Text {
                self.write_in.take_if(|field| {
                    field.empty.is_some() && field.empty == router.empty_draft_generation()
                });
            }
            return;
        }
        if !matches!(panel.kind, Kind::Claude | Kind::Async) {
            return;
        }
        let empty = router.empty_draft_generation();
        let field = self.write_in.get_or_insert(WriteIn { client, empty });
        if field.empty != empty || panel.kind == Kind::Claude && panel.control == Control::Preview {
            field.empty = None;
        }
        if field.empty.is_none()
            && matches!(panel.control, Control::Choices { .. })
            && let Some(prompt) = panel.choice_prompt()
        {
            panel.original.truncate(prompt.len());
            panel.body.clone_from(&panel.original);
            panel.control = Control::Preview;
        }
    }

    pub(super) fn observe(
        &mut self,
        link: &Link,
        pty: &mut LivePty,
        view: &ScreenView,
        local: MenuSelection<'_>,
    ) {
        self.write_in.take_if(|field| field.client != pty.started);
        if (self.freeform.is_some() || self.write_in.is_some())
            && (view.at_empty_prompt || at_work(view.classification))
            && !view.working_question
            && !view.person_question()
            && pty.screen.frame_complete()
            && pty.screen.drawn_since_resize()
            && pty.output_current()
        {
            if view.at_empty_prompt {
                self.freeform = None;
            }
            self.write_in = None;
        }
        if self.live.is_none() && !view.person_question() && !view.working_question {
            return;
        }
        let owner = Owner {
            start: pty.started,
            input: local.generation,
            size: (pty.screen.rows(), pty.screen.cols()),
        };
        // What follows an answer to Claude Code confirms it below.
        let answered = self
            .live
            .as_ref()
            .is_some_and(|l| l.panel.kind == Kind::Claude && matches!(l.phase, Phase::Sent(_)));
        let in_pane = self.live.as_ref().is_some_and(|l| {
            matches!(l.phase, Phase::Restoring(_) | Phase::Editing)
                && l.pane.as_ref().is_some_and(|p| p.0 == owner)
        });
        if self.live.as_ref().is_some_and(|l| {
            // A silent client may never draw another complete frame.
            l.owner != owner && !in_pane
                || matches!(l.phase, Phase::Restoring(until) if Instant::now() >= until)
        }) || !local.current()
            || pty.screen_reset
            || pty.eof_seen
            || pty.reserved()
            || (pty.looks.on() && !pty.looks.question() && !(in_pane && pty.looks.returning()))
        {
            // So does a request that the pane has no room for. A look at a question about a
            // folder doesn't wait until the screen stands, so half of the same question can
            // start one.
            self.close(link, answered && pty.looks.request());
            return;
        }
        if pty.looks.returning()
            || !pty.screen.frame_complete()
            || !pty.screen.drawn_since_resize()
            || !pty.output_current()
        {
            return;
        }
        if !answered
            && (view.folder_question.is_some()
                || view.approval.is_some()
                || view.account_copy.is_some()
                || view.model_change
                || is_limit_state(view.classification).is_some())
        {
            self.close(link, false);
            return;
        }
        if pty.looks.question() && !pty.screen.redrawn() {
            return;
        }
        let provider = to_vt_provider(pty.provider);
        let lines = vapor_vt::client_rows(provider, &pty.screen);
        let current = read_live_question(provider, &pty.screen, &lines).or_else(|| {
            if provider == vapor_vt::ProviderKind::Codex
                && !view.at_empty_prompt
                && self.live.as_ref().is_some_and(|l| {
                    (l.panel.kind == Kind::Queue && matches!(l.phase, Phase::Sent(_)))
                        || l.panel.control == Control::Recover(Recovery::Expand)
                })
            {
                let panel = vapor_vt::question::after_reveal(&lines)?;
                self.live
                    .as_ref()
                    .filter(|l| l.panel.kind == Kind::Queue || l.panel == panel)
                    .map(|_| panel)
            } else {
                None
            }
        });
        let mut current = current.filter(|q| self.permits(pty.started, q));
        // [queue.unsure] A previous message about buying credits can
        // stay above a real question. Keep the payment guard on every
        // key. Only opening the queue can be confirmed by this draw.
        let paid = offers_paid_usage(&pty.screen);
        if paid
            && !answered
            && (current.is_none()
                || (!view.person_question() && !view.working_question)
                || self
                    .live
                    .as_ref()
                    .is_some_and(|live| live.answer.is_some() && live.panel.kind != Kind::Queue))
        {
            self.close(link, false);
            return;
        }
        // Only a pending edit may check the empty hint after Ctrl+U.
        // Its next step verifies the cursor, dim hint and whole form.
        if let Some(panel) = &mut current
            && !self
                .live
                .as_ref()
                .is_some_and(|l| matches!(l.phase, Phase::Clearing))
        {
            self.protect_write_in(pty.started, local.router, panel);
        }
        let can_answer = |panel: &Question| {
            !paid
                && local
                    .router
                    .can_answer_question(panel.control == Control::Reveal)
        };
        let mode = match &current {
            Some(panel) if !can_answer(panel) => ReplyMode::InPane,
            _ if pty.modes.bracketed_paste => ReplyMode::Full,
            _ => ReplyMode::Buttons,
        };
        let Some(live) = self.live.as_mut() else {
            if let Some(panel) = current {
                self.show(link, owner, panel, pty.looks.question(), mode);
            }
            return;
        };
        let quiet = pty.last_change.elapsed() >= APPROVAL_REDRAW_SETTLE;
        // [queue.changed] Codex can update the timer on the old grid,
        // then erase it before drawing the question at the new size.
        // Wait for the whole draw before comparing it with the pane.
        if matches!(live.phase, Phase::Restoring(_)) {
            if !in_pane || !pty.screen.redrawn() || !quiet || current.is_none() {
                return;
            }
            live.phase = Phase::Editing;
        }
        // Codex prints the announcement once. Progress scrolls it away
        // while the same queue remains pinned. The owner check above
        // retires it on input, a resize, or a replacement client.
        if let Some(panel) = &mut current
            && panel.kind == Kind::Queue
            && live.panel.kind == Kind::Queue
            && matches!(panel.control, Control::Reveal | Control::QueuedDraft)
            && matches!(live.panel.control, Control::Reveal | Control::QueuedDraft)
            && panel.pending == live.panel.pending
            && panel.body.is_empty()
        {
            // A recalled draft can change the available key while
            // the announcement is off screen. Keep only the words.
            panel.original.clone_from(&live.panel.original);
            panel.body.clone_from(&live.panel.body);
        }
        let epoch = pty.screen.screen_epoch();
        if let Phase::Recovering(before) = live.phase {
            // A larger draw may contain exactly the same fragment.
            // End the resize and publish a preview at the size limit.
            let resized = pty.looks.question() && live.expanding();
            if quiet && before != epoch && (resized || current.as_ref() != Some(&live.panel)) {
                let arrived = current.as_ref().is_some_and(|q| live.recovered(q));
                let pane = live.pane.take();
                self.close(link, arrived);
                if arrived
                    && let (Some(pane), Some(wide)) = (pane, current)
                    && wide.expands_write_in(&pane.1)
                {
                    self.show(link, owner, wide, false, mode);
                    if let Some(next) = &mut self.live {
                        next.pane = Some(pane);
                    }
                }
            } else if live
                .answer
                .as_ref()
                .is_some_and(|a| !a.current(continuous_millis()))
            {
                self.close(link, false);
            }
            return;
        }
        if let Phase::Scrolling(before, target) = live.phase {
            if quiet && before != epoch && current.as_ref() != Some(&live.panel) {
                let arrived = current.as_ref().is_some_and(|q| live.scrolled(q, target));
                self.close(link, arrived);
            } else if live
                .answer
                .as_ref()
                .is_some_and(|a| !a.current(continuous_millis()))
            {
                self.close(link, false);
            }
            return;
        }
        if let Phase::Sent(before) = live.phase {
            // A write alone is not an acknowledgment. Wait for a fresh panel,
            // the working indicator, or a restored editor. Claude Code shows one dialog at a
            // time, so after its question any other screen that Vapor knows will do.
            let unknown = ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown);
            let next = match live.panel.kind {
                Kind::Queue => false,
                Kind::Claude => {
                    view.classification != unknown || view.asks() || view.panel.is_some()
                }
                _ => {
                    !view.person_question()
                        && (view.at_empty_prompt || at_work(view.classification))
                }
            };
            // [queue.changed] Opening notes can push a complete question
            // onto several pages. Verify the transition on a private redraw.
            // A page alone never acknowledges the choice or sends a key.
            let fresh = quiet && before != epoch;
            if fresh
                && current.as_ref().is_some_and(|p| {
                    p.kind == Kind::Request && p.control == Control::Recover(Recovery::Expand)
                })
                && live.notes_choice().is_some()
                && live
                    .answer
                    .as_ref()
                    .is_some_and(|a| a.current(continuous_millis()))
                && pty.expand_question(local)
            {
                live.owner.size = (pty.screen.rows(), pty.screen.cols());
                live.phase = Phase::Sent(epoch);
                return;
            }
            let expanded_notes = pty.looks.question()
                && current.as_ref().is_some_and(|p| live.opened_notes(p, true));
            if fresh && (expanded_notes || current.as_ref().map_or(next, |p| live.advanced(p))) {
                let reveal = live.panel.kind == Kind::Queue || expanded_notes;
                if !reveal {
                    pty.looks.finish_question();
                }
                self.close(link, true);
                if reveal && let Some(next) = current {
                    self.show(link, owner, next, pty.looks.question(), mode);
                }
            } else if live
                .answer
                .as_ref()
                .is_some_and(|a| !a.current(continuous_millis()))
            {
                live.phase = Phase::Unconfirmed;
            }
            return;
        }
        if matches!(live.phase, Phase::Unconfirmed) {
            if current.as_ref() != Some(&live.panel) {
                self.live = None;
                link.publish(None, None)
            }
            return;
        }
        if live.answer.is_none() {
            live.answer = link.take();
        }
        let pane = live.pane.as_deref().filter(|_| in_pane);
        let Some(answer) = live.answer.as_ref() else {
            if current.as_ref() != Some(pane.map_or(&live.panel, |(_, narrow)| narrow))
                || mode != live.mode
            {
                self.close(link, false);
                if let Some(panel) = current {
                    self.show(link, owner, panel, pty.looks.question(), mode);
                }
            }
            return;
        };
        if answer.id != live.id
            || !answer.current(continuous_millis())
            || mode == ReplyMode::InPane
            || matches!(answer.value, Value::ReadDraft | Value::Text(_))
                && (mode != ReplyMode::Full || live.mode != ReplyMode::Full)
        {
            self.close(link, false);
            return;
        }
        if !quiet {
            return;
        }
        // [queue.changed] The terminal gets its size and mouse back
        // while Home edits. Verify that narrow draw, then request the
        // wide draw again. No key can leave on this pass.
        if let Some((_, narrow)) = pane {
            if current.as_ref() != Some(narrow) || !pty.expand_question(local) {
                self.close(link, false);
            }
            return;
        }
        if answer.value == Value::ReadDraft {
            if matches!(live.phase, Phase::Ready | Phase::Editing)
                && current.as_ref() == Some(&live.panel)
                && let Some(form) = Self::form(live.id, live.owner.size, &live.panel)
                && form.accepts(&answer.value)
                && let Some(text) = live.panel.write_in()
            {
                link.return_draft(
                    form,
                    Draft {
                        issued_ms: answer.issued_ms,
                        text: text.to_owned(),
                    },
                );
                live.answer = None;
                live.phase = if live.pane.is_some() {
                    pty.looks.finish_question();
                    Phase::Restoring(Instant::now() + look::LIMIT)
                } else {
                    Phase::Editing
                };
            } else {
                self.close(link, false);
            }
            return;
        }
        if matches!(live.phase, Phase::Clearing) {
            if current.as_ref() == Some(&live.panel) {
                return;
            }
            let Some(empty) = current
                .as_ref()
                .filter(|q| live.panel.cleared_write_in(q, &pty.screen, &lines))
            else {
                self.close(link, false);
                return;
            };
            // The usual paste and full echo checks start from the observed
            // empty editor. A change at either step stops the submission.
            live.panel.clone_from(empty);
            live.phase = Phase::Ready;
        }
        let step = live.step(current.as_ref(), provider, &lines);
        let Some((bytes, phase)) = (match step {
            Step::Wait => return,
            Step::Stop => None,
            Step::Recover(Recovery::Expand) => {
                // This changes the child's dimensions only. The original
                // request cannot authorize any key on the larger screen.
                if pty.expand_question(local) {
                    if live.panel.wrapped_write_in() {
                        live.pane = Some(Box::new((live.owner, live.panel.clone())));
                    }
                    live.owner.size = (pty.screen.rows(), pty.screen.cols());
                    live.phase = Phase::Recovering(epoch);
                } else if pty.eof_seen || !local.current() || pty.output_current() {
                    self.close(link, false);
                }
                return;
            }
            Step::Recover(Recovery::LeaveSearch) => Some((vec![0x1b], Phase::Recovering(epoch))),
            Step::Recover(Recovery::ClearLine) => Some((vec![0x15], Phase::Recovering(epoch))),
            Step::Recover(Recovery::BackToChoices { .. }) => Some((
                pty.modes.key_for(FolderStep::MoveUp).to_vec(),
                Phase::Recovering(epoch),
            )),
            Step::Move(key, n) => Some((pty.modes.key_for(key).to_vec(), Phase::Moving(n))),
            Step::Scroll(key, n) => {
                Some((pty.modes.key_for(key).to_vec(), Phase::Scrolling(epoch, n)))
            }
            Step::Reveal => Some((b"\x1b[1;2D".to_vec(), Phase::Sent(epoch))),
            Step::Clear(text)
                if pty.modes.bracketed_paste
                    && echo_fits(text, &live.panel, live.owner.size)
                    && pty.modes.typed_text(text).is_ok() =>
            {
                Some((vec![0x15], Phase::Clearing))
            }
            Step::Clear(_) => None,
            Step::Write(text)
                if pty.modes.bracketed_paste && echo_fits(text, &live.panel, live.owner.size) =>
            {
                pty.modes.typed_text(text).ok().map(|b| (b, Phase::Typing))
            }
            Step::Write(_) => None,
            Step::Enter => Some((
                match live.panel.submit {
                    Submit::Enter => pty.modes.key_for(FolderStep::Confirm).to_vec(),
                    Submit::ControlJ => vec![b'\n'],
                    Submit::F9 => b"\x1b[20~".to_vec(),
                },
                Phase::Sent(epoch),
            )),
        }) else {
            self.close(link, false);
            return;
        };
        match pty.write_key_if_current(&bytes, || {
            can_answer(&live.panel)
                && local.current()
                && !pty.reserved()
                && answer.current(continuous_millis())
        }) {
            Ok(KeyWrite::Written) => live.phase = phase,
            // Keep the prior phase, never the bytes. Recheck the same owner,
            // deadline, question, and expected cursor on the next full frame.
            Ok(KeyWrite::ReadAgain) => {}
            Ok(KeyWrite::Cancelled) => self.close(link, false),
            Err(_) => live.phase = Phase::Unconfirmed,
        }
    }
}

#[derive(PartialEq, Eq)]
enum Step<'a> {
    Move(FolderStep, usize),
    Scroll(FolderStep, usize),
    Recover(Recovery),
    Clear(&'a str),
    Write(&'a str),
    Reveal,
    Enter,
    Wait,
    Stop,
}

/// Undo only an exact, bounded echo. Codex indents a wrapped continuation
/// and trims the separating space at the right edge of the grid. The entire
/// original panel is parsed and compared again by the caller.
fn restore_echo(
    kind: Kind,
    rows: &mut Vec<String>,
    prefix: &str,
    text: &str,
    placeholder: &str,
) -> bool {
    // A continuation may repeat the first words of the answer. Find a
    // unique full match in the same bounded region as the question reader.
    let mut found = None;
    for start in echo_rows(kind, rows).rev() {
        let Some(end) = echo_end(rows, start, prefix, text) else {
            continue;
        };
        if found.replace(start..=end).is_some() {
            return false;
        }
    }
    let Some(range) = found else {
        return false;
    };
    // A numbered write-in must keep its column beside the other options.
    // A separate answer or notes field can move inward when text wraps.
    // Restore its empty hint at the margin for the full comparison below.
    let indent = if kind == Kind::Request {
        ""
    } else {
        let first = &rows[*range.start()];
        &first[..first.len() - first.trim_start().len()]
    };
    rows.splice(range, [format!("{indent}{placeholder}")]);
    true
}

fn echo_end(rows: &[String], start: usize, prefix: &str, text: &str) -> Option<usize> {
    let mut remaining = text;
    let mut col = 0;
    for (i, row) in rows.iter().enumerate().skip(start).take(6) {
        let mut part = row.trim();
        let indent = row.chars().take_while(|c| c.is_whitespace()).count();
        if i == start {
            col = indent + prefix.chars().count();
            part = part.strip_prefix(prefix)?;
        } else if indent != col {
            return None;
        }
        if part.is_empty() {
            return None;
        }
        let rest = remaining.strip_prefix(part)?;
        if rest.is_empty() {
            return Some(i);
        }
        remaining = rest.strip_prefix(' ')?;
    }
    None
}

impl Offered {
    fn expanding(&self) -> bool {
        self.panel.control == Control::Recover(Recovery::Expand) || self.panel.wrapped_write_in()
    }

    fn recovered(&self, new: &Question) -> bool {
        if self.expanding() {
            // The question can change as the client redraws. A new panel
            // is evidence of expansion only, never of an answer.
            return new.kind == self.panel.kind;
        }
        if new.kind != Kind::Async {
            return false;
        }
        let Control::Recover(action) = self.panel.control else {
            return false;
        };
        if matches!(
            new.control,
            Control::Preview | Control::Recover(Recovery::Expand)
        ) || self.panel.pending != new.pending
        {
            return false;
        }
        if action == Recovery::ClearLine {
            return new.control == Control::Text;
        }
        if !self.same_prompt(new) {
            return false;
        }
        match action {
            Recovery::BackToChoices { target } => matches!(new.control,
                Control::Window{selected,..}|Control::Draft{selected,..}|Control::Choices{selected,..} if selected==target),
            Recovery::LeaveSearch => matches!(
                new.control,
                Control::Recover(Recovery::BackToChoices { .. })
                    | Control::Window { .. }
                    | Control::Draft { .. }
                    | Control::Choices { .. }
            ),
            _ => false,
        }
    }
    fn scrolled(&self, new: &Question, target: usize) -> bool {
        let Control::Window { total, .. } = self.panel.control else {
            return false;
        };
        self.panel.kind == new.kind
            && self.panel.submit == new.submit
            && self.same_prompt(new)
            && match &new.control {
                Control::Window { selected, total: n } => *selected == target && *n == total,
                Control::Choices { labels, selected } => {
                    *selected == target && labels.len() == total
                }
                _ => false,
            }
    }
    // [queue.changed] Only the parser knows where the choices start.
    // A date or a version in the prompt can also end in a full stop.
    fn same_prompt(&self, new: &Question) -> bool {
        self.panel
            .choice_prompt()
            .zip(new.choice_prompt())
            .is_some_and(|(old, new)| old == new)
    }
    // Only the last write-in option opens notes. The first action
    // of a partial menu chooses whichever option is pointed at.
    fn notes_choice(&self) -> Option<(usize, usize)> {
        let Value::Choice(n) = self.answer.as_ref()?.value else {
            return None;
        };
        let selected = match &self.panel.control {
            Control::Choices { labels, .. } if n == labels.len() => n,
            Control::Window { selected, total } if n == 1 && selected == total => *selected,
            _ => return None,
        };
        Some((selected, notes_row(&self.panel, selected)?))
    }

    fn opened_notes(&self, current: &Question, expanded: bool) -> bool {
        let Control::Notes { selected } = current.control else {
            return false;
        };
        let Some((choice, i)) = self.notes_choice() else {
            return false;
        };
        let Some(j) = notes_row(current, selected) else {
            return false;
        };
        if choice != selected {
            return false;
        }
        let old = self.panel.body.lines();
        let new = current.body.lines();
        if expanded {
            // A wider view can rewrap the prompt and option descriptions.
            // Both final hints were checked in full by notes_row.
            let Some((before, after)) = self.panel.choice_prompt().zip(current.choice_prompt())
            else {
                return false;
            };
            if !before.split_whitespace().eq(after.split_whitespace()) {
                return false;
            }
            // A wider menu can start above the previous window.
            // Match the same ordinal below each prompt, then every
            // visible word up to the verified write-in option.
            let mut shown = old
                .take(i)
                .skip(before.lines().count())
                .flat_map(str::split_whitespace)
                .peekable();
            let more = new.take(j).skip(after.lines().count());
            if matches!(self.panel.control, Control::Window { .. }) {
                let Some(&first) = shown.peek() else {
                    return true; // Only the verified write-in was visible.
                };
                shown.eq(more
                    .skip_while(|line| line.split_whitespace().next() != Some(first))
                    .flat_map(str::split_whitespace))
            } else {
                shown.eq(more.flat_map(str::split_whitespace))
            }
        } else {
            i == j && old.take(i + 1).eq(new.take(i + 1))
        }
    }

    fn advanced(&self, current: &Question) -> bool {
        let old = &self.panel;
        if old.kind == Kind::Queue {
            return matches!(current.kind, Kind::Async | Kind::Request);
        }
        if matches!(
            (&old.kind, &current.kind),
            (Kind::Request, Kind::Confirm) | (Kind::Confirm, Kind::Request)
        ) {
            return true;
        }
        // Codex removes the answered question. The next one can have
        // the same position, and the last has no position at all.
        if old.kind == Kind::Async {
            return current.control != Control::Preview
                && matches!(current.kind, Kind::Async | Kind::Queue)
                && old
                    .pending
                    .is_some_and(|n| n > 1 && current.pending == Some(n - 1));
        }
        if old.kind != current.kind {
            return false;
        }
        // Claude Code puts the next question in the answered one's place.
        // It can be a complete page that only the client can answer.
        if old.kind == Kind::Claude {
            // The write-in editor keeps the prompt and hides the choices.
            // That change alone doesn't confirm a key.
            if current.control == Control::Preview {
                return old
                    .choice_prompt()
                    .is_some_and(|prompt| prompt != current.original);
            }
            return old.body != current.body;
        }
        if current.control == Control::Preview {
            return false;
        }
        if matches!(current.control, Control::Notes { .. }) {
            return self.opened_notes(current, false);
        }
        // Advancing to a long prompt can start with a clipped page.
        // Only the question number may change, not the form size.
        self.notes_choice().is_none()
            && old
                .request_position()
                .zip(current.request_position())
                .is_some_and(|((i, n), (next, total))| n == total && i != next)
    }
    fn step(
        &self,
        current: Option<&Question>,
        provider: vapor_vt::ProviderKind,
        lines: &[String],
    ) -> Step<'_> {
        let Some(answer) = &self.answer else {
            return Step::Stop;
        };
        if let (Phase::Typing, Value::Text(text)) = (&self.phase, &answer.value) {
            if current == Some(&self.panel) {
                return Step::Wait;
            }
            // Compare the entire form with only the input row restored.
            let mut rows = lines.to_owned();
            if let Control::Choices { labels, .. } = &self.panel.control {
                // In the async editor bracketed paste focuses the final
                // write-in row. An identically named choice is separate.
                let Some(placeholder) = labels.last() else {
                    return Step::Stop;
                };
                let prefix = format!("› {}. ", labels.len());
                if !restore_echo(
                    self.panel.kind,
                    &mut rows,
                    &prefix,
                    text,
                    &format!("{prefix}{placeholder}"),
                ) {
                    return Step::Stop;
                }
                let Some(mut restored) = read_question(provider, &rows) else {
                    return Step::Stop;
                };
                let Control::Choices { selected, .. } = &mut restored.control else {
                    return Step::Stop;
                };
                if *selected != labels.len() {
                    return Step::Stop;
                }
                if let Control::Choices {
                    selected: before, ..
                } = &self.panel.control
                {
                    *selected = *before;
                }
                return if restored.kind == self.panel.kind
                    && restored.body == self.panel.body
                    && restored.control == self.panel.control
                {
                    Step::Enter
                } else {
                    Step::Stop
                };
            }
            let (prefix, placeholder) = match self.panel.kind {
                Kind::Request if matches!(self.panel.control, Control::Notes { .. }) => {
                    ("› ", "› Add notes")
                }
                Kind::Request => ("› ", "› Type your answer (optional)"),
                Kind::Async => ("", "Type your answer"),
                _ => return Step::Stop,
            };
            if !restore_echo(self.panel.kind, &mut rows, prefix, text, placeholder) {
                return Step::Stop;
            }
            return if read_question(provider, &rows).as_ref() == Some(&self.panel) {
                Step::Enter
            } else {
                Step::Stop
            };
        }
        let Some(shown) = current else {
            return Step::Stop;
        };
        if shown.kind != self.panel.kind || shown.body != self.panel.body {
            return Step::Stop;
        }
        if matches!(self.phase, Phase::Ready | Phase::Editing) && shown != &self.panel {
            return Step::Stop;
        }
        match (&answer.value, &shown.control, &self.panel.control) {
            (Value::Choice(1), Control::Recover(action), Control::Recover(_))
                if matches!(self.phase, Phase::Ready) =>
            {
                Step::Recover(*action)
            }
            (Value::Reveal, Control::Reveal, Control::Reveal) => Step::Reveal,
            (Value::Choice(n), Control::Window { selected, total }, Control::Window { .. })
                if *n > 0 =>
            {
                window(shown, *selected, *total)
                    .into_iter()
                    .nth(*n - 1)
                    .map_or(Step::Stop, |(_, step)| step)
            }
            (Value::Choice(1), Control::Notes { .. }, _) => Step::Enter,
            (Value::Text(text), Control::Notes { .. }, _) if text != "Add notes" => {
                Step::Write(text)
            }
            (Value::Text(text), Control::Text, Control::Text) => Step::Write(text),
            (Value::Text(text), Control::Draft { editable: true, .. }, _)
                if matches!(self.phase, Phase::Editing)
                    && !matches!(text.as_str(), "Other" | "Other (write an answer)") =>
            {
                Step::Clear(text)
            }
            (Value::Text(text), Control::Choices { labels, .. }, Control::Choices { .. })
                if shown.kind == Kind::Async && labels.last() != Some(text) =>
            {
                Step::Write(text)
            }
            (Value::Choice(n), Control::Draft { labels, .. }, _)
                if matches!(self.phase, Phase::Ready)
                    && *n == labels.len() + 1
                    && can_widen_draft(shown, self.owner.size) =>
            {
                Step::Recover(Recovery::Expand)
            }
            (
                Value::Choice(n),
                Control::Choices { labels, selected },
                Control::Choices { labels: before, .. },
            ) if labels == before
                && (1..=labels.len()).contains(n)
                && (shown.kind != Kind::Async || *n < labels.len()) =>
            {
                self.choose(*selected, *n)
            }
            (
                Value::Choice(n),
                Control::Draft {
                    labels, selected, ..
                },
                Control::Draft { labels: before, .. },
            ) if labels == before
                && (1..=labels.len()).contains(n)
                && shown.same_write_in(&self.panel) =>
            {
                self.choose(*selected, *n)
            }
            _ => Step::Stop,
        }
    }

    fn choose(&self, selected: usize, target: usize) -> Step<'static> {
        if let Phase::Moving(expected) = self.phase
            && expected != selected
        {
            return if expected.abs_diff(selected) == 1 {
                Step::Wait
            } else {
                Step::Stop
            };
        }
        match selected.cmp(&target) {
            std::cmp::Ordering::Less => Step::Move(FolderStep::MoveDown, selected + 1),
            std::cmp::Ordering::Greater => Step::Move(FolderStep::MoveUp, selected - 1),
            std::cmp::Ordering::Equal => Step::Enter,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_vt::ProviderKind::{ClaudeCode, Codex};
    fn rows(s: &str) -> Vec<String> {
        s.lines().map(str::to_owned).collect()
    }
    fn offer(text: &str, value: Value) -> Offered {
        offer_to(Codex, text, value)
    }
    fn offer_to(client: vapor_vt::ProviderKind, text: &str, value: Value) -> Offered {
        Offered {
            owner: Owner {
                start: Instant::now(),
                input: 1,
                size: (40, 100),
            },
            mode: ReplyMode::Full,
            panel: read_question(client, &rows(text)).unwrap(),
            pane: None,
            id: 1,
            answer: Some(Answer {
                id: 1,
                issued_ms: 1,
                value,
            }),
            phase: Phase::Ready,
        }
    }
    const Q: &str = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. Desktop\n  2. Phone\ntab to add notes | enter to submit answer | esc to interrupt";
    const ASK: &str = "────────────\n  Ask · Parser\n\n  Which parser should stay?\n  ❯ 1. Old\n       Use the old one\n    2. New\n       Use the new one\n    3. Type something else\n\n  ↑/↓ to navigate · enter to select · esc to cancel";
    const OTHER: &str = "2 of 2\nWhich target?\n› 1. Other\n  2. Other (write an answer)\nenter submit   ⌃] skip   ⇧→ prev question";

    fn codex_menu(selected: usize, draft: &str) -> Question {
        let mut screen = vapor_vt::VtScreen::new(24, 80, 0);
        let mut menu = "  1 of 3\r\n  Which size?\r\n\r\n".to_owned();
        for (i, item) in ["Use the\r\n       original size", "Fit the window", draft]
            .into_iter()
            .enumerate()
        {
            let pointer = if selected == i + 1 {
                "  \x1b[1m›\x1b[m "
            } else {
                "    "
            };
            menu.push_str(&format!("{pointer}{}. {item}\r\n", i + 1));
        }
        menu.push_str(
            "\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt   ⇧← next question",
        );
        screen.feed(menu.as_bytes());
        if selected == 3 {
            screen.feed(format!("\x1b[7;{}H", 8 + draft.chars().count()).as_bytes());
        }
        read_live_question(Codex, &screen, &screen.visible_lines()).unwrap()
    }

    // [queue.changed] A replacement needs the editor that was read,
    // with the same words. A named choice never authorizes clearing it.
    #[test]
    fn changing_a_draft_requires_reviewing_its_current_text() {
        let mut live = offer(OTHER, Value::Text("South".into()));
        live.panel = codex_menu(3, "North");
        let form = Questions::form(1, (24, 80), &live.panel).unwrap();
        assert!(form.accepts(&Value::ReadDraft));
        let buttons = Form {
            input: ReplyMode::Buttons.controls(form.input.clone()),
            ..form.clone()
        };
        assert!(buttons.accepts(&Value::Choice(1)));
        assert!(!buttons.accepts(&Value::ReadDraft));
        assert!(!buttons.accepts(&Value::Text("Next".into())));

        assert!(!form.accepts(&Value::Choice(3)));
        assert!(!serde_json::to_string(&form).unwrap().contains("North"));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Stop
        ));
        live.phase = Phase::Editing;
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Clear("South")
        ));
        for panel in [
            codex_menu(3, "Changed"),
            codex_menu(2, "North"),
            codex_menu(3, "Other"),
        ] {
            assert!(matches!(live.step(Some(&panel), Codex, &[]), Step::Stop));
        }
        for text in [
            "password: hunter2",
            "[Pasted Content 2000 chars]",
            "a  b",
            "a\r\n       b",
        ] {
            let form = Questions::form(1, (24, 80), &codex_menu(3, text)).unwrap();
            assert!(!form.accepts(&Value::ReadDraft));
            assert!(form.accepts(&Value::Choice(1)));
            assert!(!serde_json::to_string(&form).unwrap().contains(text));
        }
    }

    // [queue.first] [queue.changed] A draft changes the last row alone.
    #[test]
    fn a_codex_draft_keeps_the_named_answers_without_becoming_one() {
        for selected in 1..=3 {
            let panel = codex_menu(selected, "Unsent\r\n       second line");
            let form = Questions::form(1, (80, 200), &panel).unwrap();
            assert!(form.accepts(&Value::Choice(1)) && form.accepts(&Value::Choice(2)));
            assert!(!form.accepts(&Value::Choice(3)));
            let encoded = serde_json::to_string(&form).unwrap();
            assert!(encoded.contains(r#"["Use the original size","Fit the window"]"#));
            assert!(!encoded.contains("Unsent") && !encoded.contains("second line"));
            assert!(!encoded.contains("Back to choices"));
        }
    }

    // [queue.unsure] Send the prompt without ambiguous buttons even
    // when the host only knows how to display a list of choices.
    #[test]
    fn a_wrapped_draft_cannot_offer_two_expand_buttons() {
        let live = offer(OTHER, Value::Choice(3));
        let mut panel = codex_menu(3, "North\r\n       wind");
        let Control::Draft { labels, .. } = &mut panel.control else {
            panic!("expected the unfinished answer");
        };
        labels[1] = "Expand  question".into();
        let link = Link::default();
        Questions::default().show(&link, live.owner, panel, false, ReplyMode::Full);
        let (Some(form), None) = link.shown() else {
            panic!("expected the public prompt");
        };
        assert!(form.original.contains("Which size?"));
        assert!(form.input == Input::InPane);
    }

    // [queue.unsure] Let Codex unwrap its own text. Guessing which
    // line breaks to keep could change the answer.
    #[test]
    fn a_wrapped_draft_can_ask_for_room_beside_the_named_answers() {
        let mut live = offer(OTHER, Value::Choice(3));
        live.owner.size = (24, 80);
        live.panel = codex_menu(3, "Unsent\r\n       second line");
        let form = Questions::form(1, live.owner.size, &live.panel).unwrap();
        assert!(matches!(&form.input, Input::Menu { labels, answers: 2 }
            if labels == &["Use the original size", "Fit the window", "Expand question"]));
        assert!(!form.accepts(&Value::ReadDraft));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Recover(Recovery::Expand)
        ));
        let expanded = codex_menu(3, "Unsent second line");
        assert!(live.recovered(&expanded));
        assert!(expanded.expands_write_in(&live.panel));
        assert!(!codex_menu(3, "Unsent first line").expands_write_in(&live.panel));
        assert!(!codex_menu(2, "Unsent second line").expands_write_in(&live.panel));
        let mut changed = expanded.clone();
        changed.body = changed.body.replace("size", "shape");
        assert!(!changed.expands_write_in(&live.panel));
        let link = Link::default();
        let mut questions = Questions::default();
        questions.show(&link, live.owner, changed, true, ReplyMode::Full);
        let (Some(temporary), None) = link.shown() else {
            panic!("expected the named options");
        };
        assert!(temporary.accepts(&Value::Choice(2)));
        assert!(!temporary.accepts(&Value::ReadDraft));
        assert!(matches!(live.step(Some(&expanded), Codex, &[]), Step::Stop));
        let next = Questions::form(2, (80, 200), &expanded).unwrap();
        assert!(!next.accepts(&Value::Choice(3)) && next.accepts(&Value::ReadDraft));
    }

    // [queue.person-answers] [queue.answer-once]
    #[test]
    fn a_named_answer_leaves_the_draft_before_confirming_the_right_row() {
        let mut live = offer(OTHER, Value::Choice(1));
        live.panel = codex_menu(3, "Unsent");
        fn step<'a>(live: &'a Offered, i: usize, draft: &str) -> Step<'a> {
            live.step(Some(&codex_menu(i, draft)), Codex, &[])
        }
        assert!(matches!(
            step(&live, 3, "Unsent"),
            Step::Move(FolderStep::MoveUp, 2)
        ));
        live.phase = Phase::Moving(2);
        assert!(matches!(step(&live, 3, "Unsent"), Step::Wait));
        assert!(matches!(step(&live, 2, "Changed"), Step::Stop));
        assert!(matches!(step(&live, 2, "Other"), Step::Stop));
        assert!(matches!(
            step(&live, 2, "Unsent"),
            Step::Move(FolderStep::MoveUp, 1)
        ));
        live.phase = Phase::Moving(1);
        assert!(matches!(step(&live, 1, "Unsent"), Step::Enter));
        assert!(matches!(step(&live, 1, "Changed"), Step::Stop));
        live.phase = Phase::Ready;
        for invalid in [Value::Choice(3), Value::Text("Extra".into()), Value::Reveal] {
            live.answer.as_mut().unwrap().value = invalid;
            assert!(matches!(step(&live, 3, "Unsent"), Step::Stop));
        }
    }

    // [queue.changed] Compare a typed echo with just its own editor.
    #[test]
    fn an_older_highlight_does_not_block_an_exact_echo() {
        let mut screen = vapor_vt::VtScreen::new(20, 100, 0);
        screen.feed("  \x1b[1m› 1. Older\x1b[m\r\n\r\n• Queued follow-up inputs\r\n\r\n  Name?\r\n\r\n  \x1b[2mType your answer\x1b[m\r\n\r\n  enter submit ⌃] skip ⇧→ main prompt".as_bytes());
        let lines = screen.visible_lines();
        let mut live = offer(&lines.join("\n"), Value::Text("Alpha".into()));
        live.panel = read_live_question(Codex, &screen, &lines).unwrap();
        live.phase = Phase::Typing;
        let after = lines.join("\n").replace("Type your answer", "Alpha");
        assert!(matches!(live.step(None, Codex, &rows(&after)), Step::Enter));
    }

    // [queue.answer-once] The first answer can stand above the second
    // editor. Only the new echo, on the same form, can authorize Enter.
    #[test]
    fn two_questions_can_have_the_same_written_answer() {
        let history = "  ↳ > Which team?\n\n    Alpha\n\n";
        let empty = "• Queued follow-up inputs\n\n  Which name?\n\n  Type your answer\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
        let pasted = empty.replace("Type your answer", "Alpha");
        let mut live = offer(empty, Value::Text("Alpha".into()));
        live.phase = Phase::Typing;
        let enters = |s: &str| {
            let lines = rows(&format!("{history}{s}"));
            let shown = read_question(Codex, &lines);
            matches!(live.step(shown.as_ref(), Codex, &lines), Step::Enter)
        };
        assert!(enters(&pasted));
        assert!(!enters(empty));
        assert!(!enters(&pasted.replace("Alpha", "Alph")));
        assert!(!enters(
            &pasted.replace("• Queued follow-up inputs\n\n", "")
        ));
        assert!(!enters(&pasted.replace("Which name?", "Which file?")));
        assert!(!enters(&pasted.replace("  Alpha", "  Alpha\n  Alpha")));
        assert!(!enters(&pasted.replace("enter submit", "enter edit")));
    }

    // [queue.unsure] A paste can draw an entire menu inside the editor.
    #[test]
    fn a_local_edit_cannot_turn_a_text_box_into_choices() {
        let link = Link::default();
        let mut questions = Questions::default();
        let title = "• Queued follow-up inputs\n\n  Which name?\n\n  ";
        let end = "\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
        let parse =
            |value: &str| read_question(Codex, &rows(&format!("{title}{value}{end}"))).unwrap();
        let owner = Owner {
            start: Instant::now(),
            input: 1,
            size: (40, 100),
        };
        let start = owner.start;
        let fake = parse("private note\n\n  › 1. draft item\n    2. Other");
        assert!(matches!(fake.control, Control::Choices { .. }));
        questions.show(
            &link,
            owner,
            parse("Type your answer"),
            false,
            ReplyMode::Full,
        );
        questions.close(&link, false);
        // Ctrl+U or a local Enter may have reset the router while
        // earlier paragraphs or the frame before Enter remain.
        assert!(!questions.permits(start, &fake));
        assert!(questions.permits(start, &parse("private note")));
        assert!(questions.permits(start, &parse("Type your answer")));
        let compact = read_question(
            Codex,
            &rows(&format!("  Long title\n  Type your answer{end}")),
        )
        .unwrap();
        assert!(questions.permits(start, &compact));
        let owner = Owner {
            start,
            input: 2,
            size: (16, 40),
        };
        questions.show(&link, owner, compact, false, ReplyMode::Full);
        questions.close(&link, false);
        assert!(!questions.permits(start, &fake));
        let owner = Owner {
            start,
            input: 3,
            size: (40, 100),
        };
        questions.show(
            &link,
            owner,
            parse("Type your answer"),
            false,
            ReplyMode::Full,
        );
        questions.live.as_mut().unwrap().phase = Phase::Sent(7);
        questions.close(&link, true);
        assert!(!questions.permits(start, &fake));
    }

    // [queue.changed] Local navigation can advance a queue without
    // going through the main prompt or sending an answer from Home.
    #[test]
    fn changing_position_releases_choices_but_a_resize_keeps_the_editor() {
        let link = Link::default();
        let mut questions = Questions::default();
        let start = Instant::now();
        let owner = || Owner {
            start,
            input: 1,
            size: (16, 40),
        };
        let panel = |s| read_question(Codex, &rows(s)).unwrap();
        let first = "1 of 2\nName?\n\nType your answer\n\nenter submit ⌃] skip ⇧→ main prompt ⇧← next question";
        questions.show(&link, owner(), panel(first), false, ReplyMode::Full);
        questions.close(&link, false);
        let fragment = panel("• Queued follow-up inputs\n\n  Which image");
        assert!(questions.permits(start, &fragment));
        questions.show(&link, owner(), fragment, false, ReplyMode::Full);
        questions.close(&link, true);
        let fake = first.replace("Type your answer", "› 1. private\n  2. Other");
        assert!(!questions.permits(start, &panel(&fake)));
        let forged = fake.replace("› 1.", "1 of 3\nprivate\n› 1.");
        assert!(!questions.permits(start, &panel(&forged)));
        let client = |s: &str| {
            let mut screen = vapor_vt::VtScreen::new(16, 80, 0);
            let draw = s.replace('\n', "\r\n").replace("› ", "  \x1b[1m› \x1b[22m");
            screen.feed(draw.as_bytes());
            read_live_question(Codex, &screen, &screen.visible_lines()).unwrap()
        };
        assert!(questions.permits(start, &client(OTHER)));
        let remaining =
            "Which target?\n› 1. Phone\n  2. Other\nenter submit ⌃] skip ⇧→ main prompt";
        assert!(questions.permits(start, &client(remaining)));
        let three = first.replace("1 of 2", "1 of 3");
        questions.show(&link, owner(), panel(&three), false, ReplyMode::Full);
        questions.close(&link, false);
        let copy = format!("• Queued follow-up inputs\n\n{fake}");
        let pasted = three.replace(
            "Type your answer",
            copy.split("\nenter submit").next().unwrap(),
        );
        assert!(!questions.permits(start, &panel(&pasted)));
        let middle = client(OTHER);
        questions.show(&link, owner(), middle, false, ReplyMode::Full);
        questions.live.as_mut().unwrap().phase = Phase::Sent(7);
        questions.close(&link, true);
        assert!(!questions.permits(start, &panel(&copy)));
        assert!(questions.permits(start, &client(&copy)));
    }

    // [queue.unsure] Once the largest redraw has been requested,
    // waiting is safe. A second resize cannot recover more content.
    #[test]
    fn an_exhausted_redraw_has_no_expand_action() {
        let panel =
            read_question(Codex, &rows("• Queued follow-up inputs\n\n  Which image")).unwrap();
        for size in [(80, 200), (120, 240), (501, 30), (20, 501)] {
            let form = Questions::form(1, size, &panel).unwrap();
            assert!(matches!(form.input, Input::Preview));
            assert!(!form.original.contains("Request a larger"));
            assert!(!form.accepts(&Value::Choice(1)));
        }
        for size in [(80, 199), (79, 200), (16, 40)] {
            let form = Questions::form(1, size, &panel).unwrap();
            assert!(matches!(form.input, Input::Choices(_)));
            assert!(form.accepts(&Value::Choice(1)));
        }
    }

    // [queue.changed] [queue.answer-once]
    #[test]
    fn recovery_is_one_non_submitting_step_on_the_original_draft_only() {
        let draft = "Size\n\n    1. Large\n  › 2. private\n       second line\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
        let changed = draft.replace("private", "other");
        let live = offer(draft, Value::Choice(1));
        assert!(!matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Stop | Step::Enter | Step::Write(_)
        ));
        let changed = read_question(Codex, &rows(&changed)).unwrap();
        assert!(matches!(live.step(Some(&changed), Codex, &[]), Step::Stop));
        for value in [Value::Choice(2), Value::Text("test".into()), Value::Reveal] {
            let bad = offer(draft, value);
            assert!(matches!(bad.step(Some(&bad.panel), Codex, &[]), Step::Stop));
        }
    }

    // [queue.unsure] Opening a queue must not expose what its summary withheld.
    #[test]
    fn an_open_question_checks_both_readings_of_a_wrap() {
        for text in [
            "Question 1/1 (1 unanswered)\nUse ghp_Samp\nle1Sample now?\n› 1. Yes\n  2. No\ntab to add notes | enter to submit answer | esc to interrupt",
            "Use ghp_Samp\nle1Sample now?\n\n› 1. Yes\n  2. Other\nenter submit ⌃] skip ⇧→ main prompt",
        ] {
            let panel = read_question(Codex, &rows(text)).unwrap();
            let form = Questions::form(1, (40, 100), &panel).unwrap();
            assert!(!form.original.contains("ghp_Samp"));
            assert!(form.input == Input::Preview);
        }
    }

    // [queue.unsure] Claude Code reports its own question in words, without a secret in them.
    // Home shows those words unless the whole question may be shown.
    #[test]
    fn a_claude_question_offers_its_choices_or_leaves_the_reported_words() {
        let form = |text: &str| {
            let panel = read_question(ClaudeCode, &rows(text)).unwrap();
            Questions::form(1, (40, 100), &panel)
        };
        let shown = form(ASK).unwrap();
        assert!(shown.input == Input::Answers(vec!["Old".into(), "New".into()]));
        assert_eq!(
            shown.original,
            "Which parser should stay?\n\nOld\nUse the old one\n\nNew\nUse the new one"
        );
        let secret = "password=Xq7vTz9LmR2pWk4s";
        for hidden in [
            ASK.replace("the old one", secret),
            ASK.replace("Which parser", secret),
            ASK.replace(". New", &format!(". {secret}")),
            // A key in a row of its own, and one that goes on in the row below.
            ASK.replace("Use the new one", "ghp_Sample1Sample"),
            ASK.replace("Use the new one", "Use ghp_Samp\n       le1Sample"),
            ASK.replace("  Which parser", "  │ Which ghp_Samp\n  │ le1Sample"),
            // In one line with the rows below, this password looks like `list[2]`.
            ASK.replace("Which parser", "Which password=hunter[2sample")
                .replace("the new one", "the [new] one"),
            // The name of a secret at the end of a row, and its value in the next one.
            ASK.replace(
                "New\n       Use the new one",
                "--password\n       hunter2sample",
            ),
            ASK.replace(". New", &format!(". {}", "新".repeat(400))),
        ] {
            assert!(form(&hidden).is_none(), "{hidden}");
        }
    }

    // [queue.person-answers] [queue.changed]
    #[test]
    fn an_answer_to_claude_follows_the_pointer_and_stops_at_any_change() {
        let mut live = offer_to(ClaudeCode, ASK, Value::Choice(2));
        let read = |text: &str| read_question(ClaudeCode, &rows(text));
        assert!(
            live.step(read(ASK).as_ref(), ClaudeCode, &[]) == Step::Move(FolderStep::MoveDown, 2)
        );
        live.phase = Phase::Moving(2);
        assert!(live.step(read(ASK).as_ref(), ClaudeCode, &[]) == Step::Wait);
        let moved = ASK.replace("❯ 1.", "  1.").replace("    2.", "  ❯ 2.");
        assert!(live.step(read(&moved).as_ref(), ClaudeCode, &[]) == Step::Enter);
        for changed in [
            moved.replace("the new one", "the newest one"),
            moved.replace("Which parser", "Which lexer"),
            moved.replace("❯ 2.", "  2.").replace("    3.", "  ❯ 3."),
            // The client would send this draft along with the choice.
            moved.replace("Type something else", "a private note"),
        ] {
            let shown = read(&changed);
            assert!(
                live.step(shown.as_ref(), ClaudeCode, &[]) == Step::Stop,
                "{changed}"
            );
        }
        // There is no key for words of the person's own.
        for value in [Value::Choice(3), Value::Text("Neither".into())] {
            let live = offer_to(ClaudeCode, ASK, value);
            assert!(live.step(read(ASK).as_ref(), ClaudeCode, &[]) == Step::Stop);
        }
    }

    // [queue.answer-once] Claude Code can ask several questions in one message. The next one
    // takes the place of the answered one at once.
    #[test]
    fn the_next_claude_question_confirms_the_answer_before_it() {
        let live = offer_to(ClaudeCode, ASK, Value::Choice(2));
        let shown = |text: &str| live.advanced(&read_question(ClaudeCode, &rows(text)).unwrap());
        assert!(shown(&ASK.replace("Which parser", "Which test")));
        assert!(shown(&ASK.replace("the old one", "the older one")));
        // The arrow key alone, a lost Enter, and the same question once more look like this.
        assert!(!shown(
            &ASK.replace("❯ 1.", "  1.").replace("    2.", "  ❯ 2.")
        ));
        assert!(!shown(ASK));
    }

    #[test]
    fn submitting_a_queued_answer_leaves_one_fewer_question() {
        let first = "1 of 2\nWhich target?\n\n› 1. Desktop\n  2. Phone\n  3. Other\n\nenter submit   ⌃] skip   ⇧→ main prompt   ⇧← next question";
        let last = "• Queued follow-up inputs\n\nWhat date?\n\nType your answer\n\nenter submit   ⌃] skip   ⇧→ main prompt";
        let live = offer(first, Value::Choice(2));
        let three = offer(&first.replace("1 of 2", "1 of 3"), Value::Choice(2));
        let current = read_question(Codex, &rows(last)).unwrap();
        assert!(live.advanced(&current));
        assert!(three.advanced(&live.panel));
        assert!(!three.advanced(&current));
        assert!(!live.advanced(&live.panel));
        assert!(!live.advanced(&three.panel));
        // Navigation in the same queue and a title beginning with a
        // number are not receipts.
        assert!(!live.advanced(&offer(OTHER, Value::Choice(1)).panel));
        let numbered = last.replace("What date?", "2027 or later?");
        let numbered = read_question(Codex, &rows(&numbered)).unwrap();
        assert!(!offer(last, Value::Text("Today".into())).advanced(&numbered));
    }

    // [queue.changed] A year and a full stop do not start the options.
    #[test]
    fn a_scroll_checks_the_rest_of_a_numbered_prompt() {
        for (header, footer) in [
            ("2 of 2", "enter submit ⌃] skip option 1/4 ⇧→ prev question"),
            (
                "Question 1/1 (1 unanswered)",
                "option 1/4 | tab to add notes | enter to submit answer | esc to interrupt",
            ),
        ] {
            let list =
                format!("{header}\n2027 release. Which color?\n› 1. Red\n  2. Blue\n{footer}");
            let live = offer(&list, Value::Choice(2));
            let next = list
                .replace("› 1.", "  1.")
                .replace("  2.", "› 2.")
                .replace("1/4", "2/4");
            let arrived = |s: &str| live.scrolled(&read_question(Codex, &rows(s)).unwrap(), 2);
            assert!(arrived(&next), "{header}");
            assert!(!arrived(&next.replace("color", "target")), "{header}");
        }
    }

    // [queue.changed] Returning from a write-in must land on the same prompt.
    #[test]
    fn returning_to_choices_checks_the_rest_of_a_numbered_prompt() {
        let draft = "2027 release. Which size?\n\n    1. Large\n  › 2. private\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
        let live = offer(draft, Value::Choice(1));
        let next = draft
            .replace("    1.", "  › 1.")
            .replace("  › 2.", "    2.");
        let arrived = |s: &str| live.recovered(&read_question(Codex, &rows(s)).unwrap());
        assert!(arrived(&next));
        assert!(!arrived(&next.replace("size", "target")));
    }

    #[test]
    fn a_scroll_has_no_submit_and_waits_for_its_own_cursor() {
        let q = "2 of 2\nPick a color\n› 1. Red\n  2. Blue\nf9 submit ⌃] skip option 1/4 ⇧→ prev question";
        let live = offer(q, Value::Choice(2));
        assert!(live.panel.submit == Submit::F9);
        let form = Questions::form(1, (40, 100), &live.panel).unwrap();
        assert!(matches!(form.input, Input::Menu { answers: 1, .. }));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Scroll(FolderStep::MoveDown, 2)
        ));
        let after = q
            .replace("› 1.", "  1.")
            .replace("  2.", "› 2.")
            .replace("1/4", "2/4");
        let arrival = |s: &str| live.scrolled(&read_question(Codex, &rows(s)).unwrap(), 2);
        assert!(arrival(&after));
        assert!(!arrival(q));
        assert!(!arrival(&after.replace("color", "target")));
        assert!(!arrival(&after.replace("f9", "enter")));
        let choose = offer(&after, Value::Choice(1));
        assert!(matches!(
            choose.step(Some(&choose.panel), Codex, &[]),
            Step::Enter
        ));
    }

    // [queue.first] An option can be a second step, even in a menu
    // that fits in full and has no scroll buttons.
    #[test]
    fn a_codex_menu_that_can_open_an_editor_or_go_back_is_not_answer_only() {
        let input = |text: &str| {
            let live = offer(text, Value::Choice(1));
            Questions::form(1, live.owner.size, &live.panel)
                .unwrap()
                .input
        };
        for label in ["None of the above", "Go back", "Show question"] {
            assert!(matches!(
                input(&Q.replace("Phone", label)),
                Input::Answers(_)
            ));
        }
        let notes = Q.replace(
            "Phone",
            "None of the above  Optionally, add details in notes (tab)",
        );
        let confirm = "Submit with unanswered questions?\n› 1. Submit\n  2. Go back\nPress enter to confirm or esc to go back";
        for text in [
            &notes[..],
            &notes.replace("add details", "add\n                         details"),
            confirm,
        ] {
            assert!(
                matches!(input(text), Input::Menu { answers: 1, .. }),
                "{text}"
            );
        }
    }

    #[test]
    fn selecting_the_codex_write_in_row_opens_notes_on_the_same_question() {
        let text = Q.replace(
            "2. Phone",
            "2. None of the above  Optionally, add details in notes (tab)",
        );
        let live = offer(&text, Value::Choice(2));
        let notes = text
            .replace(
                "tab to add notes | enter to submit answer | esc to interrupt",
                "› Add notes\ntab or esc to clear notes | enter to submit answer",
            )
            .replace("› 1.", "  1.")
            .replace("  2.", "› 2.");
        let opens = |s: &str| live.advanced(&read_question(Codex, &rows(s)).unwrap());
        assert!(opens(&notes));
        let window = text
            .replace("› 1.", "  1.")
            .replace("  2.", "› 2.")
            .replace("tab to add notes", "option 2/2 | tab to add notes");
        let last = offer(&window, Value::Choice(1));
        let menu = Questions::form(1, last.owner.size, &last.panel).unwrap();
        assert!(matches!(menu.input, Input::Menu { answers: 0, .. }));
        let opened = read_question(Codex, &rows(&notes)).unwrap();
        assert!(last.advanced(&opened));
        assert!(!offer(&window, Value::Choice(2)).advanced(&opened));
        assert!(!opens(&notes.replace("Desktop", "Watch")));
        assert!(!opens(&notes.replace("target", "platform")));
        assert!(!opens(
            &notes.replace("› 2.", "  2.").replace("  1.", "› 1.")
        ));
    }

    // [queue.unsure] The last option opens an editor. A numbered example
    // must never turn it into a final answer, or do the reverse.
    #[test]
    fn notes_open_on_the_option_and_never_on_a_number_in_the_prompt() {
        let prompt =
            "  Question 1/1 (1 unanswered)\n  Which target?\n\n  1. Read it\n  2. Compare it";
        let hint = "None of the above  Optionally, add details in notes (tab)";
        let menu = format!(
            "{prompt}\n\n  › 1. Desktop\n    2. {hint}\n\n  tab to add notes | enter to submit answer | esc to interrupt"
        );
        let live = offer(&menu, Value::Choice(2));
        let form = Questions::form(1, live.owner.size, &live.panel).unwrap();
        assert!(matches!(form.input, Input::Menu { answers: 1, .. }));

        let notes = format!(
            "{prompt}\n\n    1. Desktop\n  › 2. {hint}\n  ────────\n  › Add notes\n  ────────\n  tab or esc to clear notes | enter to submit answer"
        );
        let opened = read_question(Codex, &rows(&notes)).unwrap();
        assert!(live.advanced(&opened));
        let form = Questions::form(2, live.owner.size, &opened).unwrap();
        assert!(matches!(form.input, Input::WithOther(_)));
        for changed in ["Compare it", "Desktop"] {
            let other = notes.replace(changed, "Changed");
            assert!(!live.advanced(&read_question(Codex, &rows(&other)).unwrap()));
        }

        let mut writing = offer(&notes, Value::Text("Try both".into()));
        writing.phase = Phase::Typing;
        let echo = notes.replace("Add notes", "Try both");
        assert!(matches!(
            writing.step(None, Codex, &rows(&echo)),
            Step::Enter
        ));
        let changed = echo.replace("Desktop", "Watch");
        assert!(matches!(
            writing.step(None, Codex, &rows(&changed)),
            Step::Stop
        ));

        let ordinary = menu.replace(hint, "Phone").replace("Compare it", hint);
        let plain = offer(&ordinary, Value::Choice(2));
        let form = Questions::form(3, plain.owner.size, &plain.panel).unwrap();
        assert!(matches!(form.input, Input::Answers(_)));
        assert!(!plain.advanced(&opened));
    }

    // [queue.changed] An incomplete page can request a redraw only.
    // Opening notes is confirmed against the full question after redraw.
    #[test]
    fn a_partial_prompt_cannot_confirm_or_submit_the_write_in() {
        let page = "  page 1/2 · Q1/1\n  Which target?\n\n  › 1. Desktop\n    2. Phone\n\n  ⌥pgup/⌥pgdn to page\n  tab to add notes\n  enter to submit answer\n  esc to interrupt";
        let expand = offer(page, Value::Choice(1));
        let full = read_question(Codex, &rows(Q)).unwrap();
        let limit = Questions::form(1, (80, 200), &expand.panel).unwrap();
        assert!(matches!(limit.input, Input::InPane));
        assert!(!limit.accepts(&Value::Choice(1)));
        assert!(matches!(
            expand.step(Some(&expand.panel), Codex, &[]),
            Step::Recover(Recovery::Expand)
        ));
        assert!(expand.recovered(&full));
        assert!(matches!(expand.step(Some(&full), Codex, &[]), Step::Stop));
        let changed = read_question(Codex, &rows(&page.replace("Phone", "Tablet"))).unwrap();
        assert!(matches!(
            expand.step(Some(&changed), Codex, &[]),
            Step::Stop
        ));

        let menu = Q.replace("Which target?", "Which target?\nWhich build?")
            .replace("2. Phone", "2. None of the above  Optionally,\n                          add details in notes (tab)");
        let live = offer(&menu, Value::Choice(2));
        assert!(!live.advanced(&expand.panel));
        let wide = menu
            .replace("Which target?\nWhich build?", "Which target? Which build?")
            .replace(",\n                          add", ", add")
            .replace("› 1.", "  1.")
            .replace("  2.", "› 2.")
            .replace(
                "tab to add notes | enter to submit answer | esc to interrupt",
                "› Add notes\ntab or esc to clear notes | enter to submit answer",
            );
        let opens = |s: &str| live.opened_notes(&read_question(Codex, &rows(s)).unwrap(), true);
        assert!(opens(&wide));
        for change in ["Desktop", "Which build?", "above"] {
            assert!(!opens(&wide.replace(change, "Changed")));
        }
    }

    // [queue.changed] Moving to the next question can change both
    // counters. Paging through this question does not answer it.
    #[test]
    fn the_next_question_can_begin_with_a_partial_page() {
        let question = Q.replace("1/1 (1", "1/2 (2");
        let live = offer(&question, Value::Choice(1));
        let next = "  page 1/3 · Q2/2\n  Which parser?\n\n  › 1. Old\n    2. New\n\n  ⌥pgup/⌥pgdn to page\n  tab to add notes\n  enter to submit all\n  ←/→ to navigate questions\n  esc to interrupt";
        for (header, control) in [
            ("page 1/3 · Q2/2", "  ⌥pgup/⌥pgdn to page\n"),
            ("Question 2/2 (1 unanswered) · page 1/3 (⌥pgup/⌥pgdn)", ""),
        ] {
            let frame = next
                .replace("page 1/3 · Q2/2", header)
                .replace("  ⌥pgup/⌥pgdn to page\n", control);
            let advances = |s: &str| live.advanced(&read_question(Codex, &rows(s)).unwrap());
            assert!(advances(&frame));
            assert!(!advances(
                &frame.replace("2/2", "1/2").replace("1/3", "2/3")
            ));
            assert!(!advances(&frame.replace("2/2", "2/3")));
        }
    }

    // [queue.changed] Expanding a scrolled menu reveals options above
    // the ones we saw. The prompt and every visible option still count.
    #[test]
    fn notes_after_expansion_keep_the_whole_visible_menu() {
        let hint = "None of the above  Optionally, add details in notes (tab)";
        let heading = "  Question 1/1 (1 unanswered)\n  Which target?\n\n  1. Compare\n  2. Choose";
        let window = format!(
            "{heading}\n\n    2. Phone\n  › 3. {hint}\n\n  option 3/3 | tab to add notes\n  enter to submit answer\n  esc to interrupt"
        );
        let wide = format!(
            "{heading}\n\n    1. Desktop\n    2. Phone\n  › 3. {hint}\n  ───────────\n  › Add notes\n  ───────────\n  tab or esc to clear notes | enter to submit answer"
        );
        let live = offer(&window, Value::Choice(1));
        let opened = |s: &str| live.opened_notes(&read_question(Codex, &rows(s)).unwrap(), true);
        assert!(opened(&wide));
        for text in ["Compare", "Phone", "above"] {
            assert!(!opened(&wide.replace(text, "Changed")));
        }
        let narrow = window.replace("    2. Phone\n", "");
        let single = offer(&narrow, Value::Choice(1));
        assert!(single.opened_notes(&read_question(Codex, &rows(&wide)).unwrap(), true));
        assert!(!single.opened_notes(&read_question(Codex, &rows(&wide)).unwrap(), false));
    }

    #[test]
    fn a_narrow_pane_must_echo_every_word_before_submit() {
        let empty = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. Desktop\n  2. Phone\n› Add notes\ntab or esc to clear notes\nenter to submit answer";
        let note = "The plan for the project is to take 猫 home and then test the new release";
        let mut live = offer(empty, Value::Text(note.into()));
        live.owner.size = (24, 40);
        assert!(echo_fits(note, &live.panel, live.owner.size));
        assert!(!echo_fits(&"猫".repeat(1000), &live.panel, live.owner.size));
        live.phase = Phase::Typing;
        let after=empty.replace("› Add notes","  › The plan for the project is to\n    take 猫 home and then test the\n    new release");
        let enters = |s: &str| matches!(live.step(None, Codex, &rows(s)), Step::Enter);
        assert!(enters(&after));
        assert!(!enters(&after.replace("new release", "new")));
        assert!(!enters(&after.replace("猫", "犬")));
        assert!(!enters(&after.replace("Desktop", "Tablet")));
        assert!(!enters(&after.replace("    take", "  take")));
    }

    // [queue.answer-once] A continuation can look like a page number.
    #[test]
    fn a_wrapped_note_can_refer_to_another_question() {
        let empty = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. Desktop\n  2. Phone\n› Add notes\ntab or esc to clear notes\nenter to submit answer";
        let note = "The plan for the project is to Question 1/2 next";
        let mut live = offer(empty, Value::Text(note.into()));
        live.owner.size = (24, 40);
        live.phase = Phase::Typing;
        let echoed = empty.replace(
            "› Add notes",
            "  › The plan for the project is to\n    Question 1/2 next",
        );
        let enters = |s: &str| matches!(live.step(None, Codex, &rows(s)), Step::Enter);
        assert!(enters(&echoed));
        assert!(!enters(&echoed.replace("1/2", "2/2")));
        assert!(!enters(&echoed.replace("Which target?", "Which file?")));
    }

    // [queue.answer-once] A separate text field can be inset on redraw.
    // This changes neither the question nor how much text must match.
    #[test]
    fn a_wrapped_answer_can_move_inside_the_question_margin() {
        for margin in ["", "  "] {
            let empty = format!(
                "{margin}Question 1/1 (1 unanswered)\n{margin}Which name?\n{margin}› Type your answer (optional)\n{margin}enter to submit answer | esc to interrupt"
            );
            let mut live = offer(
                &empty,
                Value::Text("The longer name of the mountain trail".into()),
            );
            live.owner.size = (24, 40);
            live.phase = Phase::Typing;
            let after = empty.replace(
                "› Type your answer (optional)",
                &format!("  › The longer name of the mountain\n{margin}    trail"),
            );
            let enters = |s: &str| matches!(live.step(None, Codex, &rows(s)), Step::Enter);
            assert!(enters(&after));
            assert!(!enters(&after.replace("Which name?", "Which trail?")));
            assert!(!enters(&after.replace("trail", "trai")));
            assert!(!enters(&after.replace("    trail", "   trail")));
        }
    }

    #[test]
    fn repeated_words_cannot_steal_the_start_of_an_echo() {
        let mut lines =
            rows("  Which?\n  Use staging before rollout and\n  Use staging\n  enter submit");
        assert!(restore_echo(
            Kind::Async,
            &mut lines,
            "",
            "Use staging before rollout and Use staging",
            "Type your answer"
        ));
        assert_eq!(lines, rows("  Which?\n  Type your answer\n  enter submit"));
        let mut ambiguous = rows("  one\n  one\n  enter submit");
        assert!(!restore_echo(
            Kind::Async,
            &mut ambiguous,
            "",
            "one",
            "Type your answer"
        ));
    }

    #[test]
    fn notes_must_echo_beside_the_selected_choice() {
        let q = Q.replace(
            "tab to add notes | enter to submit answer | esc to interrupt",
            "› Add notes\ntab or esc to clear notes | enter to submit answer",
        );
        let mut live = offer(&q, Value::Text("Test both".into()));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Write("Test both")
        ));
        live.phase = Phase::Typing;
        let after = q.replace("Add notes", "Test both");
        let repeated = format!("› Test both\n\n{after}");
        assert!(matches!(
            live.step(None, Codex, &rows(&repeated)),
            Step::Enter
        ));
        assert!(matches!(live.step(None, Codex, &rows(&after)), Step::Enter));
        assert!(matches!(
            live.step(None, Codex, &rows(&after.replace("Desktop", "Laptop"))),
            Step::Stop
        ));
    }

    #[test]
    fn navigation_waits_for_the_requested_position_and_cancels_on_change() {
        let mut live = offer(Q, Value::Choice(2));
        let after = Q.replace("› 1.", "  1.").replace("  2.", "› 2.");
        let step = |live: &Offered, s: &str| {
            let lines = rows(s);
            matches!(
                live.step(read_question(Codex, &lines).as_ref(), Codex, &lines),
                Step::Stop
            )
        };
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Move(FolderStep::MoveDown, 2)
        ));
        assert!(step(&live, &after));
        live.phase = Phase::Moving(2);
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Wait
        ));
        assert!(step(&live, &after.replace("target", "platform")));
        assert!(step(&live, &after.replace("Phone", "Watch")));
        assert!(step(&live, &after.replace("enter to", "f9 to")));
        let lines = rows(&after);
        assert!(matches!(
            live.step(read_question(Codex, &lines).as_ref(), Codex, &lines),
            Step::Enter
        ));
    }

    // [queue.answer-once] Codex indents the whole menu, including the
    // pointer. A write-in moves that pointer to the last option.
    #[test]
    fn an_indented_codex_write_in_confirms_only_the_complete_answer() {
        let before = "  1 of 3\n  Which size?\n\n  › 1. Small\n    2. Large\n    3. Other\n\n  enter submit   ⌃] skip   ⇧→ main prompt   ⇧← next question";
        let reply = "Use the size of the first image and keep the margins";
        let mut live = offer(before, Value::Text(reply.into()));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Write(text) if text == reply
        ));
        live.phase = Phase::Typing;
        let echoed = before
            .replace("› 1.", "  1.")
            .replace("    3. Other", &format!("  › 3. {reply}"));
        let enters = |screen: &str| {
            let lines = rows(screen);
            matches!(
                live.step(read_question(Codex, &lines).as_ref(), Codex, &lines),
                Step::Enter
            )
        };
        assert!(enters(&echoed));
        assert!(enters(&echoed.replace(" and keep", "\n       and keep")));
        assert!(!enters(&echoed.replace(" margins", "")));
        assert!(!enters(&echoed.replace("Large", "Medium")));
        assert!(!enters(&echoed.replace("1 of 3", "2 of 3")));
        assert!(!enters(&echoed.replace("  › 3.", "› 3.")));
    }

    #[test]
    fn other_requires_a_distinct_exact_echo_and_never_selects_a_named_other() {
        let mut live = offer(OTHER, Value::Text("Tablet".into()));
        assert!(matches!(
            live.step(Some(&live.panel), Codex, &[]),
            Step::Write("Tablet")
        ));
        live.phase = Phase::Typing;
        let after = OTHER
            .replace("› 1.", "  1.")
            .replace("  2. Other (write an answer)", "› 2. Tablet");
        for (s, ok) in [
            (after.clone(), true),
            (after.replace("Tablet", "Table"), false),
            (after.replace("target", "format"), false),
            (after.replace("›", " "), false),
        ] {
            let lines = rows(&s);
            assert_eq!(
                matches!(
                    live.step(read_question(Codex, &lines).as_ref(), Codex, &lines),
                    Step::Enter
                ),
                ok
            );
        }
    }
}
