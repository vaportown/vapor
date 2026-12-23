// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session keeps its model, effort, and ultracode through every move and restore, also
//! when the person changed them inside the client. The client's own record says what they
//! are, and each later launch of that client gets them as options.

use serde::{Deserialize, Serialize};
use std::path::Path;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Effort, Family};
use vapor_proto::{AccountRecord, ProviderKind};
use vapor_providers::{claude_running, codex_running, manager_turn, model_cache};

/// What a client last ran with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    model: Option<String>,
    effort: Option<String>,
}

/// Reads conversation `id` that `login`'s client had in `cwd`.
pub(super) fn read(login: &AccountRecord, home: &Path, cwd: &str, id: &str) -> Option<Kept> {
    let path = manager_turn::transcript(login, home, cwd, id)?;
    let found = match login.provider {
        ProviderKind::Claude => claude_running::running(&path),
        ProviderKind::Codex => codex_running::running(&path),
        // Antigravity names its level in the model, and its record names neither.
        ProviderKind::Antigravity => None,
    }?;
    Some(Kept {
        model: found.model,
        effort: match found.ultracode {
            true => Some("ultracode".into()),
            false => found.effort,
        },
    })
}

impl Kept {
    /// The model and effort that a lease has to have room for, when the client is
    /// `provider` and its model is of a family that Vapor knows.
    pub(super) fn started(&self, provider: ProviderKind) -> Option<Started> {
        let model = self.model.as_deref()?;
        let client = model_cache::client(provider);
        let family = Family::ALL.into_iter().find(|family| {
            family.client() == client
                && model
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case(family.name()))
        })?;
        let effort = Effort::ALL
            .into_iter()
            .find(|effort| Some(effort.name()) == self.effort.as_deref());
        Some(Started { family, effort })
    }

    /// Leaves out what the person's own options already set.
    pub(super) fn unless_set_by(mut self, kind: ProviderKind, args: &[String]) -> Self {
        for (_, _, is_model) in settings(kind, args) {
            match is_model {
                true => self.model = None,
                false => self.effort = None,
            }
        }
        self
    }

    /// Puts these settings in `args`, in place of any that are there.
    pub(super) fn apply(&self, kind: ProviderKind, args: &mut Vec<String>) {
        for (start, words, is_model) in settings(kind, args).into_iter().rev() {
            let kept = if is_model { &self.model } else { &self.effort };
            if kept.is_some() {
                args.drain(start..start + words);
            }
        }
        let mut new = Vec::new();
        if let Some(model) = &self.model {
            new.extend(["--model".to_owned(), model.clone()]);
        }
        if let Some(effort) = &self.effort {
            match kind {
                ProviderKind::Codex => new.extend([
                    "-c".to_owned(),
                    format!("model_reasoning_effort=\"{effort}\""),
                ]),
                _ => new.extend(["--effort".to_owned(), effort.clone()]),
            }
        }
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(end..end, new);
    }
}

/// Where `args` set the model or the effort: the first word, how many words, and whether
/// it is the model.
fn settings(kind: ProviderKind, args: &[String]) -> Vec<(usize, usize, bool)> {
    let mut found = Vec::new();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    for (i, arg) in args[..end].iter().enumerate() {
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let words = if joined.is_some() { 1 } else { 2 };
        let value = joined.or_else(|| args.get(i + 1).map(String::as_str));
        let is_model = match (kind, name) {
            (_, "--model") | (ProviderKind::Codex, "-m") => true,
            (ProviderKind::Claude | ProviderKind::Antigravity, "--effort") => false,
            (ProviderKind::Codex, "-c" | "--config")
                if value.is_some_and(|v| v.starts_with("model_reasoning_effort=")) =>
            {
                false
            }
            _ => continue,
        };
        found.push((i, words.min(end - i), is_model));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(model: &str, effort: &str) -> Kept {
        Kept {
            model: Some(model.into()),
            effort: Some(effort.into()),
        }
    }

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn what_the_client_ran_with_replaces_what_it_was_started_with() {
        let mut args = words("--model opus --verbose --effort=low -- --model x");
        kept("claude-fable-5-5", "ultracode").apply(ProviderKind::Claude, &mut args);
        assert_eq!(
            args,
            words("--verbose --model claude-fable-5-5 --effort ultracode -- --model x")
        );
        let mut args = words("-m old -c model_reasoning_effort=low -c other=1");
        kept("gpt-6-sol", "high").apply(ProviderKind::Codex, &mut args);
        assert_eq!(
            args,
            words("-c other=1 --model gpt-6-sol -c model_reasoning_effort=\"high\"")
        );
        assert_eq!(
            kept("claude-fable-5-5", "high")
                .unless_set_by(ProviderKind::Claude, &words("--model opus")),
            Kept {
                model: None,
                effort: Some("high".into())
            }
        );
        assert_eq!(
            kept("claude-fable-5-5", "max").started(ProviderKind::Claude),
            Some(Started {
                family: Family::Fable,
                effort: Some(Effort::Max)
            })
        );
    }
}
