// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local page, outside the session, plugin, and daemon action paths.
//! Only an explicit Open reads a file. Keep its verified bytes until the
//! person accepts or dismisses the preview, even if the path changes.

mod files;
mod form;
#[cfg(test)]
mod tests;
mod view;

use std::{cell::Cell, path::PathBuf};

use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use vapor_app_core::local_apps::{
    AppProperty, AppReview, AppReviewKind as Kind, AppsCommand as Command, AppsReply, AppsRequest,
    LocalApp, execute,
};
use vapor_proto::portable_app::{AppDefinition, AppField, AppLayout};

use form::{Form, Purpose};

#[derive(Clone)]
enum Screen {
    Library,
    Items,
    Form(Box<Form>),
    RemoveApp,
    RemoveItem,
    History(usize),
    Review,
}

#[derive(Clone)]
struct Preview {
    review: AppReview,
    /// Only an incoming file has bytes before the person chooses Save.
    incoming: Option<String>,
    /// Persist failures can retry with the exact same signed release.
    signed: Option<String>,
    selection: Option<Vec<AppProperty>>,
    available: Vec<AppProperty>,
    original: bool,
    source: bool,
    scroll: usize,
    last: Cell<usize>,
}

#[derive(Clone)]
pub(crate) struct AppsPage {
    directory: PathBuf,
    revision: Option<u64>,
    library: Vec<LocalApp>,
    app: usize,
    item: usize,
    screen: Screen,
    preview: Option<Preview>,
    notice: Option<Result<String, String>>,
}

// Debugging the workspace must not print a person's app names, drafts, or files.
impl std::fmt::Debug for AppsPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppsPage").finish_non_exhaustive()
    }
}

fn changed(app: &LocalApp) -> Vec<AppProperty> {
    let Some(base) = &app.base else { return vec![] };
    let view = &app.view;
    [
        (AppProperty::Name, view.name != base.name),
        (AppProperty::ItemLabel, view.item_label != base.item_label),
        (AppProperty::Layout, view.layout != base.layout),
        (AppProperty::Fields, view.fields != base.fields),
    ]
    .into_iter()
    .filter_map(|(field, diff)| diff.then_some(field))
    .collect()
}

impl AppsPage {
    pub(crate) fn open(directory: PathBuf) -> Self {
        let mut page = Self {
            directory,
            revision: None,
            library: vec![],
            app: 0,
            item: 0,
            screen: Screen::Library,
            preview: None,
            notice: None,
        };
        if let Err(message) = page.run(Command::List) {
            page.notice = Some(Err(message));
        }
        page
    }

    pub(crate) fn editing(&self) -> bool {
        matches!(self.screen, Screen::Form(_))
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if let Screen::Form(form) = &mut self.screen {
            self.notice = form.insert(text).err().map(Err);
        }
    }

    fn current(&self) -> &LocalApp {
        &self.library[self.app]
    }

    fn run(&mut self, command: Command) -> Result<(), String> {
        let list = matches!(command, Command::List);
        let new_item = matches!(command, Command::SaveItem { id: None, .. });
        let revision = if list { None } else { self.revision };
        let reply = execute(&self.directory, AppsRequest { revision, command })?;
        self.adopt(reply, new_item);
        self.screen = if list || self.library.is_empty() {
            Screen::Library
        } else {
            Screen::Items
        };
        self.preview = None;
        Ok(())
    }

    fn adopt(&mut self, reply: AppsReply, new_item: bool) {
        let old = self.library.get(self.app);
        let focus = old.map(|app| app.id.clone());
        let mut selected = old
            .and_then(|app| app.items.get(self.item))
            .map(|item| item.id.clone());
        self.revision = Some(reply.revision);
        let target = reply.focus.or_else(|| focus.clone());
        self.library = reply.apps;
        self.app = self
            .library
            .iter()
            .position(|app| Some(&app.id) == target.as_ref())
            .unwrap_or_else(|| self.app.min(self.library.len().saturating_sub(1)));
        self.item = 0;
        if new_item && let Some(app) = self.library.get(self.app) {
            selected = app.items.first().map(|item| item.id.clone());
        }
        for app in &mut self.library {
            let layout = app.view.layout;
            app.items.sort_by(|left, right| {
                right
                    .favorite
                    .cmp(&left.favorite)
                    .then_with(|| match layout {
                        AppLayout::Date if app.view.fields.contains(&AppField::Date) => {
                            left.values.date.cmp(&right.values.date)
                        }
                        AppLayout::Tag if app.view.fields.contains(&AppField::Tag) => {
                            left.values.tag.cmp(&right.values.tag)
                        }
                        _ => std::cmp::Ordering::Equal,
                    })
            });
        }
        if let Some(app) = self.library.get(self.app)
            && focus.as_ref() == Some(&app.id)
        {
            self.item = app
                .items
                .iter()
                .position(|item| Some(&item.id) == selected.as_ref())
                .unwrap_or(0);
        }
    }

