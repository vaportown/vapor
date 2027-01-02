// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] A question for the agent and a comparison are separate
//! from the person's answer. Neither can choose, tick, or submit an answer.

use super::*;
use crate::pictures::Preview;
use vapor_proto::home::DECISION_INFO_CHARS;

mod panel;

type Revision = (String, String);

#[derive(Default)]
pub(super) struct Decisions {
    panel: Option<(Revision, Panel)>,
    drafts: HashMap<Revision, Draft>,
}

impl std::fmt::Debug for Decisions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decisions")
            .field("open", &self.open())
            .field("drafts", &self.drafts.len())
            .finish()
    }
}

enum Panel {
    Question,
    Loading,
    Text,
    Failed,
    Images { pair: [Preview; 2], view: View },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Both,
    Before,
    After,
}

#[derive(Default)]
struct Draft {
    field: Field,
    sent: bool,
}

pub(super) fn allowed(need: &Need) -> bool {
    let seen = need.review_seen();
    need.decision.is_some()
        && need.kind == NeedKind::Question
        && !need.care
        && !need.unchecked
        && !need.failed
        && !need.id.is_empty()
        && !seen.is_empty()
        && !seen.starts_with("question-")
        && !seen.starts_with("permission-")
        && (matches!(&need.reply, Reply::One { answers } if answers.iter().all(|a| !a.opens && a.covers.is_none()))
            || need.waiting_for_info() && need.reply == Reply::Pane)
}

/// [queue.show-all] A choice can say "Request info" or "Open". Keep its
/// number on wrapped rows too, since scrolling can hide the first row.
pub(super) fn answer_rows(index: usize, words: &str, width: usize) -> Vec<String> {
    let number = index + 1;
    let first = format!("{number}. ");
    // Keep room for a double-width character, even in a sliver of a pane.
    if width < first.len() + 2 {
        return wrap(&format!("{first}{words}"), width, 2);
    }
    let mut rows = wrap(words, width - first.len(), 0);
    let next = format!("{number}↳ ");
    for (i, row) in rows.iter_mut().enumerate() {
        row.insert_str(0, if i == 0 { &first } else { &next });
    }
    rows
}

fn reviewing(need: &Need, revision: &Revision) -> bool {
    need.id == revision.0 && need.review_seen() == revision.1
}

fn target_for(need: &Need, action: &str) -> String {
    // The field looks for row: and open: within the first two words.
    format!("decision {action} {} {}", need.id, need.review_seen())
}

fn editor(cx: &Cx) -> Cx {
    Cx {
        rows: WRITTEN,
        ..*cx
    }
}

impl Decisions {
    pub(super) fn open(&self) -> bool {
        self.panel.is_some()
    }

    pub(super) fn comparing(&self) -> Option<&str> {
        match self.panel.as_ref()? {
            ((id, _), Panel::Loading | Panel::Images { .. }) => Some(id),
            _ => None,
        }
    }

    pub(super) fn close(&mut self) {
        self.panel = None;
    }

    pub(super) fn waiting(&self, need: &Need) -> bool {
        need.waiting_for_info()
            || need.decision.is_some()
                && self
                    .drafts
                    .get(&review_version(need))
                    .is_some_and(|d| d.sent)
    }

    pub(super) fn decorate(&self, shown: &mut Shown<'_>, below: bool, cx: &Cx) {
        let need = shown.need;
        let Some(decision) = &need.decision else {
            return;
        };
        let waiting = self.waiting(need);
        if waiting {
            // The reply can arrive before the updated feed. Protect this exact
            // revision on both sides of that interval, also below the session.
            shown
                .choices
                .retain(|c| !matches!(c, Choice::Answer(_) | Choice::Write | Choice::Send));
        }
        if !allowed(need) {
            return;
        }
        let note = if waiting {
            Some("Waiting for more information.")
        } else if below {
            Some("Open Home to review this decision.")
        } else {
            None
        };
        if let Some(note) = note {
            let words = wrap(note, cx.width.into(), 0);
            shown.text.splice(
                0..0,
                words
                    .into_iter()
                    .map(|text| row(need, Piece::new(Tone::Dim, text))),
            );
        }
        if !below {
            if !waiting {
                shown.choices.insert(0, Choice::RequestInfo);
            }
            if decision.comparison {
                shown.choices.insert(0, Choice::Compare);
            }
        }
    }

    pub(super) fn begin(&mut self, need: &Need, choice: Choice, cx: &Cx) -> Did {
        if !allowed(need) {
            return Did::Done;
        }
        let revision = review_version(need);
        let panel = match choice {
            Choice::Compare if cx.pictures => Panel::Loading,
            Choice::Compare => Panel::Text,
            Choice::RequestInfo if !self.waiting(need) => {
                self.drafts.entry(revision.clone()).or_default();
                Panel::Question
            }
            _ => return Did::Done,
        };
        let loading = matches!(panel, Panel::Loading);
        self.panel = Some((revision, panel));
        if loading {
            return ask(HomeRequest::Compare {
                need: need.id.clone(),
                seen: need.review_seen().to_owned(),
            });
        }
        Did::Done
    }

    pub(super) fn showing(&self, need: &Need) -> bool {
        self.panel
            .as_ref()
            .is_some_and(|(at, _)| reviewing(need, at))
    }

