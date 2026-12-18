// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Two separate decisions. First ask the helper, then read all changes
//! before confirming. Esc always returns to the original question.
use super::*;
use crate::{
    ui::{color, utc},
    wrapped::Wrapped,
};
use ratatui::{
    style::Style,
    text::{Line, Text},
};
use vapor_proto::{
    missions::edit::{Action, Field, Kind, Outcome, Reply, Request, Schedule},
    surface,
};

#[derive(Clone)]
enum Stage {
    Offer,
    Pending {
        request: Arc<Request>,
        review: Option<Reply>,
    },
    Review(Reply),
    Result(String),
}
#[derive(Clone, Copy, Default)]
struct Page {
    area: Rect,
    first: usize,
    last: usize,
    drawn: bool,
}

#[derive(Clone)]
pub(super) struct Flow {
    stage: Stage,
    page: Cell<Page>,
}

impl Flow {
    fn new(stage: Stage) -> Box<Self> {
        Box::new(Self {
            stage,
            page: Cell::default(),
        })
    }

    fn seen(&self) -> bool {
        let page = self.page.get();
        page.drawn && page.first == page.last
    }
    pub(super) fn scroll(&self, key: Key) {
        let mut page = self.page.get();
        if !page.drawn {
            return;
        }
        let step = usize::from(page.area.height.saturating_sub(1).max(1));
        let next = match key {
            Key::Up => page.first.saturating_sub(1),
            Key::Down => (page.first + 1).min(page.last),
            Key::PageUp => page.first.saturating_sub(step),
            Key::PageDown => (page.first + step).min(page.last),
            Key::Home => 0,
            _ => return,
        };
        if next != page.first {
            page.first = next;
            page.drawn = false;
            self.page.set(page);
        }
    }
}

fn fuel(n: u64) -> String {
    format!("{}.{:06}", n / 1_000_000, n % 1_000_000)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn report(message: &str, microfuel: u64) -> Stage {
    if microfuel == 0 {
        return Stage::Result(message.into());
    }
    Stage::Result(format!("Helper used {} fuel. {message}", fuel(microfuel)))
}

fn schedule_label(s: &Schedule, status: MissionStatus) -> String {
    let next = s
        .next_at_secs
        .map(|n| utc(n).map_or_else(|| format!("Unix {n}"), |v| format!("{v} UTC")));
    if status == MissionStatus::Paused {
        return next.map_or_else(
            || "Paused · no run".into(),
            |t| format!("Paused · no run\nSaved first time  {t}"),
        );
    }
    if let Some(t) = next {
        return format!("Next run  {t}");
    }
    if s.kind == Kind::Event {
        "Waiting for an event".into()
    } else {
        "No scheduled run".into()
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}
fn display(field: Field, value: &str) -> String {
    match field {
        Field::Title | Field::Instructions => quote(value),
        Field::DailyMicrofuel => value
            .parse()
            .map(|n| format!("{} fuel ({value} microfuel)", fuel(n)))
            .unwrap_or_default(),
        Field::IntervalSecs => format!("{value} seconds"),
    }
}
fn review(reply: &Reply) -> Vec<Line<'static>> {
    let Outcome::Proposal {
        status,
        schedule,
        changes,
        ..
    } = &reply.outcome
    else {
        return vec![];
    };
    let mut lines = vec![Line::raw(format!(
        "Helper used {} fuel · separate from Mission fuel",
        fuel(reply.microfuel)
    ))];
    lines.extend(
        schedule_label(schedule, *status)
            .lines()
            .map(|s| Line::raw(s.to_owned())),
    );
    for change in changes {
        let label = match change.field {
            Field::Title => "Title",
            Field::Instructions => "Instructions",
            Field::DailyMicrofuel => "Daily limit",
            Field::IntervalSecs => "Interval after the first run",
        };
        lines.extend([
            Line::raw(""),
            Line::styled(label, Style::new().fg(color(surface::ACCENT))),
            Line::raw(format!("Before  {}", display(change.field, &change.before))),
            Line::raw(format!("After   {}", display(change.field, &change.after))),
        ]);
    }
    lines
}

fn nonce() -> Option<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(bytes)))
}

