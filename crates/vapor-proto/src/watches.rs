// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] The person chooses observations. Managers can only refer to them by name.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Watches {
    pub sources: BTreeMap<String, Source>,
    pub watch: Vec<Rule>,
    pub wait: Vec<Rule>,
    pub maintain: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    GithubRun,
    PullRequest,
    Release,
    File,
    Directory,
    Git,
    Http,
    Command,
    Event,
    Field,
    Work,
    Landing,
    Session,
    Mission,
    Capacity,
    Signal,
    Calendar,
    Idle,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub kind: Kind,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub test: Test,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub pointer: String,
    #[serde(default)]
    pub sha256: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Test {
    #[default]
    Ready,
    Changed,
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub key: String,
    pub any: Vec<String>,
    pub all: Vec<String>,
    pub after_secs: u64,
    pub every_secs: u64,
    pub for_secs: u64,
    pub absent_secs: u64,
    pub debounce_secs: u64,
    pub cooldown_secs: u64,
    pub until: u64,
    pub reason: String,
}

/// Names never contain '@'. A manager may refine a GitHub run to an attempt.
pub fn valid_name(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn positive(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u64>().is_ok_and(|v| v > 0)
}

use crate::targets::{event_type, subject as event_subject, valid_repo as repo};

pub fn allowed_file_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('\\')
        && !matches!(
            name.as_str(),
            "credentials"
                | "credentials.json"
                | "secrets"
                | "secrets.json"
                | "secrets.yml"
                | "secrets.yaml"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "id_dsa"
                | "auth.json"
        )
        && ![".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|s| name.ends_with(s))
}

fn relative(path: &str) -> bool {
    path.split('/').all(allowed_file_name)
}

fn https(target: &str) -> bool {
    let Some(url) = target.strip_prefix("https://") else {
        return false;
    };
    let host = url.split('/').next().unwrap_or_default();
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !url.contains(['?', '#', '@', '\\', '[', ']', '{', '}'])
        && url.is_ascii()
}

fn calendar(s: &str) -> bool {
    let Some(("daily" | "weekdays", time)) = s.split_once('@') else {
        return false;
    };
    let Some((hour, minute)) = time.split_once(':') else {
        return false;
    };
    hour.len() == 2
        && minute.len() == 2
        && time.bytes().all(|b| b.is_ascii_digit() || b == b':')
        && hour.parse::<u8>().is_ok_and(|v| v < 24)
        && minute.parse::<u8>().is_ok_and(|v| v < 60)
}

impl Source {
    /// [missions.reads-only] Manager actions never carry a URL, program, or path.
    pub fn person_only(&self) -> bool {
        matches!(
            self.kind,
            Kind::Command | Kind::Http | Kind::Event | Kind::Session | Kind::Idle | Kind::Mission
        )
    }

    pub fn check(&self) -> Result<(), String> {
        use Kind::*;
        let t = self.target.as_str();
        if t.len() > 512
            || t.chars().any(char::is_control)
            || self.value.len() > 128
            || self.value.chars().any(char::is_control)
            || self.pointer.len() > 128
            || self.pointer.chars().any(char::is_control)
            || (!self.pointer.is_empty() && (self.kind != Http || !self.pointer.starts_with('/')))
            || (!self.sha256.is_empty() && self.kind != Command)
        {
            return Err(
                "Choose a short target and value. Use a JSON pointer only with HTTP.".into(),
            );
        }
        let valid = match self.kind {
            File | Directory => relative(t),
            Command => {
                relative(t)
                    && self.sha256.len() == 64
                    && self
                        .sha256
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }
            Http => https(t) && !t.chars().any(char::is_whitespace),
            GithubRun | PullRequest | Landing => t.split_once('#').is_some_and(|(r, id)| {
                repo(r)
                    && (positive(id)
                        || self.kind == GithubRun
                            && id.split_once('@').is_some_and(|(run, attempt)| {
                                positive(run) && positive(attempt) && attempt.parse::<u32>().is_ok()
                            }))
            }),
            Release => {
                repo(t)
                    || t.split_once('@')
                        .is_some_and(|(r, tag)| repo(r) && valid_name(tag))
            }
            Git => {
                !t.is_empty()
                    && !t.starts_with('-')
                    && !t.contains("..")
                    && t.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
            }
            Work => positive(t),
            Event => {
                let (kind, subject) = t.split_once('@').map_or((t, None), |(k, s)| (k, Some(s)));
                event_type(kind)
                    && subject.is_none_or(|s| {
                        s.split_once('/')
                            .is_some_and(|(k, id)| event_subject(k, id))
                    })
            }
            Field => {
                !t.is_empty()
                    && t.strip_prefix("check:")
                        .map_or_else(|| crate::field::valid_topic(t), crate::field::valid_topic)
            }
            Session | Idle | Mission => {
                !t.is_empty()
                    && t.len() <= 128
                    && t.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            }
            Calendar => calendar(t),
            Signal | Capacity => t.is_empty(),
        };
        if !valid {
            return Err(format!(
                "Invalid target for {:?}. Check the observer settings.",
                self.kind
            ));
        }
        let valid_test = match self.test {
            Test::Ready | Test::Changed => self.value.is_empty(),
            Test::Eq | Test::Ne => !self.value.is_empty(),
            _ => {
                (matches!(self.kind, Directory | Command | Http | Idle)
                    || self.kind == Field && !t.starts_with("check:"))
                    && self.value.parse::<f64>().is_ok_and(f64::is_finite)
            }
        };
        if !valid_test
            || matches!(self.kind, Signal | Capacity | Calendar | Event) && self.test != Test::Ready
        {
            return Err("Choose a comparison that fits the source and supply its value.".into());
        }
        Ok(())
    }
}

fn resolve(sources: &BTreeMap<String, Source>, name: &str) -> Option<Source> {
    let Some((base, attempt)) = name.split_once('@') else {
        return sources.get(name).cloned();
    };
    let mut source = sources.get(base)?.clone();
    if source.kind != Kind::GithubRun || !positive(attempt) || attempt.parse::<u32>().is_err() {
        return None;
    }
    let run = source.target.split('@').next()?;
    source.target = format!("{run}@{attempt}");
    Some(source)
}

impl Rule {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.any.iter().chain(&self.all).map(String::as_str)
    }
    pub fn check(&self, sources: &BTreeMap<String, Source>) -> Result<(), String> {
        if !valid_name(&self.key)
            || self.reason.len() > 512
            || self.reason.chars().any(char::is_control)
        {
            return Err("Choose a watch key of 1 to 48 letters, digits, dots, underscores, or hyphens. Start with a letter or digit. Keep the reason on one line.".into());
        }
        let names = self.names().collect::<std::collections::BTreeSet<_>>();
        if names.len() > 8
            || names.len() != self.any.len() + self.all.len()
            || (names.is_empty() && self.after_secs == 0)
        {
            return Err("Choose up to eight distinct sources or set a timer.".into());
        }
        for name in names {
            if resolve(sources, name).is_none() {
                return Err("Use a configured source name or a numbered attempt of a configured GitHub run.".into());
            }
        }
        if [
            self.every_secs,
            self.after_secs,
            self.for_secs,
            self.absent_secs,
            self.debounce_secs,
            self.cooldown_secs,
        ]
        .iter()
        .any(|n| *n != 0 && !(60..=31_622_400).contains(n))
            || self.until > 253_402_300_799
        {
            return Err("Choose watch durations from one minute to 366 days.".into());
        }
        Ok(())
    }
}

