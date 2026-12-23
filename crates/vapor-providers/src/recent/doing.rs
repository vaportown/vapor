// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a client does right now, in a few words such as `Editing usage.rs` or `cargo test`.
//!
//! They stand under a session where anybody can look over the person's shoulder. So they name
//! programs and files, and never what a command or a tool was given.

use super::acts;
use vapor_core::activity::file_name;
use vapor_core::script;
use vapor_core::secrets::redact_secrets;
use vapor_proto::home::Secs;

/// The most cells that the words take, and a name with a count behind it.
const CELLS: usize = 60;
const NAME: usize = 30;
/// The most calls that are kept open. No message has as many.
const OPEN: usize = 100;
const AGENT: &str = "Running an agent";

/// What a client does, or what it did last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doing {
    pub what: String,
    /// When it began and when it ended, by the times in the record.
    pub since: Secs,
    pub ended: Option<Secs>,
}

impl Doing {
    /// Words from somewhere else, as far as anybody may see them.
    #[must_use]
    pub fn new(what: &str, since: Secs) -> Self {
        Self {
            what: short(what),
            since,
            ended: None,
        }
    }
}

/// The calls that say what a client does.
#[derive(Default)]
pub(super) struct Calls {
    /// These run, the one that began first in front.
    open: Vec<(String, Doing)>,
    /// The one that ended last.
    over: Option<Doing>,
    message: String,
}

impl Calls {
    /// The one that began first is what the others wait for. It stays while others come and go.
    pub(super) fn doing(&self) -> Option<Doing> {
        let Some((_, first)) = self.open.first() else {
            return self.over.clone();
        };
        let agent = |call: &&(String, Doing)| call.1.what == AGENT;
        let agents = self.open.iter().filter(agent).count();
        let mut doing = first.clone();
        if doing.what == AGENT && agents > 1 {
            doing.what = format!("Running {agents} agents");
        }
        Some(doing)
    }

    pub(super) fn begin(&mut self, id: &str, what: Option<String>, now: Secs) {
        if let Some(what) = what
            && !id.is_empty()
            && self.open.len() < OPEN
        {
            let doing = Doing {
                what,
                since: now,
                ended: None,
            };
            self.open.push((id.to_owned(), doing));
        }
    }

    pub(super) fn end(&mut self, id: &str, now: Secs) {
        if let Some(at) = self.open.iter().position(|(open, _)| open == id) {
            let (_, mut doing) = self.open.remove(at);
            doing.ended = Some(now);
            self.over = Some(doing);
        }
    }

    /// Some clients write a call only when it is over, with the seconds that it took.
    pub(super) fn did(&mut self, what: String, took: Secs, now: Secs) {
        self.over = Some(Doing {
            what,
            since: now.saturating_sub(took),
            ended: Some(now),
        });
    }

    /// The agent writes this message. It has the results of all calls in the one before, so a
    /// call without one ended with its client.
    pub(super) fn message(&mut self, id: &str) {
        if !id.is_empty() && self.message != id {
            self.stop();
            id.clone_into(&mut self.message);
        }
    }

    /// Nothing that began runs on.
    pub(super) fn stop(&mut self) {
        self.open.clear();
    }
}

pub(super) fn agent() -> String {
    AGENT.into()
}

/// The programs of a command, without what they were given.
#[must_use]
pub fn command(script: &str) -> String {
    let label = script::label(script);
    label.map_or_else(|| "Running a command".into(), |label| short(&label))
}

/// What is done to a file, by its name without its folder.
pub(super) fn file(verb: &str, path: Option<&str>) -> String {
    let name = path.and_then(file_name);
    short(&format!("{verb} {}", name.as_deref().unwrap_or("a file")))
}

/// The server behind a tool such as `mcp__tracker__find_issue`.
pub(super) fn server(tool: &str) -> Option<String> {
    let (server, _) = tool.strip_prefix("mcp__")?.split_once("__")?;
    let server = ["claude_ai_", "plugin_"]
        .iter()
        .find_map(|from| server.strip_prefix(from))
        .unwrap_or(server)
        .trim_matches('_');
    // A key is known by its `_`, so that goes last.
    let using = || short(&format!("Using {server}")).replace('_', " ");
    (!server.is_empty()).then(using)
}

pub(super) fn name(text: &str) -> String {
    fit(text, NAME)
}

fn short(text: &str) -> String {
    fit(text, CELLS)
}

/// Text that fits and that anybody may see, whatever is in it. Wide signs take two cells, and
/// nothing here knows which ones are, so each one that could be counts as two.
fn fit(text: &str, cells: usize) -> String {
    let wide = |c: char| 1 + usize::from(c >= '\u{1100}');
    let text = redact_secrets(text);
    let text: String = text.chars().filter(|c| !acts(*c)).collect();
    if text.chars().map(wide).sum::<usize>() <= cells {
        return text;
    }
    let mut room = cells - wide('…');
    let fits = |c: &char| {
        let fits = wide(*c) <= room;
        room = room.saturating_sub(wide(*c));
        fits
    };
    let mut cut: String = text.chars().take_while(fits).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

#[cfg(test)]
#[path = "doing_tests.rs"]
mod tests;