    fn current<'a>(&self, home: &'a Home) -> Option<&'a Need> {
        let (revision, panel) = self.panel.as_ref()?;
        let need = home
            .needs
            .iter()
            .find(|n| reviewing(n, revision) && allowed(n))?;
        let decision = need.decision.as_ref()?;
        match panel {
            Panel::Question => (!decision.requested).then_some(need),
            _ => decision.comparison.then_some(need),
        }
    }

    pub(super) fn changed(&mut self, home: &Home) {
        if self.current(home).is_none() {
            self.close();
        }
        self.drafts.retain(|revision, draft| {
            let Some(need) = home.needs.iter().find(|n| reviewing(n, revision)) else {
                return false;
            };
            // [screen.guard] Hide the field while offline. A reconnect can
            // restore its words only on the identical, live revision.
            if need.kind == NeedKind::CheckSession && need.reply == Reply::Pane {
                draft.sent = false;
                return !draft.field.is_empty();
            }
            allowed(need) && !need.waiting_for_info()
        });
    }

    pub(super) fn has_draft(&self) -> bool {
        self.drafts.values().any(|d| !d.field.is_empty())
    }

    pub(super) fn question(&self) -> Option<&Revision> {
        let (at, Panel::Question) = self.panel.as_ref()? else {
            return None;
        };
        Some(at)
    }

    pub(super) fn editing(&self) -> bool {
        self.question()
            .and_then(|at| self.drafts.get(at))
            .is_some_and(|d| !d.sent)
    }

    pub(super) fn field(&mut self) -> Option<&mut Field> {
        let (at, Panel::Question) = self.panel.as_ref()? else {
            return None;
        };
        let draft = self.drafts.get_mut(at)?;
        (!draft.sent).then_some(&mut draft.field)
    }

    pub(super) fn paste(&mut self, text: &str) -> Did {
        if let Some(field) = self.field()
            && !field.paste(text)
        {
            return Did::And(Then::Say(FULL.into()));
        }
        Did::Done
    }

    fn send(&mut self, need: &Need) -> Did {
        let Some(draft) = self.drafts.get_mut(&review_version(need)) else {
            return Did::Done;
        };
        if draft.sent || need.waiting_for_info() {
            return Did::Done;
        }
        let text = draft.field.text().trim();
        if text.is_empty() {
            return Did::And(Then::Say("Write a question first.".into()));
        }
        if text.chars().count() > DECISION_INFO_CHARS {
            return Did::And(Then::Say(format!(
                "Keep your question to {DECISION_INFO_CHARS} characters."
            )));
        }
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
        {
            return Did::And(Then::Say(
                "Remove control characters from your question.".into(),
            ));
        }
        draft.sent = true;
        ask(HomeRequest::RequestInfo {
            need: need.id.clone(),
            seen: need.review_seen().to_owned(),
            text: vapor_proto::home::AnswerDraft(text.to_owned()),
        })
    }

    pub(super) fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let Some(need) = self.current(home) else {
            self.close();
            return Did::Done;
        };
        if key == Key::plain(Code::Esc) {
            self.close();
        } else if self.editing() {
            if key == Key::plain(Code::Enter) {
                return self.send(need);
            }
            if let Some(field) = self.field() {
                field.key(key, &editor(cx));
            }
        } else if key == Key::plain(key.code)
            && let Some((_, Panel::Images { view, .. })) = &mut self.panel
        {
            match key.code {
                Code::Left => *view = View::Before,
                Code::Right => *view = View::After,
                Code::Enter => *view = View::Both,
                _ => {}
            }
        }
        Did::Done
    }

    pub(super) fn tap(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        let Some(need) = self.current(home) else {
            return Did::Done;
        };
        let Some(action) = tap
            .0
            .strip_prefix("decision ")
            .and_then(|tap| tap.strip_suffix(&format!(" {} {}", need.id, need.review_seen())))
        else {
            return Did::Done;
        };
        let code = match action {
            "back" => Code::Esc,
            "before" => Code::Left,
            "after" => Code::Right,
            "both" if !self.editing() => Code::Enter,
            "send" if self.editing() => Code::Enter,
            place => {
                if let Some(field) = self.field() {
                    field.tap(&Tap(place.into()), cell, &editor(cx));
                }
                return Did::Done;
            }
        };
        self.key(Key::plain(code), home, cx)
    }

    pub(super) fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home) -> Did {
        match to {
            HomeRequest::Compare { need, seen } => {
                if !self
                    .current(home)
                    .is_some_and(|n| &n.id == need && n.review_seen() == seen)
                {
                    return Did::Done;
                }
                let Some((_, panel @ Panel::Loading)) = &mut self.panel else {
                    return Did::Done;
                };
                let pair = match reply {
                    HomeReply::Comparison { images } => Preview::pair(*images),
                    _ => None,
                };
                *panel = match pair {
                    Some(pair) => Panel::Images {
                        pair,
                        view: View::Both,
                    },
                    None => Panel::Failed,
                };
            }
            HomeRequest::RequestInfo { need, seen, text } => {
                let revision = (need.clone(), seen.clone());
                let Some(draft) = self.drafts.get_mut(&revision) else {
                    return Did::Done;
                };
                if !draft.sent || draft.field.text().trim() != text.0 {
                    return Did::Done;
                }
                if reply == HomeReply::Done {
                    draft.field = Field::default();
                    if matches!(&self.panel, Some((at, Panel::Question)) if *at == revision) {
                        self.close();
                    }
                } else {
                    draft.sent = false;
                    if let HomeReply::Refused { say, .. } = reply {
                        return Did::And(Then::Say(say));
                    }
                }
            }
            _ => {}
        }
        Did::Done
    }
}
