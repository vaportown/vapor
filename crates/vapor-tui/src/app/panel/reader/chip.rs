// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The temporary reading is local to this turn. Returning never rewrites the
//! panel or the agent's tab choices, even when a response is late.
use super::super::{Panel, Tab};
use super::*;
use vapor_library::references::Target;

impl TuiState {
    /// A citation opened from a focused app returns to that app first.
    /// A link from a session can release the reader straight to the reply.
    pub(crate) fn returns_to_panel(&self) -> bool {
        self.panel
            .return_to_turn
            .as_ref()
            .is_some_and(|prior| prior.focused && !prior.collapsed)
    }

    pub(crate) fn temporary_reader_shortcuts(&self) -> Option<&'static [&'static str]> {
        self.panel.return_to_turn.as_ref()?;
        Some(match &self.panel.reader.editing {
            Some(Edit::Search(_)) => &["Ctrl+U clear", "Backspace delete"],
            Some(_) => &["Esc cancel"],
            None => &["↑↓ browse", "Space collapse", "- = resize"],
        })
    }

    // spec[impl library.reader.open]
    pub(in crate::app) fn open_reading_chip(&mut self, target: Target) {
        if !self.can_open_reading_chip() {
            return;
        }
        self.show_saved_reading(target);
    }

    pub(in crate::app::panel) fn show_saved_reading(&mut self, target: Target) {
        let Some(owner) = self.panel.owner.clone() else {
            return;
        };
        let action = match target {
            Target::Saved { id, page } => Action::Open(App::Links, id, page),
            Target::Public(url) => Action::FindAddress(url),
        };
        let mut current = std::mem::take(&mut self.panel);
        // Returning from a citation must use the current installation. Neither
        // private titles nor an earlier worker reply travel with the saved tab.
        current.clear_custom();
        // Ignore any routine refresh in flight and recheck the panel on return.
        let refresh = current.refresh;
        if current.pending.take().is_some() {
            current.refresh = None;
        }
        self.panel = Shared {
            focused: true,
            height: current.height,
            refresh,
            panel: Some(Panel {
                revision: 0,
                subject: owner.subject.clone(),
                focus: None,
                tabs: vec![Tab {
                    id: "reading".into(),
                    app: App::Links,
                    title: "Links".into(),
                    target: None,
                    pinned: true,
                }],
            }),
            owner: Some(owner),
            return_to_turn: Some(Box::new(current)),
            ..Shared::default()
        };
        self.panel.fetch(action);
    }
}

// A textual match in a summary or a URL prefix is not a saved reference.
// Prefer a unique kept item over proposals for the same address. On any
// ambiguity the person can browse the list and choose the right item.
pub(super) fn match_address(result: &Value, address: &str) -> Option<Data> {
    let rows = result["hits"].as_array()?;
    if rows.len() >= 100 || result["mode"] == "semantic" {
        return None;
    }
    let mut kept = None;
    let mut suggestion = None;
    let mut multiple = false;
    for row in rows {
        let item = &row["item"];
        if item["url"] != address {
            continue;
        }
        let record = id(item)?;
        if item["kept"].as_bool()? {
            if kept.replace(record).is_some() {
                return None;
            }
        } else if suggestion.replace(record).is_some() {
            multiple = true;
        }
    }
    let id = kept.or(if multiple { None } else { suggestion })?;
    Some(Data::Address(id, address.to_owned()))
}
