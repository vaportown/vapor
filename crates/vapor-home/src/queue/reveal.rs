// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.next] Opening an editor keeps the current place in the list.
//! Codex can withdraw the preview and publish a new item for the editor.

use super::*;
use vapor_proto::home::{Client, EDIT_DRAFT, REVEAL_QUESTION};

pub(super) const OPENING: &str = "Opening question…";

#[derive(Clone, Copy)]
pub enum QuestionStatus {
    Opening,
    Failed(&'static str),
}

impl QuestionStatus {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Opening => OPENING,
            Self::Failed(message) => message,
        }
    }
}

pub(crate) fn codex_question(need: &Need) -> bool {
    (need.kind == NeedKind::Question || suspended_form(need))
        && need.client == Some(Client::Codex)
        // A product decision can also get a question-pane version while
        // the person edits an answer. It cannot replace a Codex preview.
        && need.decision.is_none()
        && need.seen.starts_with("question-")
        && !need.care
        && !need.unchecked
}

// [queue.show-all] The terminal's printed choices look tappable.
// Show the buttons alone when they carry every word of the choices.
pub(crate) fn display_text(need: &Need) -> &str {
    if codex_question(need)
        && let Reply::One { answers } = &need.reply
        && !answers.is_empty()
        && answers
            .iter()
            .all(|a| !a.opens && a.covers.is_none() && (a.id.starts_with("pick-") || a.id == OTHER))
    {
        let labels = answers
            .iter()
            .map(|a| if a.id == OTHER { "Other" } else { &a.label });
        if let Some(prompt) = vapor_vt::question::prompt_above_buttons(&need.text, labels) {
            return prompt;
        }
    }
    terminal_prompt(need).unwrap_or(&need.text)
}

// The terminal readers separate the prompt from the menu with a blank
// line. Claude also leaves a blank line between options. A description,
// a continuation, or a different order keeps the whole panel intact.
fn terminal_prompt(need: &Need) -> Option<&str> {
    if need.kind != NeedKind::Question
        || need.care
        || need.unchecked
        || need.session.is_none()
        || need.id.starts_with("native-")
    {
        return None;
    }
    let many = matches!(need.reply, Reply::Several { .. });
    // Hooks and direct asks supply a prompt without a terminal menu.
    // Claude's choice-only panel also has numbered picks, but no write-in.
    let native = vapor_proto::below::terminal_answers(need);
    let separator = match need.client? {
        Client::Claude if native || !many && need.seen.starts_with("question-") => "\n\n",
        Client::Antigravity | Client::Grok if native => "\n",
        _ => return None,
    };
    let mut prompt = need.text.as_str();
    let answers = answers(need);
    for (i, answer) in answers.iter().enumerate().rev() {
        if answer.opens || answer.covers.is_some() {
            return None;
        }
        if native
            && i > 0
            && i + 1 == answers.len()
            && matches!(answer.id.as_str(), OTHER | EDIT_DRAFT)
        {
            continue;
        }
        let (number, expected) = if many {
            (answer.id.as_str(), i)
        } else {
            (answer.id.strip_prefix("pick-")?, i + 1)
        };
        if number.parse::<usize>() != Ok(expected)
            || answer.label.trim().is_empty()
            || answer.label.contains(['\r', '\n'])
        {
            return None;
        }
        prompt = prompt
            .strip_suffix(&answer.label)?
            .strip_suffix(if i == 0 { "\n\n" } else { separator })?;
    }
    (!answers.is_empty() && !prompt.trim().is_empty()).then_some(prompt)
}

#[derive(Debug)]
pub(super) struct Revealing {
    preview: Box<Need>,
    /// A refusal ends the wait, but a late editor can still replace
    /// this preview while the person keeps it selected.
    pub(super) until: Option<Secs>,
}

impl Revealing {
    fn matches(&self, n: &Need) -> bool {
        self.preview.id == n.id && self.preview.seen == n.seen
    }

    // On withdrawal the daemon can publish the underlying notification
    // once before it has another form. The retained preview fills its row.
    pub(super) fn replaces(&self, n: &Need) -> bool {
        self.preview.id == n.id
            && self.preview.session == n.session
            && n.kind == NeedKind::CheckSession
            && n.reply == Reply::Pane
            && !suspended_form(n)
    }
}

// [queue.person-answers] An answer can also say "Show question".
// Only the dedicated shortcut on a live queue can open an editor.
pub(crate) fn reveal_button(need: &Need, now: Secs) -> Option<Tap> {
    let Reply::One { answers } = &need.reply else {
        return None;
    };
    let [button] = answers.as_slice() else {
        return None;
    };
    (need.queued_question()
        && !need.care
        && !need.unchecked
        && !need.failed
        && need.held.is_none()
        && need.until.is_none_or(|until| now < until)
        && button.id == REVEAL_QUESTION
        && button.covers.is_none()
        && !button.opens)
        .then(|| Tap(target(Choice::Answer(0), need)))
}

impl Queue {
    pub(super) fn revealing(&self, cx: &Cx) -> Option<&Revealing> {
        self.revealing
            .as_ref()
            .filter(|r| r.until.is_some_and(|until| cx.now < until))
    }

