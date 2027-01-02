// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The first-run list in the native reader. A numbered link can only
//! turn one of the editable items in this exact instance of the list.
use super::{Chosen, Item, List, Setting, Settings, What, quality_heading};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defaults {
    settings: Settings,
    chosen: Chosen,
    list: List,
    pub(crate) saving: bool,
}

impl Defaults {
    pub(crate) fn new(
        settings: &Settings,
        chosen: &Chosen,
        list: List,
        saving: bool,
    ) -> Option<Self> {
        if settings.confirmed
            || !list.setup
            || list.items.is_empty()
            || !list.items.iter().any(|i| matches!(i.what, What::Switch(_)))
            || Setting::FIRST_RUN.iter().any(|&key| {
                settings
                    .rows
                    .iter()
                    .filter(|r| r.setting == key)
                    .nth(1)
                    .is_some()
            })
        {
            return None;
        }
        Some(Self {
            settings: settings.clone(),
            chosen: chosen.clone(),
            list,
            saving,
        })
    }

    fn action(&self, item: &Item) -> Option<String> {
        if self.saving || item.fixed || item.idle {
            return None;
        }
        let name = item.what.label();
        match item.what {
            What::Switch(_) => Some(format!(
                "Turn {} {name}",
                if item.on { "off" } else { "on" }
            )),
            What::Quality(_) if !item.on => Some(format!("Use {name}")),
            _ => None,
        }
    }

    pub(crate) fn options(&self) -> Vec<String> {
        self.list
            .items
            .iter()
            .filter_map(|item| self.action(item))
            .collect()
    }

    pub(crate) fn item(&self, index: usize) -> Option<Item> {
        self.list
            .items
            .iter()
            .filter(|i| self.action(i).is_some())
            .nth(index)
            .cloned()
    }

    /// Include even the sentences that a short terminal puts in the footer.
    /// No abbreviated label can replace a permission or price disclosure.
    pub(crate) fn describe(&self, mut line: impl FnMut(u8, String, Option<usize>)) {
        let mut quality = false;
        let mut switches = false;
        let mut choice = 0;
        for item in &self.list.items {
            let state = match item.what {
                What::Quality(_) => {
                    if !quality {
                        quality = true;
                        line(2, quality_heading(), None);
                        for sentence in &self.list.about {
                            line(1, sentence.clone(), None);
                        }
                    }
                    if item.on { "Selected" } else { "Available" }
                }
                What::Switch(_) => {
                    if !switches {
                        switches = true;
                        line(2, self.list.switches.into(), None);
                    }
                    if item.on { "On" } else { "Off" }
                }
                What::NewSessions | What::Review => continue,
            };
            let action = self.action(item).map(|_| {
                choice += 1;
                choice - 1
            });
            line(2, format!("{}  ·  {state}", item.what.label()), action);
            if !item.says.is_empty() {
                line(1, item.says.clone(), None);
            }
            if !item.more.is_empty() {
                line(1, item.more.clone(), None);
            }
        }
    }
}
