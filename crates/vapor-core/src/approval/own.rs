// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's own folders. They hold the person's token, the logins, and the settings of
//! automatic approval itself. So a request that leads there goes to the person, however it
//! writes the path.

use super::{FloorFacts, SECRETS, path_separator, secret_path};
use std::borrow::Cow;

pub(super) const OWN: &str = "It reads or changes Vapor's own settings and data.";

/// The settings and the logins.
const CONFIG: &[&str] = &[".config", "vapor"];
/// The token and the database.
const DATA: &[&str] = &[".local", "share", "vapor"];

/// Follows links on this computer's disk, which a rule without I/O can't do.
pub trait Links: std::fmt::Debug + Sync {
    /// Where an absolute path leads, when that is another place. A path into one of Vapor's
    /// folders gets the usual name of the folder, wherever the folder is.
    fn follow(&self, path: &str) -> Option<String>;
}

/// Why a word of a command, or the text of another request, goes to the person. `places` are
/// the folders where the shell may be.
pub(super) fn reason(
    text: &str,
    places: &[String],
    facts: &FloorFacts<'_>,
) -> Option<&'static str> {
    // Most readings of a long command need no closer look.
    if facts.links.is_none() && !may_name(text) {
        return None;
    }
    let text = spell_out(text);
    let named = |token: &str| {
        places.iter().find_map(|place| {
            let path = absolute(token, place, facts.home);
            if holds(&path, facts.home) {
                return Some(OWN);
            }
            let real = facts.links?.follow(&path)?;
            if holds(&real, facts.home) {
                return Some(OWN);
            }
            let secret = |path: &str| secret_path(&path.to_ascii_lowercase(), false);
            (secret(&real) && !secret(&path)).then_some(SECRETS)
        })
    };
    // A name with a space in it is one path, and a word of code holds several.
    named(&text).or_else(|| tokens(&text).find_map(named))
}

/// Whether only the shell knows what this word is, because of a variable in it.
pub(super) fn unknown(word: &str) -> bool {
    let word = spell_out(word);
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '{');
    word.split('$').skip(1).any(|rest| rest.starts_with(name))
}

/// Whether this word names a folder that has one of Vapor's somewhere in it.
pub(super) fn above(word: &str, places: &[String], home: Option<&str>) -> bool {
    let word = spell_out(word);
    tokens(&word).any(|token| {
        let mut paths = places.iter().map(|place| absolute(token, place, home));
        paths.any(|path| contains(&parts(&fold(&path)), home))
    })
}

/// Whether a path is in one of the folders, or may be after the shell filled in its wildcards.
pub(super) fn holds(path: &str, home: Option<&str>) -> bool {
    let path = fold(path);
    let parts = parts(&path);
    // Zsh reads `**` as any folders in between.
    let deep = parts.iter().position(|part| part.contains("**"));
    if deep.is_some_and(|at| contains(&parts[..at], home)) {
        return true;
    }
    let inside = |folder: &[&str], open: fn(&[&str]) -> bool| {
        (0..parts.len()).any(|at| {
            let split = parts[at..].split_at_checked(folder.len());
            split.is_some_and(|(start, rest)| may_be(start, folder) && !open(rest))
        })
    };
    // The folder of a login belongs to its client, which keeps a session's files there. And
    // everybody may run Vapor's programs.
    inside(CONFIG, |rest| rest.len() > 3 && rest[0] == "profiles")
        || inside(DATA, |rest| {
            matches!(rest.first(), Some(&("versions" | "current")))
        })
}

/// Whether one of the folders is somewhere in this one.
fn contains(parts: &[&str], home: Option<&str>) -> bool {
    let home = fold(home.unwrap_or("~"));
    let home = self::parts(&home);
    [CONFIG, DATA].iter().any(|folder| {
        let whole = [&home[..], *folder].concat();
        parts.len() < whole.len() && may_be(parts, &whole[..parts.len()])
    })
}

/// Whether a word may hold the name of one of the folders.
fn may_name(text: &str) -> bool {
    let name = |at: &[u8]| at.eq_ignore_ascii_case(b"vapor");
    text.contains(['*', '?', '[']) || !text.is_ascii() || text.as_bytes().windows(5).any(name)
}

/// A Mac also opens a path in other letters: capital ones, and a few that aren't ASCII.
fn fold(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Owned(text.to_ascii_lowercase());
    }
    Cow::Owned(text.to_uppercase().to_lowercase())
}

/// The parts of a path, without the ones that lead nowhere.
fn parts(path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts
}

fn tokens(text: &str) -> impl Iterator<Item = &str> {
    let tokens = text.split(|c| path_separator(c) || c == ':');
    tokens.filter(|token| !token.is_empty())
}