    // spec[impl app.share.definition]
    fn review(
        &mut self,
        incoming: Option<String>,
        selection: Option<Vec<AppProperty>>,
    ) -> Result<(), String> {
        let command = match &incoming {
            Some(file) => Command::PreviewOpen { file: file.clone() },
            None => Command::PreviewShare {
                app: self.current().id.clone(),
                selection: selection.clone(),
            },
        };
        let reply = execute(
            &self.directory,
            AppsRequest {
                revision: self.revision,
                command,
            },
        )?;
        let review = reply
            .review
            .ok_or("Open the app again to review its design.")?;
        let (available, selection) = match review.kind {
            Kind::Proposal => {
                let allowed: Vec<_> = review
                    .changes
                    .iter()
                    .copied()
                    .filter(|key| !review.conflicts.contains(key))
                    .collect();
                (allowed.clone(), Some(allowed))
            }
            Kind::Suggest => (changed(self.current()), selection),
            _ => (vec![], None),
        };
        let original = review.kind == Kind::Share && !self.current().mine;
        self.preview = Some(Preview {
            review,
            incoming,
            signed: None,
            available,
            selection,
            original,
            source: false,
            scroll: 0,
            last: Cell::new(0),
        });
        self.screen = Screen::Review;
        Ok(())
    }

    fn save(&mut self, path: &str) -> Result<(), String> {
        let destination = files::Destination::new(path)?;
        let app = self.current().id.clone();
        let preview = self.preview.as_ref().expect("save follows a preview");
        if preview.signed.is_none() {
            let command = Command::Share {
                app,
                selection: preview.selection.clone(),
            };
            let mut reply = execute(
                &self.directory,
                AppsRequest {
                    revision: self.revision,
                    command,
                },
            )?;
            let signed = reply.file.take();
            self.adopt(reply, false);
            self.preview
                .as_mut()
                .expect("save follows a preview")
                .signed = signed;
        }
        let file = self
            .preview
            .as_ref()
            .and_then(|p| p.signed.as_deref())
            .ok_or("Review the design again.")?;
        destination.save(file)?;
        self.preview = None;
        self.screen = Screen::Items;
        self.notice = Some(Ok(format!("Saved {path}")));
        Ok(())
    }

    // spec[impl app.revision.proposal]
    fn review_key(&mut self, key: Key) -> Result<(), String> {
        let preview = self.preview.as_mut().expect("active review");
        match key {
            Key::Tab => {
                preview.source = !preview.source;
                preview.scroll = 0;
            }
            Key::Enter if preview.incoming.is_none() => {
                self.screen = Screen::Form(Box::new(Form::new(Purpose::Save, None)));
            }
            Key::Char('a')
                if preview.incoming.is_some()
                    && !preview.selection.as_ref().is_some_and(Vec::is_empty) =>
            {
                let command = Command::Open {
                    file: preview.incoming.clone().unwrap_or_default(),
                    selection: preview.selection.clone(),
                };
                self.run(command)?;
            }
            Key::Char(c @ '1'..='4') => {
                let Some(field) = preview.available.get((c as u8 - b'1') as usize) else {
                    return Ok(());
                };
                let mut selection = preview.selection.clone().unwrap_or_default();
                if selection.contains(field) {
                    selection.retain(|p| p != field);
                } else {
                    selection.push(*field);
                }
                if selection.is_empty() {
                    return Err("Choose at least one edit.".into());
                }
                if preview.incoming.is_some() {
                    preview.selection = Some(selection);
                } else {
                    self.review(None, Some(selection))?;
                }
            }
            Key::Down | Key::Char('j') | Key::PageDown => {
                let step = if key == Key::PageDown { 5 } else { 1 };
                preview.scroll = preview.scroll.saturating_add(step).min(preview.last.get());
            }
            Key::Up | Key::Char('k') | Key::PageUp => {
                let step = if key == Key::PageUp { 5 } else { 1 };
                preview.scroll = preview.scroll.min(preview.last.get()).saturating_sub(step);
            }
            _ => {}
        }
        Ok(())
    }

