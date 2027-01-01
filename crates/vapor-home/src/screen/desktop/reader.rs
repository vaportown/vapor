// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] [missions.list] Both hosts receive the same paragraphs.
//! Only Home knows which destination a link in this frame can open.

use super::{Screen, Transcript, Which, pages, reading};
use crate::{missions, queue, tiles, view::cut};
use serde::Serialize;
use vapor_core::presentation::{Paragraph, Reader};
use vapor_proto::home::{Mission, MissionState, Need, Session, SessionState};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Link {
    paragraph: usize,
    label: &'static str,
    #[serde(skip)]
    pub to: Target,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target {
    Request((String, String)),
    Missions,
    Mission(String),
    Worker(pages::Worker),
}

#[derive(Default)]
pub(super) struct Document {
    pub rows: Vec<Paragraph>,
    pub links: Vec<Link>,
}

impl Document {
    fn line(&mut self, role: u8, text: impl Into<String>, gap: u8) {
        let text = text.into();
        if !text.is_empty() {
            self.rows.push(Paragraph { role, text, gap });
        }
    }

    fn linked(&mut self, role: u8, text: impl Into<String>, label: &'static str, to: Target) {
        let paragraph = self.rows.len();
        self.rows.push(Paragraph {
            role,
            text: text.into(),
            gap: 6,
        });
        self.links.push(Link {
            paragraph,
            label,
            to,
        });
    }

    pub fn mission_link(&mut self, paragraph: usize, m: &Mission) {
        self.links.push(Link {
            paragraph,
            label: "Details",
            to: Target::Mission(m.id.clone()),
        });
    }

    pub fn request_link(&mut self, paragraph: usize, need: &Need) {
        self.links.push(Link {
            paragraph,
            label: "Review request",
            to: Target::Request(queue::version(need)),
        });
    }

    fn question(&mut self, need: &Need) {
        let text = if need.text.trim().is_empty() {
            "Needs you".to_owned()
        } else {
            cut(&need.text, 160)
        };
        self.request_link(self.rows.len(), need);
        self.line(2, text, 10);
    }

    // A review or a reply draft keeps its destination. A request can
    // only be selected when the queue can move its highlight.
    pub fn available(&mut self, screen: &Screen, browse: bool) {
        if !browse {
            self.links.clear();
        } else if self
            .links
            .iter()
            .any(|l| matches!(l.to, Target::Request(_)))
        {
            let inbox = screen.parts[Which::Queue as usize]
                .desktop_inbox(&screen.home, &screen.cx(Which::Queue));
            self.links.retain(|l| match &l.to {
                Target::Request(v) => {
                    inbox.can_select && inbox.items.iter().any(|n| queue::is(n, v))
                }
                _ => true,
            });
        }
    }
}

impl Screen {
    pub(super) fn session_document(
        &self,
        s: &Session,
        worker: Option<&pages::Worker>,
        activity: bool,
        connected: bool,
    ) -> Option<Document> {
        let home = &self.home;
        let status = pages::session_status(s);
        let subtitle = format!("{}  ·  {status}", s.client.name());
        let mut doc = Document::default();
        doc.line(0, &s.title, 6);
        if let Some(w) = worker {
            let parent = home.missions.iter().find(|m| m.id == w.mission)?;
            doc.linked(
                3,
                format!("{}  ·  {subtitle}", parent.title),
                "Mission",
                Target::Mission(w.mission.clone()),
            );
        } else {
            doc.line(3, subtitle, 8);
        }
        let recent = home.recent(&s.id);
        if s.finished() && recent.and_then(tiles::finished_answer).is_none() {
            let note = if !connected {
                "Offline. Reconnecting…"
            } else if recent.is_some() {
                "Final answer unavailable. Open Terminal to reopen this session in Rex."
            } else {
                "Looking for the final answer…"
            };
            doc.line(1, note, 10);
            doc.line(4, &s.folder, 12);
            return Some(doc);
        }
        let need = tiles::need(s, home);
        if let Some(n) = need {
            doc.question(n);
        }
        if !activity {
            let result = if tiles::has_landing_summary(s) {
                &s.summary
            } else {
                tiles::Latest::new(s, home).summary
            };
            doc.line(1, tiles::plain(result), 12);
            if need.is_none()
                && (matches!(s.state, SessionState::WaitingForUsage { .. })
                    || s.turn_end.is_some() && !tiles::has_landing_summary(s))
            {
                doc.line(2, tiles::doing(s, home, &self.cx(Which::Sessions)), 10);
            }
        }
        let page = if activity {
            Transcript::Activity
        } else if worker.is_some() {
            Transcript::Worker
        } else {
            Transcript::Latest
        };
        let mut passages = reading(home, s, page);
        if activity
            && let Some(text) =
                crate::fuel::session(&home.fuel, &s.id).and_then(crate::fuel::summary)
        {
            passages.push(super::Passage {
                label: "Recent fuel use",
                text,
                code: false,
            });
        }
        let texts: Vec<_> = passages
            .iter()
            .map(|p| (p.label, p.text.as_str(), p.code))
            .collect();
        doc.rows.extend(
            Reader {
                selection: Some(["", "", "", ""]),
                passages: &texts,
                connected,
                empty: false,
                filtered: false,
                usage: "",
                missions: &[],
                needs: &[],
            }
            .paragraphs()?,
        );
        doc.line(4, &s.folder, 12);
        Some(doc)
    }

    pub(super) fn mission_document(&self, selected: Option<&Mission>, connected: bool) -> Document {
        let mut doc = Document::default();
        if let Some(m) = selected {
            doc.linked(0, &m.title, "All missions", Target::Missions);
            self.mission_report(&mut doc, m, connected, true);
            self.mission_details(&mut doc, m);
        } else {
            doc.line(0, "Missions", 12);
            let missions = missions::in_order(&self.home, false);
            if missions.is_empty() {
                doc.line(1, "No current missions.", 8);
            }
            for m in missions {
                self.mission_report(&mut doc, m, connected, false);
            }
        }
        doc
    }

    fn mission_report(&self, doc: &mut Document, m: &Mission, connected: bool, detail: bool) {
        let Some(state) = pages::mission_status(m, self.now) else {
            return;
        };
        let mut status = state.to_owned();
        if connected && let Some(when) = self.mission_time(m) {
            status.push_str("  ·  ");
            status.push_str(&when);
        }
        if detail {
            doc.line(3, status, 6);
        } else {
            doc.mission_link(doc.rows.len(), m);
            doc.line(2, format!("{}  ·  {status}", m.title), 4);
        }
        let report = if detail {
            tiles::plain(missions::report(m))
        } else {
            missions::list_status(m)
        };
        let question = missions::request(m, &self.home);
        let report = question.map_or(report.as_str(), |n| tiles::beside_request(&report, n));
        if let Some(need) = question {
            doc.question(need);
        }
        doc.line(
            1,
            if detail {
                report.to_owned()
            } else {
                cut(report, 160)
            },
            14,
        );
    }

    fn mission_time(&self, m: &Mission) -> Option<String> {
        let time = |at| crate::forecast::clock(at, self.now, self.utc_offset);
        if let MissionState::WaitingForUsage { until: Some(at) } = m.state {
            return (at > self.now).then(|| format!("Usage expected {}", time(at)));
        }
        let next = missions::next_check(m)?;
        Some(if next <= self.now {
            "Check due now".into()
        } else {
            format!("Next check {}", time(next))
        })
    }

    fn mission_details(&self, doc: &mut Document, m: &Mission) {
        if let Some(checks) = &m.checks {
            doc.line(2, checks.summary(), 6);
            if let Some(problem) = &checks.problem {
                doc.line(1, problem, 8);
            }
        }
        let report = missions::report(m);
        if missions::updated_findings(m) && !m.status.trim().is_empty() {
            doc.line(2, "Manager report", 4);
            doc.line(1, tiles::plain(&m.status), 8);
        }
        for finding in &m.findings {
            if !tiles::same_words(report, &finding.text) {
                doc.line(1, &finding.text, 8);
            }
        }
        if !m.workers.is_empty() {
            doc.line(2, format!("Workers  ·  {}", m.workers.len()), 6);
            for id in &m.workers {
                if let Some(row) = pages::member(&self.home, m, id) {
                    doc.linked(
                        1,
                        format!("{}  ·  {}", row.title, pages::session_status(row)),
                        "Read session",
                        Target::Worker(pages::Worker {
                            mission: m.id.clone(),
                            session: id.clone(),
                        }),
                    );
                    let text = tiles::doing(row, &self.home, &self.cx(Which::Sessions));
                    if !tiles::same_words(&text, report) && !tiles::same_words(&text, &row.title) {
                        doc.line(3, cut(&text, 140), 10);
                    }
                } else {
                    doc.line(3, "Worker details unavailable", 6);
                }
            }
        }
        for wait in &m.waiting {
            doc.line(1, wait, 6);
        }
        let brief = missions::brief(m);
        if !brief.is_empty() && !tiles::same_words(brief, report) {
            doc.line(2, "Brief", 3);
            doc.line(1, tiles::plain(brief), 12);
        }
        if let Some(log) = m
            .log
            .first()
            .filter(|log| !tiles::same_words(&log.text, report))
        {
            let time = tiles::time(log.at, self.now, self.utc_offset);
            doc.line(3, format!("{}  ·  {time}", log.by), 4);
            doc.line(1, tiles::plain(&log.text), 12);
        }
        doc.line(4, &m.folder, 8);
        if let Some((week, all)) = missions::used(m) {
            doc.line(3, format!("{week}  ·  {all}"), 4);
            if let Some(limit) = m.limit.filter(|n| *n > 0) {
                doc.line(3, format!("Weekly limit  ·  {limit} fuel"), 4);
            }
            doc.line(3, crate::fuel::PRICE, 10);
        }
        doc.line(
            3,
            "Open Terminal for full histories and mission controls.",
            8,
        );
    }
}