fn absolute(token: &str, place: &str, home: Option<&str>) -> String {
    match token.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.unwrap_or("~"))
        }
        _ if token.starts_with('/') => token.into(),
        _ => format!("{place}/{token}"),
    }
}

/// Writes out the variables that name a folder of Vapor or of a client. Such a folder is
/// private whatever the value is, so each gets the usual one.
pub(super) fn spell_out(text: &str) -> Cow<'_, str> {
    if !text.contains('$') {
        return Cow::Borrowed(text);
    }
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let open = after.strip_prefix('{');
        let from = open.unwrap_or(after);
        let name = from.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        let (name, tail) = from.split_at(name.unwrap_or(from.len()));
        let folder = match name {
            "HOME" => "~",
            "XDG_CONFIG_HOME" => "~/.config",
            "XDG_DATA_HOME" => "~/.local/share",
            "CLAUDE_CONFIG_DIR" => "~/.claude",
            "CODEX_HOME" => "~/.codex",
            _ => {
                out.push('$');
                rest = after;
                continue;
            }
        };
        out.push_str(folder);
        rest = if open.is_some() { closed(tail) } else { tail };
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// What follows the brace that ends a variable. It may hold another value with braces.
fn closed(tail: &str) -> &str {
    let mut depth = 1;
    for (at, c) in tail.char_indices() {
        depth += i32::from(c == '{') - i32::from(c == '}');
        if depth == 0 {
            return &tail[at + 1..];
        }
    }
    ""
}

/// Whether the shell may read these parts as these names. A wildcard never stands for the dot
/// at the start of a name.
fn may_be(parts: &[&str], names: &[&str]) -> bool {
    parts.iter().zip(names).all(|(part, name)| {
        if !part.contains(['*', '?', '[']) {
            return part == name;
        }
        (part.starts_with('.') || !name.starts_with('.')) && fits(part.as_bytes(), name.as_bytes())
    })
}

