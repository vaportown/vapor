// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What goes on in a session, in the row under its title.
//!
//! There is always something true to say, so the row never comes or goes while a session works.
//! Live activity comes first. At rest the row says what the session did last.

use crate::ends;
use crate::fit::{self, Token};
use crate::tiles::{self, doing, handoff};
use crate::view::{CellWidth, Cx, Line, Tone};
use vapor_proto::home::{Changing, Home, Live, PullState, Session, SessionState};

/// Cells that words of any length keep before the others give way.
const LEAST: usize = 24;

/// Words of any length, which are cut only when nothing else can give way.
fn words(text: &str) -> Token {
    Token::title(Tone::Dim, text, text.width().min(LEAST))
}

/// The row in this many cells. It is quiet, so that a change in it never holds up an answer.
pub(crate) fn line(session: &Session, live: &[Live], home: &Home, cx: &Cx, width: u16) -> Line {
    if let Some(change) = change(live, home) {
        return fit::line(vec![change], Vec::new(), width);
    }
    let (left, right) = match session.state {
        SessionState::NeedsYou | SessionState::WaitingForUsage { .. } => {
            (vec![words(&doing(session, home, cx))], Vec::new())
        }
        SessionState::Working => {
            let (mut left, right) = goes_on(session, live);
            if let Some(branch) = session.branch.as_deref().filter(|b| !b.is_empty()) {
                left.push(if left.is_empty() {
                    words(branch)
                } else {
                    Token::new(Tone::Dim, branch).or(1, "")
                });
            }
            (left, right)
        }
        SessionState::Done | SessionState::Closed => {
            let mut left = pulls(session, live);
            if let (SessionState::Done, Some(end)) = (session.state, session.turn_end) {
                if tiles::has_landing_summary(session) {
                    left.push(words(&tiles::plain(&session.summary)));
                }
                let label =
                    Token::title(handoff(end).0, end.label(), end.label().width().min(LEAST));
                left.insert(0, label);
            } else {
                let summary = tiles::summary(session, home);
                if !summary.is_empty() {
                    if left.is_empty()
                        && let Some(line) =
                            crate::markdown::preview(&summary, width.into(), 1, Tone::Dim).pop()
                    {
                        return line;
                    }
                    left.push(words(&tiles::plain(&summary)));
                }
            }
            (left, Vec::new())
        }
    };
    if left.is_empty() {
        let summary = tiles::summary(session, home);
        let fallback = match session.state {
            SessionState::Working if !summary.is_empty() => words(&tiles::plain(&summary)),
            SessionState::Working => words("Working"),
            SessionState::Closed => words("Closed"),
            _ => words("Done"),
        };
        return fit::line(vec![fallback], right, width);
    }
    fit::line(left, right, width)
}

/// The same in a tile, which has another row for the summary. So the summary keeps its place
/// while the words above it change.
pub(crate) fn above(session: &Session, home: &Home, width: u16) -> Option<Line> {
    above_in(session, home.live(&session.id), home, width)
}

pub(crate) fn above_in(session: &Session, live: &[Live], home: &Home, width: u16) -> Option<Line> {
    if let Some(change) = change(live, home) {
        return Some(fit::line(vec![change], Vec::new(), width));
    }
    let (left, right) = match session.state {
        SessionState::Working => goes_on(session, live),
        SessionState::Done | SessionState::Closed => (pulls(session, live), Vec::new()),
        SessionState::NeedsYou | SessionState::WaitingForUsage { .. } => return None,
    };
    (!left.is_empty() || !right.is_empty()).then(|| fit::line(left, right, width))
}

/// A pull request goes on, or ends, after the session has stopped.
fn pulls(session: &Session, live: &[Live]) -> Vec<Token> {
    // Don't pair a current landing result with an older single PR check.
    if tiles::has_landing_summary(session) {
        return Vec::new();
    }
    let pulls = live.iter().filter(|live| matches!(live, Live::Pull { .. }));
    pulls.flat_map(|live| told(live, 0)).collect()
}

/// A change of the session itself stands alone, in every state. One that stopped at a limit still
/// waits for usage while it moves to another login.
pub(crate) fn changing_in(live: &[Live], home: &Home) -> Option<String> {
    live.iter().find_map(|live| match live {
        Live::Changing(change) => Some(changing(change, home)),
        _ => None,
    })
}

