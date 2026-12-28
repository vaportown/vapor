// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Prompts that started from this field, newest first.

use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;

const COUNT: usize = 100;
const EACH: usize = 32 * 1024;
const TOTAL: usize = 256 * 1024;

/// The field owns the current text. Only sent prompts go into the saved list.
#[derive(Clone, Default, Serialize)]
#[serde(transparent)]
pub struct History {
    sent: VecDeque<String>,
    // Parallel to sent. Keep the Up history readable by older screens.
    #[serde(skip)]
    excluded: VecDeque<bool>,
    /// Zero means the draft, one means the newest prompt.
    #[serde(skip)]
    depth: usize,
    #[serde(skip)]
    draft: String,
}

impl fmt::Debug for History {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("History")
            .field("count", &self.sent.len())
            .field("depth", &self.depth)
            .finish_non_exhaustive()
    }
}

fn keep(text: &str, adjacent: Option<&String>) -> bool {
    !text.is_empty() && text.len() <= EACH && adjacent.is_none_or(|other| other != text)
}

impl History {
    pub(crate) fn for_projects(&self) -> impl Iterator<Item = &str> {
        self.sent
            .iter()
            .zip(&self.excluded)
            .filter_map(|(prompt, excluded)| (!excluded).then_some(prompt.as_str()))
    }

    pub(crate) fn exclusions(&self) -> &VecDeque<bool> {
        &self.excluded
    }

    pub(crate) fn restore_exclusions(&mut self, flags: &serde_json::Value) {
        // Earlier screens saved the text alone. Only new entries have a
        // known destination to check against the project named in the text.
        if let Some(flags) = flags.as_array() {
            self.excluded = flags
                .iter()
                .take(self.sent.len())
                .map(|v| v.as_bool().unwrap_or(true))
                .collect();
        }
    }

    pub(crate) fn exclude_from_projects(&mut self, prompt: &str) {
        self.excluded.resize(self.sent.len(), true);
        for (text, excluded) in self.sent.iter().zip(&mut self.excluded) {
            if text == prompt {
                *excluded = true;
            }
        }
    }

    /// Call on a successful start reply. Refused and pending prompts stay with the field.
    pub fn started(&mut self, prompt: &str) {
        if !keep(prompt, self.sent.front()) {
            return;
        }
        self.sent.push_front(prompt.to_owned());
        self.excluded.push_front(false);
        let mut bytes: usize = self.sent.iter().map(String::len).sum();
        while self.sent.len() > COUNT || bytes > TOTAL {
            bytes -= self.sent.pop_back().unwrap().len();
        }
        self.excluded.truncate(self.sent.len());
        // A reply can arrive during a walk. If the displayed entry fell off
        // the end, Down should still reach the oldest remaining prompt.
        if self.browsing() {
            self.depth = (self.depth + 1).min(self.sent.len() + 1);
        }
    }

    pub fn browsing(&self) -> bool {
        self.depth != 0
    }

    // A late reply can evict the entry on screen. Older histories lack flags.
    // Keep the folder unless the recalled request has a known destination.
    pub(crate) fn allows_project(&self) -> bool {
        !self.browsing() || self.excluded.get(self.depth - 1) == Some(&false)
    }

    /// Call when the person changes or submits the field, including a recalled prompt.
    pub fn edited(&mut self) {
        self.depth = 0;
        self.draft = String::new();
    }

    pub fn older(&mut self, now_in_the_field: &str) -> Option<&str> {
        let older = self.sent.get(self.depth)?;
        if self.depth == 0 {
            now_in_the_field.clone_into(&mut self.draft);
        }
        self.depth += 1;
        Some(older)
    }

    pub fn newer(&mut self) -> Option<&str> {
        self.depth = self.depth.checked_sub(1)?;
        if self.depth == 0 {
            Some(&self.draft)
        } else {
            self.sent.get(self.depth - 1).map(String::as_str)
        }
    }
}