    fn back(&mut self) -> bool {
        self.screen = match &self.screen {
            Screen::Library => return true,
            Screen::Items | Screen::RemoveApp => Screen::Library,
            Screen::Form(form) => match form.purpose {
                Purpose::Create | Purpose::Open => Screen::Library,
                Purpose::Save => Screen::Review,
                _ => Screen::Items,
            },
            Screen::Review if self.preview.take().is_some_and(|p| p.incoming.is_some()) => {
                Screen::Library
            }
            _ => Screen::Items,
        };
        false
    }

    pub(crate) fn select(&mut self, index: usize) -> Option<Key> {
        match &mut self.screen {
            Screen::Library if index < self.library.len() => self.app = index,
            Screen::Items if index < self.library[self.app].items.len() => self.item = index,
            Screen::History(selected) if index < self.library[self.app].history.len() => {
                *selected = index;
                return None;
            }
            Screen::Form(form) => {
                form.select(index);
                return None;
            }
            _ => return None,
        }
        Some(Key::Enter)
    }

    pub(crate) fn key(&mut self, key: Key, mods: Mods) -> bool {
        if key == Key::Esc && mods.is_empty() {
            self.notice = None;
            return self.back();
        }
        if !self.editing() && !mods.is_empty() {
            return false;
        }
        self.notice = None;
        if let Err(error) = self.action(key, mods) {
            self.notice = Some(Err(error));
        }
        false
    }

    fn form(&mut self, purpose: Purpose) {
        let form = Form::new(
            purpose,
            self.library.get(self.app).map(|app| (app, self.item)),
        );
        self.screen = Screen::Form(Box::new(form));
    }

    fn action(&mut self, key: Key, mods: Mods) -> Result<(), String> {
        let count = self.library.len();
        match &mut self.screen {
            Screen::Library => match key {
                Key::Char('r') => self.run(Command::List)?,
                _ if self.revision.is_none() => {}
                Key::Char('n') => self.form(Purpose::Create),
                Key::Char('o') => self.form(Purpose::Open),
                Key::Enter if count != 0 => {
                    self.item = 0;
                    self.screen = Screen::Items;
                }
                Key::Char('d') if count != 0 => self.screen = Screen::RemoveApp,
                _ => navigate(&mut self.app, count, key),
            },
            Screen::Form(form) if key == Key::Enter && mods.is_empty() => match form.purpose {
                Purpose::Open => {
                    let file = files::read(form.text(0))?;
                    self.review(Some(file), None)?;
                }
                Purpose::Save => {
                    let path = form.text(0).to_owned();
                    self.save(&path)?;
                }
                _ => {
                    let command = form.command(self.library.get(self.app), self.item)?;
                    self.run(command)?;
                }
            },
            Screen::Form(form) => form.key(key, mods)?,
            Screen::Review => self.review_key(key)?,
            Screen::Items => {
                let app = &self.library[self.app];
                let item = app.items.get(self.item);
                match key {
                    Key::Char('n') => self.form(Purpose::Add),
                    Key::Enter if item.is_some() => self.form(Purpose::EditItem),
                    Key::Char('d') if item.is_some() => self.screen = Screen::RemoveItem,
                    Key::Char('f') if item.is_some() => {
                        let item = &app.items[self.item];
                        self.run(Command::Favorite {
                            app: app.id.clone(),
                            id: item.id.clone(),
                            favorite: !item.favorite,
                        })?;
                    }
                    Key::Char('a') => self.form(Purpose::Edit),
                    Key::Char('s') => self.review(None, None)?,
                    Key::Char('p') if !app.mine && !changed(app).is_empty() => {
                        self.review(None, Some(changed(app)))?;
                    }
                    Key::Char('h') if !app.history.is_empty() => self.screen = Screen::History(0),
                    _ => navigate(&mut self.item, app.items.len(), key),
                }
            }
            Screen::History(index) => {
                let app = &self.library[self.app];
                if key == Key::Char('r') {
                    let command = Command::Restore {
                        app: app.id.clone(),
                        index: *index as u32,
                    };
                    self.run(command)?;
                } else {
                    navigate(index, app.history.len(), key);
                }
            }
            Screen::RemoveApp if key == Key::Char('y') => {
                self.run(Command::DeleteApp {
                    app: self.current().id.clone(),
                })?;
                self.screen = Screen::Library;
            }
            Screen::RemoveItem if key == Key::Char('y') => {
                let app = self.current();
                self.run(Command::DeleteItem {
                    app: app.id.clone(),
                    id: app.items[self.item].id.clone(),
                })?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn navigate(index: &mut usize, count: usize, key: Key) {
    match key {
        Key::Up | Key::Char('k') => *index = index.saturating_sub(1),
        Key::Down | Key::Char('j') => *index = (*index + 1).min(count.saturating_sub(1)),
        _ => {}
    }
}
