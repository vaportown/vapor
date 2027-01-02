// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session stays in the permission mode that the person gave it, on every login and in
//! every client. One that only plans or reads never comes back as one that writes. The folders
//! that the person added go along.
//!
//! A client that goes on with a conversation brings its mode back by itself, so Vapor names
//! its own automatic mode only for a new conversation.

use serde::{Deserialize, Serialize};
use std::path::Path;
use vapor_proto::{AccountRecord, ProviderKind};
use vapor_providers::claude_running::Running;
use vapor_providers::mode::{self, ADD_FOLDER, Mode};
use vapor_providers::{claude, folder_trust};

/// The mode of a session, and what its running client was given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Held {
    /// What the person picked inside a client. A mode that only reads counts as picked
    /// wherever it is found.
    chosen: Option<Mode>,
    /// What a client of this session was last in.
    last: Option<Mode>,
    /// The options that the running client was started with name this one.
    given: Option<Mode>,
    /// They do so for a conversation that it goes on with, so the record's rows from before
    /// the start don't say what it is in.
    replaced: bool,
    /// It has said its own mode since the start,
    said: bool,
    /// and on its screen. The record of Claude Code has the mode of the last turn.
    seen: bool,
    /// The session is in Vapor's automatic mode until the person picks another.
    automatic: bool,
    /// Folders beside its own that the person let the session work in, by their real paths.
    folders: Vec<String>,
    /// Those that the running client was started with, until its record says which are open.
    passed: Vec<String>,
}

/// How the next client starts.
pub(super) struct Start<'a> {
    pub(super) kind: ProviderKind,
    /// It is the client that the session was opened with, so the arguments are the session's.
    pub(super) own: bool,
    /// What the person typed with this very command.
    pub(super) typed: &'a [String],
    /// The mode that the session's own options name, whichever client starts.
    pub(super) named: Option<Mode>,
    /// The arguments leave permissions to Vapor, and its own review is on.
    pub(super) reviewed: bool,
}

impl Held {
    /// A client starts with these arguments.
    pub(super) fn starts(&mut self, kind: ProviderKind, args: &[String]) {
        self.given = Mode::of(kind, args);
        self.replaced = self.given.is_some() && resumes(kind, args);
        (self.said, self.seen) = (false, false);
    }

    /// The conversation's record says this, in the rows that stood there at the first look and
    /// in later ones.
    pub(super) fn recorded(&mut self, kind: ProviderKind, old: Option<Mode>, new: Option<Mode>) {
        let old = old.filter(|_| !self.replaced);
        for mode in old.into_iter().chain(new) {
            if kind == ProviderKind::Codex || !self.seen {
                self.is(mode);
            }
        }
    }

    /// The record says this about the folders beside the session's own, in the rows that stood
    /// there at the first look and in later ones. One of the `typed` has the person's yes once
    /// the client has it open.
    pub(super) fn folders_said(&mut self, old: &Running, new: &Running, typed: &[String]) {
        if let Some(open) = &new.open {
            // They said no when this client asked.
            let passed = std::mem::take(&mut self.passed);
            self.folders
                .retain(|folder| open.contains(folder) || !passed.contains(folder));
        }
        for said in [old, new] {
            self.folders.retain(|folder| !said.closed.contains(folder));
            let open = said.open.iter().flatten();
            let open = open.filter(|folder| typed.contains(folder));
            for folder in said.folders.iter().chain(open) {
                if !self.folders.contains(folder) {
                    self.folders.push(folder.clone());
                }
            }
        }
    }

    /// A client starts with these folders. Answers with those that have the person's yes.
    pub(super) fn passes(&mut self, folders: Vec<String>) -> Vec<String> {
        let mut agreed = folders.clone();
        agreed.retain(|folder| self.folders.contains(folder));
        self.passed = folders;
        agreed
    }

