// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a command takes: the help that somebody asks for, and one line after a mistake.

/// Whether these words ask for help. After a `--` they are for something else.
pub(crate) fn asks_for_help(words: &[String]) -> bool {
    let mut words = words.iter().take_while(|word| *word != "--");
    words.any(|word| word == "-h" || word == "--help")
}

/// The words after `command`, or only `--help` when they ask for help. Then nothing else in them
/// counts, whatever it would do. A part with a help text of its own keeps its name.
pub(super) fn or_help(command: &str, words: Vec<String>) -> Vec<String> {
    let part = words.first().map_or("", String::as_str);
    let kept = match (command, part) {
        ("trail", "advise")
        | ("history", "chapters")
        | ("sessions" | "session", "approve" | "input") => 1,
        // These programs print their own.
        ("trail", _) => return words,
        (name, _) if vapor_proto::ProviderKind::from_command(name).is_some() => return words,
        _ => 0,
    };
    if !asks_for_help(&words) {
        return words;
    }
    let part = words.into_iter().take(kept);
    part.chain(["--help".to_owned()]).collect()
}

/// The line of the root help for the command that somebody typed, unless `error` has it.
pub(super) fn after(typed: &[String], error: &str) -> Option<String> {
    if error.contains("sage: ") {
        return None;
    }
    let help = crate::embedded_text::help().ok()?;
    let command = crate::compat::aliases::command(typed.first()?);
    let lines: Vec<_> = help
        .lines()
        .filter_map(|line| line.strip_prefix("  vapor "))
        // Two spaces begin the description.
        .map(|line| line.split("  ").next().unwrap_or(line))
        .filter(|line| line.split(' ').next() == Some(command))
        .collect();
    let names = |line: &str, part: &str| line.split([' ', '|', '[']).any(|word| word == part);
    let part = typed.get(1);
    let line = part.and_then(|part| lines.iter().find(|line| names(line, part)));
    // Otherwise the command without a part, if there is one.
    let line = line.or_else(|| {
        let next = |line: &str| line.split(' ').nth(1)?.chars().next();
        lines
            .iter()
            .find(|line| next(line).is_none_or(|first| !first.is_alphabetic()))
    });
    line.map(|line| format!("vapor {line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn only_the_wish_for_help_is_left_of_a_command() {
        for (command, line, left) in [
            ("harness", "import --help", "--help"),
            ("harness", "hold claude:work --reason -h", "--help"),
            ("sessions", "resume --all --help", "--help"),
            ("sessions", "approve set --stdin --help", "approve --help"),
            ("trail", "advise --fuel --help", "advise --help"),
            ("history", "chapters -h", "chapters --help"),
            // Another program prints it.
            ("trail", "fuel --help", "fuel --help"),
            ("claude", "mcp --help", "mcp --help"),
            ("grok", "usage --help", "usage --help"),
            // Nobody asks here.
            ("harness", "import", "import"),
            (
                "dispatch",
                "--choice auto -- --help",
                "--choice auto -- --help",
            ),
        ] {
            assert_eq!(
                or_help(command, words(line)),
                words(left),
                "{command} {line}"
            );
        }
    }

    #[test]
    fn a_mistake_gets_the_line_of_the_help_that_belongs_to_it() {
        for (typed, line) in [
            ("harness import foo", Some("vapor harness import")),
            ("pool import foo", Some("vapor harness import")),
            (
                "daemon stop now",
                Some("vapor daemon start | restart [--force] | stop | uninstall | status"),
            ),
            ("doctor --fix", Some("vapor doctor [--json]")),
            ("doctor codex --fix", Some("vapor doctor codex [--json]")),
            ("guide me", Some("vapor guide")),
            ("sessions foo", Some("vapor sessions")),
            // The error names the parts.
            ("harness foo", None),
            ("harness", None),
            ("nothing", None),
        ] {
            assert_eq!(after(&words(typed), "x").as_deref(), line, "{typed}");
        }
        assert_eq!(after(&words("doctor --fix"), "Usage: x"), None);
    }
}