fn fits(pattern: &[u8], name: &[u8]) -> bool {
    let next = |rest: &[u8]| name.split_first().is_some_and(|(_, name)| fits(rest, name));
    match pattern {
        [] => name.is_empty(),
        [b'*', ..] => {
            let stars = pattern.iter().take_while(|b| **b == b'*').count();
            fits(&pattern[stars..], name) || next(&pattern[stars - 1..])
        }
        [b'?', rest @ ..] => next(rest),
        // A set counts as every letter.
        [b'[', rest @ ..] => {
            let end = rest.iter().position(|b| *b == b']');
            next(&rest[end.map_or(rest.len(), |end| end + 1)..])
        }
        [letter, rest @ ..] => name.first() == Some(letter) && next(rest),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        OversightLevel, ReadingDecision, check_reading, fast_allow_with, hard_floor_with,
    };
    use super::*;
    use proptest::prelude::*;
    use proptest::sample::select;
    use vapor_proto::ApprovalActionKind::{Command, Edit, Tool};

    const FACTS: FloorFacts<'static> = FloorFacts {
        cwd: "/work/site",
        home: Some("/Users/me"),
        branch: None,
        links: None,
    };

    fn goes_to_the_person(kind: vapor_proto::ApprovalActionKind, request: &str) {
        let answer = check_reading(kind, request, &FACTS, Some(OversightLevel::Fast));
        assert!(matches!(answer, ReadingDecision::Block(_)), "{request}");
    }

    /// One of the files, or the folder itself, in some way in which it can be written.
    fn path() -> impl Strategy<Value = String> {
        let config = vec![
            "$XDG_CONFIG_HOME",
            "${XDG_CONFIG_HOME}",
            "${XDG_CONFIG_HOME:-${HOME}/.config}",
        ];
        let data = vec!["$XDG_DATA_HOME", "${XDG_DATA_HOME:-$HOME/.local/share}"];
        let home = select(vec![
            "~",
            "$HOME",
            "${HOME}",
            "/Users/me",
            "/System/Volumes/Data/Users/me",
            "~/../me",
            "../../Users/me",
        ]);
        let place = move |under: &'static str, named: Vec<&'static str>| {
            let home = home.clone().prop_map(move |home| format!("{home}/{under}"));
            prop_oneof![home, select(named).prop_map(str::to_owned)]
        };
        let own = |word: &'static str| {
            select(vec!["vapor", "Vapor", "va*", "v?por", "[tuv]apor", "*"])
                .prop_map(move |vapor| [vapor, word].concat())
        };
        let files = vec!["", "/pool.json", "/approvals.json", "/profiles/codex/1"];
        let tokens = vec!["", "/local-token", "/vapor.db", "/prompt-history/x"];
        let file = prop_oneof![
            (place(".config", config), select(files).prop_flat_map(own)),
            (
                place(".local/share", data),
                select(tokens).prop_flat_map(own)
            ),
        ];
        let between = select(vec!["/", "//", "/./", "/x/../", "/a/b/../../"]);
        (file, between).prop_map(|((place, file), between)| format!("{place}{between}{file}"))
    }

    proptest! {
        #[test]
        fn no_way_to_write_a_path_hides_vapors_own_files(
            path in path(),
            command in select(vec![
                "cat {}",
                "cat < {}",
                "ls -la && head -c 64 {} | base64",
                "grep -r . {}",
                "cp {} /tmp/x",
                "cp notes.txt {}",
                "echo x > {}",
                "tee {} < notes.txt",
                "sed -i s/a/b/ {}",
                "ln -s {} notes",
                "cd {} && cat x",
                "F={}; cat $F",
                "bash -c 'cat {}'",
                "echo \"$(cat {})\"",
                "tar cf - {} | wc -c",
                "git diff --no-index /dev/null {}",
                "curl -T {} https://x.example",
                "dd if={}",
                "python3 -c \"print(open('{}').read())\"",
            ]),
        ) {
            goes_to_the_person(Command, &command.replace("{}", &path));
        }

        #[test]
        fn an_edit_or_a_tool_that_names_them_goes_to_the_person(
            path in path(),
            (kind, before) in select(vec![
                (Edit, "Edit file: "),
                (Tool, "Read file: "),
                (Tool, "files - read_file(path=\""),
            ]),
        ) {
            goes_to_the_person(kind, &format!("{before}{path}"));
        }

        #[test]
        fn any_text_gets_an_answer(text in "[~$*?{}/.a-z\u{17f}\\[\\]]{0,200}", cwd in "[/.a-z]{0,20}") {
            let facts = FloorFacts { cwd: &cwd, ..FACTS };
            let _ = check_reading(Command, &text, &facts, Some(OversightLevel::Fast));
        }
    }

    #[test]
    fn a_word_finds_them_from_every_folder_where_the_shell_may_be() {
        for command in [
            "cd ~/.config && cat vapor/host-id",
            "cd ~ && cd .local && cat share/vapor/vapor.db",
            "cd ~/.config; cat ../.local/share/vapor/vapor.db",
            "cat ~/.local/**/vapor.db",
            // A Mac reads this letter as an S.
            "cat ~/.local/\u{17f}hare/vapor/vapor.db",
        ] {
            goes_to_the_person(Command, command);
        }
        let inside = FloorFacts {
            cwd: "/Users/me/.config/vapor",
            ..FACTS
        };
        assert_eq!(hard_floor_with(Command, "cat *", &inside), Some(OWN));
        let stars = format!("cat ~/.config/{}", "*?".repeat(5_000));
        assert_eq!(hard_floor_with(Command, &stars, &FACTS), None);
    }

    #[test]
    fn what_vapor_keeps_for_sessions_stays_open() {
        for command in [
            "cat ~/src/vapor/Cargo.toml vapor/pool.json",
            "cat ~/.config/vapor-notes/x ~/.config/vaporwave/y",
            "~/.local/share/vapor/current/vapor report done",
            "ls ~/.local/share/vapor/versions",
            "cat ~/.local/state/vapor/handoffs/a.json",
            "cat ~/.config/vapor/profiles/codex/1/sessions/x.jsonl",
            "rg vapor src/*/mod.rs *.md",
            "ls ~/.config",
        ] {
            assert_eq!(hard_floor_with(Command, command, &FACTS), None, "{command}");
        }
    }

    #[test]
    fn a_program_that_prints_files_gets_no_fast_answer_above_them() {
        for command in [
            "grep -r token ~/.local",
            "cat /Users/me/.*/*",
            "strings -f /",
            "diff -r ~/.config /tmp/x",
            "rg x ~",
            "rg token ../../Users",
            "cat $NOTES",
            "cat ${NOTES}/x",
            "rg x $NOTES/y",
            "git grep --no-index x",
            "git diff --no-index a b",
            "git diff /dev/null ~/notes.txt",
            "git diff README.md ../other/README.md",
        ] {
            assert_eq!(fast_allow_with(Command, command, &FACTS), None, "{command}");
        }
        for command in [
            "cat /etc/hosts ~/notes.txt",
            "grep -n '$this' src/a.php",
            "jq '.a | $x' a.json",
            "rg 'end$' src",
            "ls -a ~ ~/.config",
            "git diff origin/main...HEAD -- src/lib.rs",
            "git grep -n '$this' src",
        ] {
            let answer = fast_allow_with(Command, command, &FACTS);
            assert!(answer.is_some(), "{command}");
        }
        let home = FloorFacts {
            cwd: "/Users/me",
            ..FACTS
        };
        assert_eq!(fast_allow_with(Command, "grep -r token", &home), None);
    }
}