    /// Leaves out each folder of `--add-dir` that Claude Code would ask about without an answer.
    /// It asks about one that its login doesn't trust, at every start and also after a yes in
    /// the same conversation. Vapor `answers` for the folders that the person said yes to in this
    /// session. Nobody sees another question after a move, and the session would stay at its
    /// limit. Says whether a folder is missing.
    pub(super) fn only_agreed(
        &self,
        account: &AccountRecord,
        cwd: &str,
        answers: bool,
        args: &mut Vec<String>,
    ) -> bool {
        let login = [claude::login_folder(account)];
        let home = vapor_os::paths::local_client_home();
        let own = real(cwd, "");
        let trusts = |folder: &str| {
            // A yes covers everything below the folder that it was given for.
            let above = Path::new(folder).ancestors().filter_map(Path::to_str);
            let above: Vec<_> = above.map(str::to_owned).collect();
            let home = home.as_deref();
            own.as_ref()
                .is_some_and(|own| Path::new(folder).starts_with(own))
                || folder_trust::trusted(ProviderKind::Claude, &login, home, &[], &above)
                    .is_some_and(|trusted| !trusted.is_empty())
        };
        let end = args.iter().position(|arg| arg == "--");
        let prompt = args.split_off(end.unwrap_or(args.len()));
        let agreed = |folder: &String| answers && self.folders.contains(folder);
        let stays = |folder: &str| {
            real(cwd, folder).is_some_and(|folder| agreed(&folder) || trusts(&folder))
        };
        let gone = named(args).filter(|(_, folder)| !stays(folder));
        let gone: Vec<usize> = gone.map(|(at, _)| at).collect();
        for at in gone.iter().rev() {
            args.remove(*at);
        }
        // Without a folder the option ends the client.
        let empty = |args: &[String], at: usize| {
            args[at] == "--add-dir" && args.get(at + 1).is_none_or(|next| next.starts_with('-'))
        };
        while let Some(at) = (0..args.len()).find(|at| empty(args, *at)) {
            args.remove(at);
        }
        args.extend(prompt);
        !gone.is_empty()
    }

    /// Lets the next client work in the folders that the person added in an earlier one, beside
    /// those that its options name already. Codex brings the ones of a conversation back by
    /// itself, and doesn't fork one with this option. It ends at once with it unless its sandbox
    /// lets it write.
    pub(super) fn open_folders(&self, kind: ProviderKind, cwd: &str, args: &mut Vec<String>) {
        let writes = Mode::of(kind, args).is_some_and(|mode| !mode.only_reads());
        if kind == ProviderKind::Codex && (opens(kind, args) || !writes) {
            return;
        }
        let named = folders(cwd, args);
        let new = self.folders.iter().filter(|folder| {
            let path = Path::new(folder);
            path.is_absolute() && path.is_dir() && !named.contains(folder)
        });
        let new: Vec<_> = new.map(|folder| format!("{ADD_FOLDER}{folder}")).collect();
        args.splice(0..0, new);
    }

    /// The client's screen says this.
    pub(super) fn shown(&mut self, mode: Mode) {
        self.seen = true;
        self.is(mode);
    }

    fn is(&mut self, mode: Mode) {
        let first = !std::mem::replace(&mut self.said, true);
        let before = self.last.replace(mode);
        let picked = match self.given {
            _ if !first => before != Some(mode),
            // This login can't run what it was given, and the next one may.
            Some(given) => mode > given || mode < given && mode.only_reads(),
            None => mode.only_reads(),
        };
        if picked {
            self.chosen = Some(mode);
        }
    }

    /// The mode of the session as long as the person hasn't picked another.
    fn found(&self) -> Option<Mode> {
        match self.said {
            true => self.last.max(self.given),
            false => self.given.or(self.last),
        }
    }

    /// Whether only the person may allow a change.
    pub(super) fn only_reads(&self) -> bool {
        self.chosen.or(self.found()).is_some_and(Mode::only_reads)
    }