fn change(live: &[Live], home: &Home) -> Option<Token> {
    changing_in(live, home).map(|text| words(&text))
}

/// Each thing that goes on, for the rows of the preview, and how much runs beside them.
pub(crate) fn each(session: &Session, home: &Home) -> (Vec<Token>, Vec<Token>) {
    let live = home.live(&session.id);
    match (change(live, home), session.state) {
        (Some(change), _) => (vec![change], Vec::new()),
        (None, SessionState::Working) => goes_on(session, live),
        (None, SessionState::Done | SessionState::Closed) => (pulls(session, live), Vec::new()),
        (None, _) => (Vec::new(), Vec::new()),
    }
}

/// What runs, and how much runs beside it, which stands at the right end.
fn goes_on(session: &Session, live: &[Live]) -> (Vec<Token>, Vec<Token>) {
    let mut left: Vec<Token> = Vec::new();
    let mut right = Vec::new();
    for live in live {
        match live {
            Live::Output { at, count } if *count == 0 || *at < session.updated => {}
            Live::Output { count, .. } => {
                let seconds = vapor_proto::home::OUTPUT_WINDOW;
                right.push(
                    Token::new(Tone::Working, format!("{count} output tokens/{seconds}s"))
                        .or(2, format!("{count} out/{seconds}s"))
                        .or(5, ""),
                );
            }
            Live::Beside(0) => {}
            Live::Beside(count) => right.push(
                Token::new(Tone::Dim, format!("{count} in the background"))
                    .or(2, format!("{count} bg"))
                    .or(6, ""),
            ),
            live => left.extend(told(live, left.len())),
        }
    }
    (left, right)
}

pub(crate) fn pull_label(repo: Option<&str>, number: u64) -> String {
    match repo {
        Some(repo) if vapor_core::landing::valid_repo(repo) => format!("{repo}#{number}"),
        _ => format!("PR #{number}"),
    }
}

/// One of the things that go on, as the nth word of the row. The first one stays longest.
pub(crate) fn told(live: &Live, nth: usize) -> Option<Token> {
    let gone = if nth == 0 { 9 } else { 5 };
    match live {
        Live::Steps { name, done, of } => {
            let count = format!("{done}/{of}");
            let word = Token::new(Tone::Dim, format!("{name} {count}"));
            Some(if nth == 0 {
                word.or(8, count)
            } else {
                word.or(gone, "")
            })
        }
        Live::Pull {
            repo,
            number,
            state,
            passed,
            checks,
        } => {
            let (long, short) = match state {
                PullState::Checking if *checks == 0 => (String::new(), String::new()),
                PullState::Checking => (
                    format!(" checks {passed}/{checks}"),
                    format!(" {passed}/{checks}"),
                ),
                PullState::Ready => (" checks passed".into(), " ✓".into()),
                PullState::Failed => (" checks failed".into(), " ✗".into()),
                PullState::Conflicting => (" has conflicts".into(), " ✗".into()),
                PullState::Merged => (" merged".into(), " merged".into()),
                PullState::ClosedUnmerged => (" closed".into(), " closed".into()),
            };
            // Nobody checks or merges it until somebody has resolved them.
            let tone = match state {
                PullState::Conflicting => Tone::Caution,
                _ => Tone::Dim,
            };
            let label = pull_label(repo.as_deref(), *number);
            let word = Token::new(tone, format!("{label}{long}"));
            let word = word.or(3, format!("#{number}{short}"));
            Some(if nth == 0 { word } else { word.or(7, "") })
        }
        Live::Doing(what) => Some(words(what)),
        Live::Changing(_) | Live::Beside(_) | Live::Output { .. } => None,
    }
}

pub(crate) fn changing(change: &Changing, home: &Home) -> String {
    match change {
        Changing::Switching => vapor_proto::SWITCHING_LOGIN.into(),
        Changing::Login(id) => {
            let login = home.usage.logins.iter().find(|login| login.id == *id);
            let name = login.map(|login| format!("{} {}", login.client.name(), ends::code(login)));
            format!("Moving to {}", name.as_deref().unwrap_or("another login"))
        }
        Changing::Compacting => "Compacting its conversation".into(),
        Changing::Reopening => "Reopening".into(),
    }
}

#[cfg(test)]
#[path = "doing_tests.rs"]
mod tests;
