// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Result, storage};
use crate::portable_app::{label, supported, verify_release};
use serde::{Deserialize, Serialize};
use vapor_proto::local_apps::{AppItem, AppValues, LocalApp};
use vapor_proto::portable_app::{AppDefinition, AppRelease};

const MAX_HISTORY: usize = 20;
const MAX_ITEMS: usize = 1000;
const MISSING: &str = "This item is missing. Reload your apps.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    pub id: String,
    pub view: AppDefinition,
    pub release: Option<AppRelease>,
    items: Vec<AppItem>,
    history: Vec<AppDefinition>,
}

impl Stored {
    pub fn new(view: AppDefinition, release: Option<AppRelease>) -> Result<Self> {
        Ok(Self {
            id: storage::id()?,
            view,
            release,
            items: vec![],
            history: vec![],
        })
    }

    pub fn valid(&self) -> bool {
        supported(&self.view)
            && self.history.len() <= MAX_HISTORY
            && self
                .history
                .iter()
                .all(|v| v.id == self.view.id && supported(v))
            && self.items.len() <= MAX_ITEMS
            && self.items.iter().all(|item| validate(&item.values).is_ok())
            && self.release.as_ref().map_or(self.view.version == 1, |r| {
                r.definition.id == self.view.id
                    && r.definition.version == self.view.version
                    && r.reusable
                    && serde_json::to_vec(r).is_ok_and(|bytes| verify_release(&bytes).is_ok())
            })
    }

    pub fn mine(&self, publisher: &str) -> bool {
        self.release
            .as_ref()
            .is_none_or(|r| r.publisher == publisher)
    }

    pub fn snapshot(self, publisher: &str) -> LocalApp {
        LocalApp {
            mine: self.mine(publisher),
            id: self.id,
            view: self.view,
            base: self.release.map(|r| r.definition),
            items: self.items,
            history: self.history,
        }
    }

    pub fn edit(&mut self, next: AppDefinition) {
        if next != self.view {
            self.history
                .insert(0, std::mem::replace(&mut self.view, next));
            self.history.truncate(MAX_HISTORY);
        }
    }

    pub fn restore(&mut self, index: u32) -> Result<()> {
        let mut next = self
            .history
            .get(index as usize)
            .ok_or("Choose a design from this app’s history.")?
            .clone();
        next.version = self.view.version;
        self.edit(next);
        Ok(())
    }

    pub fn save(&mut self, id: Option<String>, values: AppValues) -> Result<()> {
        validate(&values)?;
        if let Some(id) = id {
            self.item(&id)?.values = values;
        } else {
            if self.items.len() >= MAX_ITEMS {
                return Err("This app holds up to 1,000 items.");
            }
            self.items.insert(
                0,
                AppItem {
                    id: storage::id()?,
                    values,
                    favorite: false,
                },
            );
        }
        Ok(())
    }

    pub fn item(&mut self, id: &str) -> Result<&mut AppItem> {
        self.items.iter_mut().find(|i| i.id == id).ok_or(MISSING)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        let index = self.items.iter().position(|i| i.id == id).ok_or(MISSING)?;
        self.items.remove(index);
        Ok(())
    }
}

fn calendar_day(date: &str) -> bool {
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let year = date[..4].parse::<u32>().unwrap_or_default();
    let day = date[8..].parse::<u32>().unwrap_or_default();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let max = match &date[5..7] {
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        "04" | "06" | "09" | "11" => 30,
        "02" if leap => 29,
        "02" => 28,
        _ => 0,
    };
    year > 0 && (1..=max).contains(&day)
}

fn link(url: &str) -> bool {
    if !label(url, 1024) || url.contains('\\') || url.contains(char::is_whitespace) {
        return false;
    }
    url.parse::<http::Uri>().is_ok_and(|uri| {
        uri.scheme() == Some(&http::uri::Scheme::HTTPS)
            && uri
                .authority()
                .is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
    })
}

fn validate(values: &AppValues) -> Result<()> {
    if !label(&values.title, 120) {
        return Err("Enter a title of up to 120 characters.");
    }
    if !values.note.is_empty() && !label(&values.note.replace('\n', " "), 1500) {
        return Err("Enter a note of up to 1,500 characters.");
    }
    if !values.tag.is_empty() && !label(&values.tag, 40) {
        return Err("Enter a tag of up to 40 characters.");
    }
    if !values.date.is_empty() && !calendar_day(&values.date) {
        return Err("Enter a date as YYYY-MM-DD.");
    }
    if !values.url.is_empty() && !link(&values.url) {
        return Err("Enter an HTTPS link of up to 1,024 characters.");
    }
    Ok(())
}