// A newer version can have larger limits. Read newest first and skip the
// tail without allocating a second list or trusting the saved length.
impl<'de> Deserialize<'de> for History {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Prompts;

        impl<'de> Visitor<'de> for Prompts {
            type Value = History;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of prompts")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<History, A::Error> {
                #[derive(Deserialize)]
                #[serde(transparent)]
                struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

                let mut history = History::default();
                let mut left = TOTAL;
                while history.sent.len() < COUNT && left > 0 {
                    let Some(Text(text)) = seq.next_element()? else {
                        return Ok(history);
                    };
                    if !keep(&text, history.sent.back()) {
                        continue;
                    }
                    if text.len() > left {
                        break;
                    }
                    left -= text.len();
                    history.sent.push_back(text.into_owned());
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(history)
            }
        }

        deserializer.deserialize_seq(Prompts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{json, to_value};

    #[test]
    fn only_consecutive_repeats_collapse_and_down_returns_the_whole_draft() {
        let mut history = History::default();
        assert_eq!(history.older("draft"), None);
        assert_eq!(history.newer(), None);
        for prompt in ["one", "one", "two", "one"] {
            history.started(prompt);
        }
        let draft = "many lines\n".repeat(4_000);
        assert_eq!(history.older(&draft), Some("one"));
        assert!(history.browsing());
        assert_eq!(history.older("one"), Some("two"));
        assert_eq!(history.older("two"), Some("one"));
        assert_eq!(history.older("one"), None);
        assert_eq!(history.newer(), Some("two"));
        assert_eq!(history.newer(), Some("one"));
        assert_eq!(history.newer(), Some(draft.as_str()));
        assert_eq!(history.newer(), None);
        assert!(!history.browsing());
    }

    #[test]
    fn a_success_reply_during_recall_keeps_the_current_place() {
        let mut history = History::default();
        history.started("first");
        history.started("second");
        assert_eq!(history.older("draft"), Some("second"));
        history.started("third");
        history.started("third");
        assert_eq!(history.older("second"), Some("first"));
        assert_eq!(history.newer(), Some("second"));
        assert_eq!(history.newer(), Some("third"));
        assert_eq!(history.newer(), Some("draft"));
    }

    #[test]
    fn editing_a_recalled_prompt_makes_it_the_next_draft() {
        let mut history = History::default();
        history.started("old");
        assert_eq!(history.older(""), Some("old"));
        history.edited();
        assert!(!history.browsing());
        assert_eq!(history.newer(), None);
        assert_eq!(history.older("changed"), Some("old"));
        assert_eq!(history.newer(), Some("changed"));
        assert_eq!(to_value(history).unwrap(), json!(["old"]));
    }

    #[test]
    fn a_late_start_can_evict_the_displayed_prompt_without_losing_the_way_back() {
        let mut history = History::default();
        for n in 0..100 {
            history.started(&n.to_string());
        }
        let mut field = String::from("draft");
        while let Some(older) = history.older(&field) {
            field = older.to_owned();
        }
        assert_eq!(field, "0");
        history.started("100");
        history.started("101");
        assert!(!history.allows_project());
        assert_eq!(history.older(&field), None);
        for n in 2..=101 {
            assert_eq!(history.newer().unwrap(), n.to_string());
            assert!(history.allows_project());
        }
        assert_eq!(history.newer(), Some("draft"));
        assert_eq!(history.newer(), None);
    }

    // [prompt.choice]
    #[test]
    fn unknown_destinations_stay_unknown_after_an_unrelated_start() {
        let mut history = History::deserialize(&json!(["Fix Orchard"])).unwrap();
        assert_eq!(history.older(""), Some("Fix Orchard"));
        assert!(!history.allows_project());
        history.started("another task");
        history.exclude_from_projects("another task");
        assert!(!history.allows_project());
        assert_eq!(history.for_projects().count(), 0);
        history.edited();
        assert!(history.allows_project());
    }

    #[test]
    fn save_and_restore_keep_only_started_prompts_and_bound_a_longer_list() {
        let mut history = History::default();
        history.started("sent");
        assert_eq!(history.older("private draft"), Some("sent"));
        let saved = to_value(&history).unwrap();
        assert_eq!(saved, json!(["sent"]));
        let mut restored = History::deserialize(&saved).unwrap();
        assert!(!restored.browsing());
        assert_eq!(restored.older("new draft"), Some("sent"));
        assert_eq!(restored.newer(), Some("new draft"));

        let many: Vec<_> = (0..300).map(|n| n.to_string()).collect();
        let mut restored: History = serde_json::from_value(json!(many)).unwrap();
        assert_eq!(to_value(&restored).unwrap(), json!(many[..100]));
        restored.started("new");
        assert_eq!(restored.sent.len(), 100);
        assert_eq!(restored.sent.back().unwrap(), "98");
        assert!(serde_json::from_str::<History>(r#"["ok", {}]"#).is_err());
        assert!(
            History::deserialize(&json!(null))
                .unwrap_or_default()
                .sent
                .is_empty()
        );
    }

    #[test]
    fn limits_count_utf8_bytes_and_keep_the_newest_whole_prompts() {
        let full = "é".repeat(16 * 1024);
        let oversized = format!("{full}x");
        let mut history = History::default();
        for _ in 0..4 {
            history.started("a");
            history.started(&full);
        }
        history.started(&oversized);
        assert_eq!(history.sent.len(), 8);
        let large: Vec<_> = ('a'..='h')
            .map(|ch| ch.to_string().repeat(32 * 1024))
            .collect();
        let mut history = History::default();
        for prompt in large.iter().rev() {
            history.started(prompt);
        }
        assert_eq!(to_value(&history).unwrap(), json!(large));
        history.started("x");
        assert_eq!(history.sent.len(), 8);
        assert_eq!(history.sent.back(), Some(&large[6]));

        let mut saved = vec![oversized, String::from("x"), String::from("x")];
        saved.extend(large);
        saved.push(String::from("older"));
        let restored: History =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(restored.sent, history.sent);
    }

    proptest! {
        #[test]
        fn every_walk_returns_the_latest_draft(
            texts in prop::collection::vec("(?s).{0,48}", 1..12),
            actions in prop::collection::vec((0u8..5, any::<u8>()), 0..250),
        ) {
            let mut history = History::default();
            let mut started = Vec::new();
            let mut field = texts[0].clone();
            let mut draft = field.clone();
            for (action, index) in actions {
                let text = &texts[usize::from(index) % texts.len()];
                match action {
                    0 => {
                        history.started(text);
                        if !text.is_empty() {
                            started.push(text);
                        }
                    }
                    1 => {
                        history.edited();
                        field.clone_from(text);
                        draft.clone_from(text);
                    }
                    2 | 3 => {
                        if let Some(older) = history.older(&field) {
                            field = older.to_owned();
                        }
                    }
                    _ => {
                        if let Some(newer) = history.newer() {
                            field = newer.to_owned();
                        }
                    }
                }
                if !history.browsing() {
                    prop_assert_eq!(&field, &draft);
                }
                prop_assert!(history.sent.len() <= 100);
                prop_assert!(history.sent.iter().all(|p| p.len() <= 32 * 1024));
                prop_assert!(history.sent.iter().map(String::len).sum::<usize>() <= 256 * 1024);
                prop_assert!(!history.sent.iter().zip(history.sent.iter().skip(1)).any(|(a, b)| a == b));
            }
            while let Some(newer) = history.newer() {
                field = newer.to_owned();
            }
            prop_assert_eq!(field, draft);
            prop_assert!(!history.browsing());
            started.dedup();
            started.reverse();
            started.truncate(100);
            let saved = to_value(&history).unwrap();
            prop_assert_eq!(&saved, &json!(started));
            prop_assert_eq!(History::deserialize(&saved).unwrap().sent, history.sent);
        }
    }
}