impl Watches {
    pub fn resolve(&self, name: &str) -> Option<Source> {
        resolve(&self.sources, name)
    }
    pub fn check(&self) -> Result<(), String> {
        if self.sources.len() > 32 || self.watch.len() + self.wait.len() > 16 {
            return Err("Choose up to 32 sources and 16 watches and waits in total.".into());
        }
        for (name, source) in &self.sources {
            if !valid_name(name) {
                return Err("Choose a short source name starting with a letter or digit.".into());
            }
            source.check()?;
        }
        let mut keys = std::collections::BTreeSet::new();
        for rule in self.watch.iter().chain(&self.wait) {
            rule.check(&self.sources)?;
            if !keys.insert(&rule.key) {
                return Err("Use a different key for each watch and wait.".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(text: &str) -> Result<Watches, String> {
        let w: Watches = serde_json::from_str(text).map_err(|e| e.to_string())?;
        w.check()?;
        Ok(w)
    }
    #[test]
    fn references_cannot_change_host_or_job() {
        let w=parse(r#"{"sources":{"ci":{"kind":"github_run","target":"a/b#12"}},"wait":[{"key":"review","any":["ci@2"]}]}"#).unwrap();
        assert_eq!(w.resolve("ci@3").unwrap().target, "a/b#12@3");
        for name in [
            "ci@0",
            "ci@",
            "ci@3?foo",
            "ci@123@1",
            "ci#2",
            "ci@-1",
            "ci@4294967296",
            "x",
            "",
        ] {
            assert!(w.resolve(name).is_none());
        }
    }
    #[test]
    fn reject_unpinned_programs_paths_and_ambiguous_operations() {
        for source in [
            r#"{"kind":"command","target":"run.sh"}"#,
            r#"{"kind":"file","target":"./.env"}"#,
            r#"{"kind":"file","target":"private/credentials.json"}"#,
            r#"{"kind":"file","target":"server.KEY"}"#,
            r#"{"kind":"file","target":"a/../config"}"#,
            r#"{"kind":"http","target":"https://example.com/health?x=1"}"#,
            r#"{"kind":"http","target":"http://example.com/"}"#,
            r#"{"kind":"http","target":"https://abc@example.com/"}"#,
            r#"{"kind":"calendar","target":"daily@25:10"}"#,
            r#"{"kind":"event","target":"session."}"#,
            r#"{"kind":"event","target":"session.ended@session"}"#,
            r#"{"kind":"event","target":"session..ended"}"#,
            r#"{"kind":"github_run","target":"bad_org/x#42"}"#,
            r#"{"kind":"github_run","target":"../x#42"}"#,
            r#"{"kind":"work","target":"2","test":"gt","value":"NaN"}"#,
        ] {
            let src: Source = serde_json::from_str(source).unwrap();
            assert!(src.check().is_err(), "{source}");
        }
        assert!(
            parse(
                r#"{"watch":[{"key":"a","after_secs":60}],"wait":[{"key":"a","after_secs":90}]}"#
            )
            .is_err()
        );
        assert!(parse(r#"{"watch":[{"key":"missing","all":["unknown"]}]}"#).is_err());
    }
}