    pub(super) fn between_forms(&self, home: &Home, cx: &Cx) -> bool {
        self.revealing(cx)
            .is_some_and(|r| !home.needs.iter().any(|n| r.matches(n)))
    }

    // Keep the same title, place, and count while the preview is
    // missing. Only the live list can accept a gesture.
    pub(super) fn displayed<'a>(&'a self, home: &'a Home, cx: &Cx) -> (Vec<&'a Need>, usize) {
        let mut items = self.items(home, cx);
        let mut selected = self.current(&items);
        if let Some(r) = self.revealing(cx)
            && !items.iter().any(|n| r.matches(n))
        {
            selected = self.index.min(items.len());
            items.insert(selected, &r.preview);
        }
        (items, selected)
    }

    pub(super) fn opening_rows(need: &Need, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut lines = open_title(need, home, cx, 2);
        lines[0].marked = cx.focused;
        lines.extend(request_rows(need, cx.width.into()).into_iter().take(START));
        lines.push(row(need, Piece::new(Tone::Dim, OPENING)));
        for line in &mut lines {
            line.tap = None;
        }
        lines
    }

    pub(super) fn opening_question(&self, need: &Need, cx: &Cx) -> bool {
        self.revealing(cx).is_some_and(|r| r.matches(need))
            || (need.queued_question() || need.kind == NeedKind::Question && need.question_menu())
                && matches!(&need.reply, Reply::One { answers } if answers.is_empty())
    }

    // [queue.changed] A refusal belongs to the shortcut that failed.
    // A session link can replace it even before the version changes.
    pub(super) fn question_status(&self, need: &Need, cx: &Cx) -> Option<QuestionStatus> {
        if self.opening_question(need, cx) {
            return Some(QuestionStatus::Opening);
        }
        let r = self.revealing.as_ref()?;
        if r.until.is_some()
            || !r.matches(need)
            || need.kind != NeedKind::Question
            || !matches!(need.reply, Reply::One { .. })
        {
            return None;
        }
        Some(QuestionStatus::Failed(if need.question_menu() {
            "The question didn’t update."
        } else {
            "Couldn’t open the question."
        }))
    }

    pub(super) fn reveal(
        &mut self,
        version: &(String, String),
        home: &Home,
        cx: &Cx,
    ) -> Option<HomeRequest> {
        if self.below
            || self.writing
            || self.reading.is_some()
            || self.finished().is_some()
            || self.revealing(cx).is_some()
            || self.is_busy()
            || self.on.is_some()
        {
            return None;
        }
        let items = self.items(home, cx);
        let index = self.current(&items);
        let need = *items.get(index)?;
        if !is(need, version) {
            return None;
        }
        reveal_button(need, cx.now)?;
        if !self.is_at(need) {
            self.stand(index, home, cx);
        }
        self.open_question(need, REVEAL_QUESTION, cx)
    }

    pub(super) fn open_question(
        &mut self,
        need: &Need,
        control: &str,
        cx: &Cx,
    ) -> Option<HomeRequest> {
        if self.opening_question(need, cx) || need.session.is_none() {
            return None;
        }
        // Keep a read-only copy across a gap in the feed. There must
        // never be an actionable shortcut on a retired version.
        let mut preview = Box::new(need.clone());
        preview.reply = Reply::One { answers: vec![] };
        self.revealing = Some(Revealing {
            preview,
            until: Some(cx.now + HIDE),
        });
        self.on = None;
        self.neutral = Some(version(need));
        Some(HomeRequest::Answer {
            need: need.id.clone(),
            seen: need.seen.clone(),
            given: Given::One(control.into()),
        })
    }

    // [queue.changed] Only the highlight follows the unique live
    // form in that session. Never carry a choice or a draft with it.
    pub(super) fn follow_question(&mut self, items: &[&Need], home: &Home, cx: &Cx) -> bool {
        let Some(r) = &self.revealing else {
            return false;
        };
        let preview = items.iter().position(|n| r.matches(n));
        // A clipped prompt can come back as a pane-only preview.
        // Its Open button is the way to finish in that session.
        let mut editors = items
            .iter()
            .enumerate()
            .filter(|(_, n)| n.session == r.preview.session && codex_question(n));
        if preview.is_none()
            && let Some((index, _)) = editors.next()
            && editors.next().is_none()
        {
            self.stand(index, home, cx);
            self.neutral = self.at.clone();
            self.writing = false;
        } else if let Some(index) = preview.or_else(|| items.iter().position(|n| r.replaces(n))) {
            // After a timeout the original notification can offer Open
            // under its own version. Keep following it until the person
            // moves or the editor replaces it. Retire any old button.
            if self.is_at(items[index]) {
                self.index = index;
            } else {
                let attempt = self.revealing.take();
                self.replace_selection(index, home, cx);
                self.revealing = attempt;
            }
        } else if self.revealing(cx).is_none() {
            // Without a live preview or its replacement the position
            // is free again. Never wait indefinitely across a gap.
            self.revealing = None;
            return false;
        }
        true
    }

    pub(super) fn reveal_reply(&mut self, need: &str, seen: &str, reply: &HomeReply) {
        if let HomeReply::Refused { .. } = reply
            && let Some(r) = &mut self.revealing
            && r.preview.id == need
            && r.preview.seen == seen
        {
            r.until = None;
        }
    }
}