    /// Why only the person answers what this client asks.
    pub(super) fn only_person(&self, kind: ProviderKind) -> Option<&'static str> {
        if self.only_reads() {
            return Some("This session only plans or reads. Choose an answer in the terminal.");
        }
        // Claude Code allows by itself what is routine there.
        let auto = kind == ProviderKind::Claude && self.said && self.last == Some(Mode::Auto);
        auto.then_some(
            "Claude Code's auto mode left this request to you. Choose an answer in the terminal.",
        )
    }

    /// Settles the mode among the arguments of the next client, once they name its
    /// conversation. Answers with the options that were added.
    pub(super) fn settle(
        &mut self,
        start: &Start,
        args: &mut Vec<String>,
    ) -> &'static [&'static str] {
        let kind = start.kind;
        let named = Mode::of(kind, args);
        let resumes = start.own && resumes(kind, args);
        // Vapor's own mode is decided anew at each start. Version 0.8.0 only said that it gave it.
        self.automatic |= self.given == Some(Mode::Auto);
        let found = self.found();
        let automatic =
            self.automatic || found == Some(Mode::Auto) && (start.own || start.reviewed);
        let found = found.filter(|_| !automatic);
        let known = if resumes && kind != ProviderKind::Antigravity
            || start.own && !mode::left_open(kind, args)
        {
            self.chosen
        } else {
            self.chosen.or(found).or(start.named)
        };
        if Mode::of(kind, start.typed).is_some() || known.is_some() && known == named {
            return &[];
        }
        // A login that couldn't run what it was given left less in the record.
        let had = self.given.max(self.automatic.then_some(Mode::Auto));
        let fell_short = self.said && self.last < had;
        let add = match known.filter(|mode| *mode != Mode::Free) {
            // Codex brings back more than options can say.
            Some(_) if resumes && kind == ProviderKind::Codex => &[],
            Some(mode) => {
                // A client without this mode gets the nearest. The session keeps its own.
                self.chosen = known;
                mode.args(kind)
            }
            None if start.reviewed && (!resumes || fell_short) => {
                self.automatic = true;
                Mode::Auto.args(kind)
            }
            // The record is newer than an option from an earlier start.
            None if resumes && self.found().is_some_and(|found| Some(found) != named) => &[],
            // The settings of the next login could allow more than this client did. Nothing
            // answers for the person, so they do.
            None if automatic && !start.own => Mode::Edit.args(kind),
            None => return &[],
        };
        if named.is_some() {
            mode::without(kind, args);
        }
        args.splice(0..0, add.iter().map(|word| (*word).to_owned()));
        add
    }
}

/// The pane says this when a folder that the person named stays closed.
pub(super) const LEFT_OUT: &str = "This login doesn't trust a folder that you added, so it isn't \
     open. Add it again with /add-dir.";

/// The real path of a folder that somebody named inside `cwd`.
fn real(cwd: &str, folder: &str) -> Option<String> {
    let real = Path::new(cwd).join(folder).canonicalize().ok()?;
    real.into_os_string().into_string().ok()
}

/// Each folder that `--add-dir` names, and which argument names it.
fn named(args: &[String]) -> impl Iterator<Item = (usize, &str)> {
    let mut lists = false;
    let own = args.iter().take_while(|arg| *arg != "--").enumerate();
    own.filter_map(move |(at, arg)| {
        if arg.starts_with('-') {
            lists = arg == "--add-dir";
            return Some((at, arg.strip_prefix(ADD_FOLDER)?));
        }
        lists.then_some((at, arg))
    })
}

/// The real paths of the folders that `--add-dir` names.
pub(super) fn folders(cwd: &str, args: &[String]) -> Vec<String> {
    let folders = named(args).filter_map(|(_, folder)| real(cwd, folder));
    folders.collect()
}

/// Whether the client opens a conversation that it had before, to go on with it or to fork it.
pub(super) fn opens(kind: ProviderKind, args: &[String]) -> bool {
    match kind {
        ProviderKind::Claude => has(args, &["--resume", "-r", "--continue", "-c"]),
        ProviderKind::Grok => has(args, &["--resume", "-r"]),
        ProviderKind::Codex => has(args, &["resume", "fork"]),
        ProviderKind::Antigravity => mode::agy_arguments(args, |_| {}).opens,
    }
}

/// Whether the client goes on with a conversation, which brings its mode back. A fork starts
/// like a new one.
fn resumes(kind: ProviderKind, args: &[String]) -> bool {
    opens(kind, args)
        && (kind == ProviderKind::Antigravity || !has(args, &["--fork-session", "fork"]))
}

fn has(args: &[String], options: &[&str]) -> bool {
    let name = |arg: &str| {
        arg.split_once('=')
            .map_or(arg.len(), |(name, _)| name.len())
    };
    let mut own = args.iter().take_while(|arg| *arg != "--");
    own.any(|arg| options.contains(&&arg[..name(arg)]))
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
        ProviderKind::Grok => vapor_vt::grok_permission_mode(lines).and_then(Mode::claude),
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
