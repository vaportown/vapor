// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crossterm::event::KeyCode;
use ratatui::text::Line;

// spec[impl summary.final.fallback] spec[impl helper.vendor-setting]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarySetup {
    pub host: String,
    pub all: bool,
    models: Vec<(String, Vec<String>)>,
    model: usize,
    effort: usize,
}

impl SummarySetup {
    pub fn new(host: String, mut models: Vec<(String, Vec<String>)>) -> Self {
        models.retain(|(_, levels)| !levels.is_empty());
        Self {
            host,
            all: false,
            models,
            model: 0,
            effort: 0,
        }
    }

    pub fn selected(&self) -> Option<(&str, &str)> {
        let (model, levels) = self.models.get(self.model)?;
        Some((model, levels.get(self.effort)?))
    }

    pub(super) fn has_models(&self) -> bool {
        self.models.len() > 1
    }

    pub(super) fn has_efforts(&self) -> bool {
        self.models
            .get(self.model)
            .is_some_and(|(_, levels)| levels.len() > 1)
    }

    pub(super) fn change(&mut self, key: KeyCode) -> bool {
        let Some((_, levels)) = self.models.get(self.model) else {
            return false;
        };
        match key {
            KeyCode::Char('a') => self.all = !self.all,
            KeyCode::Char('m') if self.has_models() => {
                self.model = (self.model + 1) % self.models.len();
                self.effort = 0;
            }
            KeyCode::Char('e') if self.has_efforts() => {
                self.effort = (self.effort + 1) % levels.len()
            }
            _ => return false,
        }
        true
    }

    fn sources(&self) -> &'static str {
        if self.all {
            "Claude Code, Codex, and Antigravity"
        } else {
            "Claude Code only"
        }
    }

    pub(super) fn options(&self) -> Vec<Line<'static>> {
        let Some((model, effort)) = self.selected() else {
            return vec![
                "Vapor can show original replies without a summary model.".into(),
                "A ready Claude Code login with Sonnet is required for summaries. Check logins and quota, then run vapor history auto-summaries models.".into(),
            ];
        };
        vec![
            "Recommended · Summaries from Claude Sonnet".into(),
            "Example · Exported 42 receipts. Two need a project.".into(),
            "With summaries off, read the original reply from the session.".into(),
            Line::default(),
            format!("Sources · {}", self.sources()).into(),
            format!("Model · {model} · {effort} reasoning effort").into(),
            "Up to 2 fuel per turn and 20 per UTC day. Review before sending.".into(),
        ]
    }

    pub(super) fn disclosure(&self) -> Vec<Line<'static>> {
        let Some((model, effort)) = self.selected() else {
            return Vec::new();
        };
        vec![
            format!("New local conversations · {}",self.sources()).into(),
            format!("Claude Sonnet · {model} · {effort} reasoning effort").into(),
            "Claude receives scrubbed requests and replies, attachment labels, the turn number, and recent chapter summaries. Files stay here.".into(),
            "Allow up to 2 fuel per turn and 20 per UTC day. To stop, run vapor history auto-summaries off.".into(),
        ]
    }
}
