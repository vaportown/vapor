// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{AppLayout, Command, Key, LocalApp, Mods, item_fields};
use crate::forum_panel::clean;
use unicode_segmentation::UnicodeSegmentation;
use vapor_app_core::local_apps::AppValues;
use vapor_proto::portable_app::{AppField, MAX_APP_BYTES};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Create,
    Open,
    Edit,
    Add,
    EditItem,
    Save,
}

#[derive(Clone)]
pub(super) enum Input {
    Text(String),
    Layout(AppLayout),
    Show(AppField, bool),
}

#[derive(Clone)]
pub(super) struct Form {
    pub purpose: Purpose,
    pub fields: Vec<(&'static str, Input)>,
    pub focus: usize,
    pub cursor: usize,
}

pub(super) fn field_name(field: AppField) -> &'static str {
    match field {
        AppField::Note => "Note",
        AppField::Url => "Link",
        AppField::Date => "Date",
        AppField::Tag => "Tag",
        AppField::Author => "Author",
    }
}

impl Form {
    pub fn new(purpose: Purpose, current: Option<(&LocalApp, usize)>) -> Self {
        let text = |value: &str| Input::Text(value.to_owned());
        let fields = match purpose {
            Purpose::Create => vec![("Name", text(""))],
            Purpose::Open | Purpose::Save => vec![("File", text(""))],
            Purpose::Edit => {
                let app = &current.expect("editing an app").0.view;
                let mut fields = vec![
                    ("Name", text(&app.name)),
                    ("Layout", Input::Layout(app.layout)),
                    ("Item label", text(&app.item_label)),
                ];
                for field in [
                    AppField::Note,
                    AppField::Url,
                    AppField::Date,
                    AppField::Tag,
                    AppField::Author,
                ] {
                    fields.push((
                        field_name(field),
                        Input::Show(field, app.fields.contains(&field)),
                    ));
                }
                fields
            }
            Purpose::Add | Purpose::EditItem => {
                let (app, index) = current.expect("adding to an app");
                let values = if purpose == Purpose::EditItem {
                    app.items[index].values.clone()
                } else {
                    AppValues::default()
                };
                let mut fields = vec![("Title", Input::Text(values.title))];
                for field in item_fields(&app.view) {
                    let value = match field {
                        AppField::Note => &values.note,
                        AppField::Url => &values.url,
                        AppField::Date => &values.date,
                        AppField::Tag => &values.tag,
                        AppField::Author => continue,
                    };
                    fields.push((field_name(field), text(value)));
                }
                fields
            }
        };
        let mut form = Self {
            purpose,
            fields,
            focus: 0,
            cursor: 0,
        };
        form.select(0);
        form
    }

    pub fn select(&mut self, index: usize) {
        if let Some((_, field)) = self.fields.get(index) {
            self.focus = index;
            self.cursor = match field {
                Input::Text(value) => value.len(),
                _ => 0,
            };
        }
    }

    pub fn text(&self, index: usize) -> &str {
        match &self.fields[index].1 {
            Input::Text(value) => value,
            _ => unreachable!("text input"),
        }
    }

    pub fn insert(&mut self, input: &str) -> Result<(), String> {
        let Input::Text(text) = &mut self.fields[self.focus].1 else {
            return Ok(());
        };
        if input.len() > MAX_APP_BYTES.saturating_sub(text.len()) {
            return Err("Keep each field within 8,192 bytes.".into());
        }
        if clean(input, false) != input {
            return Err("Enter one line without control characters.".into());
        }
        text.insert_str(self.cursor, input);
        self.cursor += input.len();
        Ok(())
    }

    pub fn key(&mut self, key: Key, mods: Mods) -> Result<(), String> {
        if mods == Mods::CONTROL && key == Key::Char('u') {
            if let Input::Text(value) = &mut self.fields[self.focus].1 {
                value.clear();
                self.cursor = 0;
            }
            return Ok(());
        }
        if !(mods - Mods::SHIFT).is_empty() {
            return Ok(());
        }
        let count = self.fields.len();
        match key {
            Key::Tab | Key::Down => self.select((self.focus + 1) % count),
            Key::BackTab | Key::Up => self.select((self.focus + count - 1) % count),
            Key::PageUp => self.select(0),
            Key::PageDown => self.select(count - 1),
            _ => match &mut self.fields[self.focus].1 {
                Input::Layout(layout) if matches!(key, Key::Left | Key::Right | Key::Char(' ')) => {
                    let layouts = [
                        AppLayout::List,
                        AppLayout::Cards,
                        AppLayout::Date,
                        AppLayout::Tag,
                        AppLayout::Author,
                    ];
                    let n = layouts.len();
                    let at = layouts.iter().position(|v| v == layout).unwrap_or(0);
                    *layout = layouts[(at + if key == Key::Left { n - 1 } else { 1 }) % n];
                }
                Input::Show(_, value) if matches!(key, Key::Left | Key::Right | Key::Char(' ')) => {
                    *value = !*value
                }
                Input::Text(value) => {
                    let at = self.cursor;
                    let previous = value[..at]
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(i, _)| i);
                    let next = at + value[at..].graphemes(true).next().map_or(0, str::len);
                    match key {
                        Key::Char(c) => self.insert(c.encode_utf8(&mut [0; 4]))?,
                        Key::Home => self.cursor = 0,
                        Key::End => self.cursor = value.len(),
                        Key::Left => self.cursor = previous,
                        Key::Right => self.cursor = next,
                        Key::Backspace => {
                            value.drain(previous..at);
                            self.cursor = previous;
                        }
                        Key::Delete => {
                            value.drain(at..next);
                        }
                        _ => {}
                    }
                }
                _ => {}
            },
        }
        Ok(())
    }

    pub fn command(&self, current: Option<&LocalApp>, index: usize) -> Result<Command, String> {
        if self.purpose == Purpose::Create {
            return Ok(Command::Create {
                name: self.text(0).trim().to_owned(),
            });
        }
        let local = current.ok_or("Open an app first.")?;
        let app = local.id.clone();
        if self.purpose == Purpose::Edit {
            let mut view = local.view.clone();
            view.name = self.text(0).trim().to_owned();
            view.item_label = self.text(2).trim().to_owned();
            for (_, input) in &self.fields {
                match input {
                    Input::Layout(layout) => view.layout = *layout,
                    Input::Show(field, false) => view.fields.retain(|f| f != field),
                    Input::Show(field, true) if !view.fields.contains(field) => {
                        view.fields.push(*field)
                    }
                    _ => {}
                }
            }
            let source = serde_json::to_string(&view).map_err(|_| "Could not save the design.")?;
            return Ok(Command::Edit { app, source });
        }
        // A design can hide a field without removing its contents from an item.
        let existing = (self.purpose == Purpose::EditItem).then(|| &local.items[index]);
        let mut values = existing.map(|row| row.values.clone()).unwrap_or_default();
        values.title = self.text(0).trim().to_owned();
        for (i, field) in item_fields(&local.view)
            .filter(|f| *f != AppField::Author)
            .enumerate()
        {
            let value = self.text(i + 1).to_owned();
            match field {
                AppField::Note => values.note = value,
                AppField::Url => values.url = value,
                AppField::Date => values.date = value,
                AppField::Tag => values.tag = value,
                AppField::Author => {}
            }
        }
        Ok(Command::SaveItem {
            app,
            id: existing.map(|row| row.id.clone()),
            values,
        })
    }
}
