// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The one table of retired command-line names.
//!
//! A harness was called an account, and a session was called a task. The commands and
//! flags that carried those names keep working with no end date: prompts, ejected plugin
//! scripts, shell history, and the dispatcher of an older daemon all type them. Help and
//! output show only the names on the right of this table.
//!
//! No environment variable or configuration key that a person sets carried a retired
//! name, so the table holds commands and flags only. `routing.toml` keeps every key it
//! has, because an installed daemon can be older than this CLI and rejects a key it does
//! not know.
//!
//! spec[impl naming.compat.alias]

/// Where on the command line a retired name can appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The first word after `vapor`. The words after it keep their meaning.
    Command,
    /// A flag of `vapor claude`, `vapor codex`, and `vapor agy`, alone or as `--flag=value`.
    ProviderFlag,
}

/// One retired name and the glossary name that replaced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alias {
    pub retired: &'static str,
    pub current: &'static str,
    pub kind: Kind,
}

/// Every retired command-line name. A retired name behaves exactly as its replacement.
pub const ALIASES: &[Alias] = &[
    Alias {
        retired: "pool",
        current: "harness",
        kind: Kind::Command,
    },
    Alias {
        retired: "tasks",
        current: "sessions",
        kind: Kind::Command,
    },
    Alias {
        retired: "--task",
        current: "--session",
        kind: Kind::ProviderFlag,
    },
];

/// The glossary name of a command word: the word itself unless the table retired it.
pub fn command(word: &str) -> &str {
    ALIASES
        .iter()
        .find(|alias| alias.kind == Kind::Command && alias.retired == word)
        .map_or(word, |alias| alias.current)
}

/// A provider argument with a retired flag spelled by its glossary name, or `None` when
/// the argument is not a retired flag. `--task=ID` becomes `--session=ID`.
pub fn provider_flag(arg: &str) -> Option<String> {
    ALIASES
        .iter()
        .filter(|alias| alias.kind == Kind::ProviderFlag)
        .find_map(|alias| {
            if arg == alias.retired {
                return Some(alias.current.to_string());
            }
            let value = arg.strip_prefix(alias.retired)?.strip_prefix('=')?;
            Some(format!("{}={value}", alias.current))
        })
}

/// One line for a person who typed a retired command, naming its replacement.
///
/// The caller shows it only when stderr is a terminal, so scripts and agents that parse
/// the output see nothing new. A retired flag gets no line: it is typed by the dispatcher
/// into a pane that the client's own screen takes over at once.
pub fn hint(args: &[String]) -> Option<String> {
    let first = args.first()?;
    let current = command(first);
    (current != first.as_str())
        .then(|| format!("vapor: `vapor {first}` is an older name for `vapor {current}`."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    // spec[verify naming.compat.alias]
    #[test]
    fn compat_retired_names_map_to_glossary_names() {
        assert_eq!(command("pool"), "harness");
        assert_eq!(command("tasks"), "sessions");
        for word in ["harness", "sessions", "claude", "mission", "trail", "x"] {
            assert_eq!(command(word), word);
        }
        assert_eq!(provider_flag("--task").as_deref(), Some("--session"));
        assert_eq!(
            provider_flag("--task=task-9").as_deref(),
            Some("--session=task-9")
        );
        for arg in [
            "--session",
            "--session=x",
            "--tasks",
            "--taskx=1",
            "task",
            "--model",
        ] {
            assert_eq!(provider_flag(arg), None, "{arg}");
        }
    }

    #[test]
    fn compat_hint_names_the_replacement_once() {
        assert_eq!(
            hint(&args(&["pool", "ls"])).as_deref(),
            Some("vapor: `vapor pool` is an older name for `vapor harness`.")
        );
        assert_eq!(
            hint(&args(&["tasks"])).as_deref(),
            Some("vapor: `vapor tasks` is an older name for `vapor sessions`.")
        );
        for quiet in [&["harness", "ls"][..], &["claude", "--task", "t"], &[]] {
            assert_eq!(hint(&args(quiet)), None, "{quiet:?}");
        }
    }

    #[test]
    fn compat_every_retired_name_is_unique_and_differs_from_its_replacement() {
        for (i, alias) in ALIASES.iter().enumerate() {
            assert_ne!(alias.retired, alias.current);
            assert!(
                ALIASES[i + 1..]
                    .iter()
                    .all(|other| other.retired != alias.retired),
                "{} is listed twice",
                alias.retired
            );
            assert!(
                ALIASES.iter().all(|other| other.retired != alias.current),
                "{} is retired and current",
                alias.current
            );
        }
    }
}
