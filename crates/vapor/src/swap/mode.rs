// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session stays in the permission mode that the person gave it, on every login and in
//! every client. One that only plans or reads never comes back as one that writes.
//!
//! A client that goes on with a conversation brings its mode back by itself, so Vapor names
//! its own automatic mode only for a new conversation.

use serde::{Deserialize, Serialize};
use vapor_proto::ProviderKind;
use vapor_providers::mode::{self, Mode};

/// The mode of a session, and what its running client was given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Held {
    /// What the person chose inside a client, or found there and may not lose: a mode that
    /// only reads.
    chosen: Option<Mode>,
    /// What a client of this session was last in.
    last: Option<Mode>,
    /// The client was started in this mode and has yet to say its own.
    given: Option<Mode>,
    starting: bool,
}

/// How the next client starts.
pub(super) struct Start<'a> {
    pub(super) kind: ProviderKind,
    /// It is the client that the session was opened with, so `args` hold the session's options.
    pub(super) own: bool,
    /// What the person typed with this very command.
    pub(super) typed: &'a [String],
    /// The options leave permissions to Vapor, and its own review is on.
    pub(super) reviewed: bool,
}

impl Held {
    /// A client starts with these arguments.
    pub(super) fn starts(&mut self, kind: ProviderKind, args: &[String]) {
        self.given = Mode::of(kind, args);
        self.starting = true;
    }

    /// What the conversation's record said before this session's first client.
    pub(super) fn was(&mut self, mode: Option<Mode>) {
        if self.last.is_none() && !self.starting {
            self.last = mode;
            self.chosen = self.chosen.or(mode.filter(|mode| mode.only_reads()));
        }
    }

    /// The running client is in this mode.
    pub(super) fn is(&mut self, mode: Mode) {
        let first = std::mem::take(&mut self.starting);
        let before = self.last.replace(mode);
        if !first {
            if before != Some(mode) {
                self.chosen = Some(mode);
            }
            return;
        }
        match self.given {
            Some(given) if given == mode => {}
            // This login doesn't have it, and the next one can.
            Some(Mode::Auto | Mode::Free) if mode == Mode::Ask => {
                self.chosen = self.chosen.or(self.given);
            }
            None if !mode.only_reads() => {}
            _ => self.chosen = Some(mode),
        }
    }

    /// The client's record speaks for it only until its screen does: a mode that is changed
    /// between two turns stands on the screen alone.
    pub(super) fn is_by_record(&mut self, kind: ProviderKind, mode: Option<Mode>) {
        if let Some(mode) = mode
            && (kind == ProviderKind::Codex || self.starting)
        {
            self.is(mode);
        }
    }

    /// Whether the running client may change nothing without the person.
    pub(super) fn only_reads(&self) -> bool {
        let now = if self.starting {
            self.given.or(self.last)
        } else {
            self.last
        };
        now.is_some_and(Mode::only_reads)
    }

    /// Settles the mode among the arguments of the next client, once they name its
    /// conversation. Answers with the options that were added.
    pub(super) fn settle(&self, start: &Start, args: &mut Vec<String>) -> &'static [&'static str] {
        let kind = start.kind;
        if Mode::of(kind, start.typed).is_some() {
            return &[];
        }
        let named = Mode::of(kind, args);
        let goes_on = start.own && goes_on(kind, args);
        // Antigravity's record has no mode, so what its screen said is all there is.
        let known = match start.own && kind != ProviderKind::Antigravity {
            true => self.chosen,
            false => self.chosen.or(self.last),
        };
        let add = |options: &'static [&'static str], args: &mut Vec<String>| {
            args.splice(0..0, options.iter().map(|word| (*word).to_owned()));
            options
        };
        match known {
            Some(_) if named == known => &[],
            Some(mode) if mode != Mode::Free => {
                mode::without(kind, args);
                // Codex brings back more than options can say.
                if goes_on && kind == ProviderKind::Codex && !forks(args) {
                    return &[];
                }
                add(mode.args(kind), args)
            }
            _ if goes_on => {
                if self.last.is_some() && named != self.last {
                    mode::without(kind, args);
                }
                &[]
            }
            _ if start.reviewed => add(Mode::Auto.args(kind), args),
            _ => &[],
        }
    }
}

/// Whether the client goes on with a conversation, which brings its mode back.
fn goes_on(kind: ProviderKind, args: &[String]) -> bool {
    let flags: &[&str] = match kind {
        ProviderKind::Claude => &["--resume", "-r", "--continue", "-c"],
        ProviderKind::Codex => &["resume", "fork"],
        ProviderKind::Antigravity => &["--conversation", "--resume", "-r", "--continue", "-c"],
    };
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| flags.contains(&arg.split_once('=').map_or(arg.as_str(), |(name, _)| name)))
}

fn forks(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "fork")
}

/// The mode that a client's screen names below its prompt. Without the prompt it says
/// nothing: a dialog hides both.
pub(super) fn on_screen(kind: ProviderKind, lines: &[String]) -> Option<Mode> {
    match kind {
        ProviderKind::Claude => {
            let below = |from: usize, start: char| {
                let rows = lines.get(from..)?;
                let at = rows
                    .iter()
                    .position(|row| row.trim_start().starts_with(start))?;
                Some(from + at + 1)
            };
            let prompt = lines
                .iter()
                .rposition(|row| row.trim_start().starts_with('\u{276f}'))?;
            let foot = below(prompt + 1, '\u{2500}')?;
            lines[foot..].iter().find_map(|row| {
                let words = row.trim_start();
                let said = words.trim_start_matches(['\u{23f8}', '\u{23f5}', '\u{25b6}']);
                if said.len() == words.len() {
                    return None;
                }
                let said = said.trim_start_matches(['\u{fe0e}', '\u{fe0f}', ' ']);
                CLAUDE_FOOT
                    .iter()
                    .find(|(name, _)| said.starts_with(name))
                    .map(|(_, mode)| *mode)
            })
        }
        ProviderKind::Antigravity => {
            let foot = lines.iter().rev().find(|row| !row.trim().is_empty())?;
            let (before, _) = foot.split_once(" \u{b7} ")?;
            Mode::antigravity(before.split_whitespace().next_back()?)
        }
        // Its record says it at once.
        ProviderKind::Codex => None,
    }
}

/// Seen in Claude Code 2.1.357.
const CLAUDE_FOOT: [(&str, Mode); 6] = [
    ("plan mode on", Mode::Plan),
    ("auto mode on", Mode::Auto),
    ("accept edits on", Mode::Edit),
    ("manual mode on", Mode::Ask),
    ("don't ask on", Mode::Refuse),
    ("bypass permissions on", Mode::Free),
];