// spec[impl mission.edit.chat]
impl TuiState {
    fn may_edit(&self) -> Option<(&Mission, &Question)> {
        let m = self.chat_target()?;
        let q = self.chat.question.as_ref()?;
        (self.allow_session_input
            && self.chat.focused
            && self.chat.pending.is_none()
            && q.matches(m)
            && (q.prompt.is_empty() || (q.valid() && Request::valid_prompt(&q.prompt)))
            && self.chat.blocked.as_ref() != Some(&q.prompt)
            && Schedule::for_mission(m).is_some()
            && m.brief.instructions.len() <= MAX_BYTES
            && self
                .missions
                .iter()
                .filter(|x| x.host == m.host && x.id == m.id)
                .count()
                == 1)
            .then_some((m, q))
    }
    pub(super) fn edit_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
        let Some(flow) = self.chat.edit.as_ref() else {
            if self
                .chat
                .question
                .as_ref()
                .is_some_and(|q| q.valid() && !Request::valid_prompt(&q.prompt))
            {
                self.chat.notice = Some("Remove hidden direction marks");
            } else if self.may_edit().is_some_and(|(_, q)| q.valid()) {
                self.chat.edit = Some(Flow::new(Stage::Offer))
            } else {
                self.chat.notice = Some("Review the Mission and draft first")
            }
            return None;
        };
        if key == Key::Esc {
            self.chat.notice = match &flow.stage {
                Stage::Pending {
                    review: Some(_), ..
                } => Some("Check Mission · Esc then r refresh"),
                Stage::Pending { .. } => Some("Preview closed · helper may still finish"),
                _ => None,
            };
            self.chat.edit = None;
            return None;
        }
        if mods.is_empty() {
            flow.scroll(key);
            return None;
        }
        if mods != Mods::CONTROL || !flow.seen() {
            return None;
        }
        let (m, q) = self.may_edit()?;
        let (action, request_id, review) = match (&flow.stage, key) {
            (Stage::Offer, Key::Char('p')) => (
                Action::Preview {
                    prompt: q.prompt.clone(),
                },
                nonce()?,
                None,
            ),
            (Stage::Review(reply), Key::Char('s')) => {
                reply.reviewed_brief(m)?;
                let Outcome::Proposal { proposal_id, .. } = &reply.outcome else {
                    return None;
                };
                (
                    Action::Apply {
                        proposal_id: proposal_id.clone(),
                    },
                    reply.request_id.clone(),
                    Some(reply.clone()),
                )
            }
            _ => return None,
        };
        let request = Arc::new(Request {
            host: q.host.clone(),
            id: q.id.clone(),
            revision: q.revision,
            request_id,
            action,
        });
        if !request.valid() {
            self.chat.edit = None;
            self.chat.notice = Some("Check the draft and Mission details");
            return None;
        }
        self.chat.edit = Some(Flow::new(Stage::Pending {
            request: Arc::clone(&request),
            review,
        }));
        Some(TuiAction::MissionEdit(request))
    }

    pub fn finish_mission_edit(&mut self, request: &Arc<Request>, answer: Option<Reply>) {
        let Some(Stage::Pending {
            request: sent,
            review,
        }) = self.chat.edit.as_ref().map(|f| &f.stage)
        else {
            return;
        };
        if !Arc::ptr_eq(sent, request) {
            return;
        }
        let review = review.clone();
        let answer = answer.filter(|reply| reply.valid_for(request));
        let cost = review
            .as_ref()
            .or(answer.as_ref())
            .map_or(0, |p| p.microfuel);
        let Some((m, q)) = self.may_edit() else {
            self.chat.edit = Some(Flow::new(report(
                "Mission changed. Refresh before reviewing again.",
                cost,
            )));
            return;
        };
        if !request.matches(m)
            || matches!(&request.action,Action::Preview{prompt} if prompt!=&q.prompt)
        {
            self.chat.edit = None;
            return;
        }
        let stage = match answer {
            Some(reply) if reply.reviewed_brief(m).is_some() => Stage::Review(reply),
            Some(Reply {
                outcome: Outcome::Applied { new_revision },
                microfuel,
                ..
            }) => {
                let Some(brief) = review
                    .filter(|p| p.microfuel == microfuel)
                    .and_then(|p| p.reviewed_brief(m))
                else {
                    self.chat.edit = Some(Flow::new(report(
                        "Check the Mission before retrying.",
                        cost,
                    )));
                    return;
                };
                let m = &mut self.missions[self.mission_selection];
                m.brief = brief;
                m.revision = new_revision;
                report(
                    &format!("Saved revision {new_revision}. The draft is still here."),
                    cost,
                )
            }
            Some(Reply {
                outcome: Outcome::Stale,
                ..
            }) => report(
                "Mission changed or preview expired. Refresh before reviewing again.",
                cost,
            ),
            Some(Reply {
                outcome: Outcome::Unavailable,
                ..
            }) => report(
                "Editing unavailable. Check the host, project and remaining fuel.",
                cost,
            ),
            Some(Reply {
                outcome: Outcome::Unsure,
                microfuel,
                ..
            }) if review.is_none() => {
                let cost = if microfuel == 0 {
                    "Usage unknown".into()
                } else {
                    format!("Helper used {} fuel", fuel(microfuel))
                };
                Stage::Result(format!(
                    "No verified changes. {cost}. Keep or revise your draft."
                ))
            }
            _ => report("Result unknown. Check the Mission before retrying.", cost),
        };
        self.chat.edit = Some(Flow::new(stage));
    }

    pub(crate) fn can_offer_mission_edit(&self) -> bool {
        self.may_edit().is_some()
    }

    pub(crate) fn editing_mission(&self) -> bool {
        self.chat_focused() && self.chat.edit.is_some()
    }

    pub(crate) fn draw_mission_edit(&self, frame: &mut Frame, area: Rect) -> bool {
        let Some(flow) = self.chat.edit.as_ref().filter(|_| self.chat_focused()) else {
            return false;
        };
        self.record(area, WidgetId::Chat);
        if area.height < 5 || area.width < 24 {
            flow.page.set(Page::default());
            frame.render_widget(Paragraph::new("Enlarge to review · Esc"), area);
            return true;
        }
        let Some(q) = self.chat.question.as_ref() else {
            return false;
        };
        let valid = self.may_edit().is_some();
        let (title, mut lines, action) = match &flow.stage {
            Stage::Result(message) => (
                "Mission edit",
                vec![Line::raw(message.clone())],
                "Esc draft",
            ),
            _ if !valid => (
                "Mission changed",
                vec![Line::raw("Refresh before requesting another preview.")],
                "Esc draft",
            ),
            Stage::Offer => (
                "Preview an edit",
                vec![
                    Line::raw("Opus · up to 3 fuel · one request"),
                    Line::raw(
                        "Sends your draft, title, instructions, schedule and editable daily limit.",
                    ),
                    Line::raw("Review the changes before saving. No pass will start."),
                    Line::raw(""),
                    Line::raw(quote(&q.prompt)),
                ],
                "Ctrl+P ask · Esc draft",
            ),
            Stage::Pending { review: None, .. } => (
                "Getting a preview",
                vec![Line::raw("Waiting for Opus…")],
                "Esc draft",
            ),
            Stage::Pending {
                review: Some(_), ..
            } => (
                "Saving your edit",
                vec![Line::raw("Waiting for the host…")],
                "Esc draft",
            ),
            Stage::Review(reply) => ("Review changes", review(reply), "Ctrl+S save · Esc draft"),
        };
        if !valid && let Stage::Review(reply) = &flow.stage {
            lines.push(Line::raw(format!(
                "Helper used {} fuel.",
                fuel(reply.microfuel)
            )));
        }
        let target = if matches!(&flow.stage, Stage::Result(_)) {
            format!("{} / {}", q.host, q.id)
        } else {
            format!("{} / {} · v{}", q.host, q.id, q.revision)
        };
        let heading = format!("{title} · {target}");
        let title = if Line::raw(&heading).width() > usize::from(area.width) {
            lines.insert(0, Line::raw(target));
            title.to_owned()
        } else {
            heading
        };
        let style = Style::new().fg(color(surface::ACCENT));
        let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
        let content = Wrapped::new(Text::from(lines), body.width);
        let last = content.rows.saturating_sub(usize::from(body.height));
        let old = flow.page.get();
        let first = if old.area == body {
            old.first.min(last)
        } else {
            0
        };
        content.draw(frame, body, first);
        flow.page.set(Page {
            area: body,
            first,
            last,
            drawn: valid,
        });
        let hint = if first < last {
            "↓ more · Esc draft"
        } else {
            action
        };
        frame.render_widget(
            Paragraph::new(Line::styled(title, style)),
            Rect::new(area.x, area.y, area.width, 1),
        );
        frame.render_widget(
            Paragraph::new(Line::styled(hint, style)),
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
        );
        true
    }
}
