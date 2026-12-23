// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The settings that Vapor starts Claude Code with. Claude Code takes only the last
//! `--settings`, so all of them stand in one.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// The word of a start that has its last settings, and what stands before them in that word.
fn last(argv: &[String]) -> Option<(usize, &'static str)> {
    let end = argv.iter().position(|word| word == "--");
    let at = argv[..end.unwrap_or(argv.len())]
        .iter()
        .rposition(|word| word == "--settings" || word.starts_with("--settings="))?;
    Some(match argv[at].as_str() {
        "--settings" => (at + 1, ""),
        _ => (at, "--settings="),
    })
}

/// The person can name a file instead of settings. Then this is nothing.
fn read(argv: &[String], (at, prefix): (usize, &str)) -> Option<Map<String, Value>> {
    serde_json::from_str(argv.get(at)?.strip_prefix(prefix)?).ok()
}

/// Whether a start decides this setting itself.
pub fn has(argv: &[String], key: &str) -> bool {
    let settings = last(argv).and_then(|place| read(argv, place));
    settings.is_some_and(|settings| settings.contains_key(key))
}

/// Adds a setting to a start, unless it has that one already. Says whether the setting is there
/// afterwards. The person can name a file instead of settings, and Vapor leaves that alone.
pub fn put(argv: &mut Vec<String>, key: &str, value: Value) -> bool {
    let Some((at, prefix)) = last(argv) else {
        let end = argv.iter().position(|word| word == "--");
        let end = end.unwrap_or(argv.len());
        let settings = Value::Object(Map::from_iter([(key.to_owned(), value)]));
        argv.splice(end..end, ["--settings".to_owned(), settings.to_string()]);
        return true;
    };
    let Some(mut settings) = read(argv, (at, prefix)) else {
        return false;
    };
    if !settings.contains_key(key) {
        settings.insert(key.to_owned(), value);
        argv[at] = format!("{prefix}{}", Value::Object(settings));
    }
    true
}

/// The files that can hold settings of the person for a session in `cwd`: the login's, and those
/// of the project up to the top of its repository.
pub(crate) fn files(login: Option<PathBuf>, cwd: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = login
        .into_iter()
        .map(|login| login.join("settings.json"))
        .collect();
    for folder in cwd.ancestors() {
        files.push(folder.join(".claude/settings.json"));
        files.push(folder.join(".claude/settings.local.json"));
        if folder.join(".git").exists() {
            break;
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_goes_into_the_last_settings_of_a_start() {
        let with = |words: &[&str]| {
            let mut words: Vec<String> = words.iter().map(|word| word.to_string()).collect();
            let is_there = put(&mut words, "b", 1.into());
            (words.join(" "), is_there)
        };
        let done = |words: &str| (words.to_owned(), true);
        assert_eq!(with(&["-v"]), done(r#"-v --settings {"b":1}"#));
        // What follows `--` is the person's prompt.
        let prompt = with(&["--", "--settings", "{}"]);
        assert_eq!(prompt, done(r#"--settings {"b":1} -- --settings {}"#));
        let last = with(&["--settings", "{}", "--settings", r#"{"a":[2]}"#]);
        assert_eq!(last, done(r#"--settings {} --settings {"a":[2],"b":1}"#));
        let one_word = with(&[r#"--settings={"a":2}"#, "-v"]);
        assert_eq!(one_word, done(r#"--settings={"a":2,"b":1} -v"#));
        let own = with(&["--settings", r#"{"b": 3}"#]);
        assert_eq!(own, done(r#"--settings {"b": 3}"#));
        for words in [&["--settings", "/work/settings.json"][..], &["--settings"]] {
            assert_eq!(with(words), (words.join(" "), false));
        }
    }

    #[test]
    fn only_the_last_settings_of_a_start_decide() {
        for (words, decides) in [
            (&["--settings", r#"{"a":false}"#][..], true),
            (&[r#"--settings={"a":1}"#], true),
            (&["--settings", r#"{"a":1}"#, "--settings", "{}"], false),
            (&["--settings", "/work/a.json"], false),
            (&["--settings"], false),
            (&["--", "--settings", r#"{"a":1}"#], false),
            (&["-v"], false),
        ] {
            let words: Vec<_> = words.iter().map(|word| word.to_string()).collect();
            assert_eq!(has(&words, "a"), decides, "{words:?}");
        }
    }
}
