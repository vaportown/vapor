// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The settings that Vapor starts Claude Code with. Claude Code takes only the last
//! `--settings`, so all of them stand in one.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Adds a setting to a start, unless it has that one already. Says whether the setting is there
/// afterwards. The person can name a file instead of settings, and Vapor leaves that alone.
pub fn put(argv: &mut Vec<String>, key: &str, value: Value) -> bool {
    let end = argv.iter().position(|word| word == "--");
    let end = end.unwrap_or(argv.len());
    let last = argv[..end]
        .iter()
        .rposition(|word| word == "--settings" || word.starts_with("--settings="));
    let Some(last) = last else {
        let settings = Value::Object(Map::from_iter([(key.to_owned(), value)]));
        argv.splice(end..end, ["--settings".to_owned(), settings.to_string()]);
        return true;
    };
    let (at, prefix) = match argv[last].as_str() {
        "--settings" => (last + 1, ""),
        _ => (last, "--settings="),
    };
    let settings = argv[..end].get(at).and_then(|word| {
        let settings = word.strip_prefix(prefix)?;
        serde_json::from_str::<Map<String, Value>>(settings).ok()
    });
    let Some(mut settings) = settings else {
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
}
