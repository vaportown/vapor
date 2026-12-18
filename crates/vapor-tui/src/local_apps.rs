// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local page, outside the session, plugin, and daemon action paths.
//! Only an explicit Open reads a file. Keep its verified bytes until the
//! person accepts or dismisses the preview, even if the path changes.

mod files;
mod form;
pub(crate) mod spaces;
#[cfg(test)]
mod tests;
mod view;
mod worker;

use std::{cell::Cell, path::PathBuf};

use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use vapor_app_core::local_apps::{
    AppProperty, AppReview, AppReviewKind as Kind, AppsCommand as Command, AppsReply, AppsRequest,
    LocalApp, execute,
};
use vapor_proto::panel::{
    Subject, Tab,
    design::{Design, PREFIX, installation_id},
};
use vapor_proto::portable_app::{AppDefinition, AppField, AppLayout};

use crate::scroll::ListOffset;
use form::{Form, Purpose};
pub(crate) use worker::Worker;
use worker::{Operation, Pending};

#[derive(Clone)]
enum Screen {
    Pending(Pending),
    Library,
    Spaces,
    Items,
    Form(Box<Form>),
    RemoveApp(ReviewScroll),
    RemoveItem(ReviewScroll),
    History(usize),
    Review,
}

#[derive(Clone, Default)]
struct ReviewScroll {
    offset: ListOffset,
    rows: Cell<usize>,
}

impl ReviewScroll {
    fn key(&self, key: Key, visible: usize) {
        self.offset.step(key, self.rows.get(), visible);
    }

    fn measure(&self, rows: usize, height: u16) -> usize {
        self.rows.set(rows);
        let first = self.offset.get().min(rows.saturating_sub(height.into()));
        self.offset.set(first);
        first
    }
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
    scroll: ReviewScroll,
}

#[derive(Clone)]
pub(crate) struct AppsPage {
    directory: PathBuf,
    revision: Option<u64>,
    library: Vec<LocalApp>,
    app: usize,
    item: usize,
    library_offset: ListOffset,
    item_offset: ListOffset,
    history_offset: ListOffset,
    visible: Cell<usize>,
    screen: Screen,
    preview: Option<Preview>,
    transport: Option<spaces::SpaceTransport>,
    spaces: Box<spaces::Spaces>,
    notice: Option<Result<String, String>>,
}

// Debugging the workspace must not print a person's app names, drafts, or files.
impl std::fmt::Debug for AppsPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppsPage").finish_non_exhaustive()
    }
}

// A layout's grouping key is visible even if it isn't a detail field.
// Keep the stored design unchanged, including the order of its fields.
fn item_fields(view: &AppDefinition) -> impl Iterator<Item = AppField> + '_ {
    let group = match view.layout {
        AppLayout::Date => Some(AppField::Date),
        AppLayout::Tag => Some(AppField::Tag),
        AppLayout::Author => Some(AppField::Author),
        _ => None,
    };
    view.fields
        .iter()
        .copied()
        .chain(group.filter(|field| !view.fields.contains(field)))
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
    fn empty(directory: PathBuf) -> Self {
        Self {
            directory,
            revision: None,
            library: vec![],
            app: 0,
            item: 0,
            library_offset: ListOffset::default(),
            item_offset: ListOffset::default(),
            history_offset: ListOffset::default(),
            visible: Cell::default(),
            screen: Screen::Library,
            preview: None,
            transport: None,
            spaces: Box::default(),
            notice: None,
        }
    }

    pub(crate) fn open(directory: PathBuf, worker: &mut Worker) -> Self {
        let mut page = Self::empty(directory);
        page.transport = worker.transport;
        worker.submit(&mut page, Operation::Run(Command::List));
        page
    }

    pub(crate) fn from_tab(directory: PathBuf, target: String, worker: &mut Worker) -> Self {
        let mut page = Self::empty(directory);
        page.transport = worker.transport;
        worker.submit(&mut page, Operation::FromTab(target));
        page
    }

    pub(crate) fn installations(&self, directory: &std::path::Path) -> Option<(u64, &[LocalApp])> {
        if directory != self.directory || !matches!(self.screen, Screen::Library) {
            return None;
        }
        Some((self.revision?, &self.library))
    }

    pub(crate) fn create_from_tab(&mut self, subject: Subject, tab: &Tab, worker: &mut Worker) {
        let Some(target) = tab.target.clone() else {
            return;
        };
        self.notice = None;
        worker.submit(
            self,
            Operation::Run(Command::CreateFromTab {
                subject,
                tab_id: tab.id.clone(),
                title: tab.title.clone(),
                target,
            }),
        );
    }

    pub(crate) fn saved_tab(&self, directory: &std::path::Path) -> Option<(u64, String)> {
        if self.directory != directory
            || !matches!(self.screen, Screen::Items)
            || matches!(self.notice, Some(Err(_)))
        {
            return None;
        }
        let app = self.library.get(self.app).filter(|app| app.mine)?;
        Some((self.revision?, app.id.clone()))
    }

    pub(crate) fn design_lines(design: &Design<'_>) -> String {
        let mut parts = vec![view::layout_name(design.layout), "Title"];
        parts.extend(design.fields.iter().copied().map(form::field_name));
        parts.join(" · ")
    }

    fn select_target(&mut self, target: &str) -> Result<(), String> {
        let index = self
            .library
            .iter()
            .position(|app| app.id == target)
            .or_else(|| {
                // Installation IDs are 16 random bytes encoded as lowercase hex.
                // Never rebind a deleted installation to an imported design.
                if installation_id(target) || target.starts_with(PREFIX) {
                    return None;
                }
                let mut matches = self
                    .library
                    .iter()
                    .enumerate()
                    .filter(|(_, app)| app.view.id == target);
                let (index, _) = matches.next()?;
                matches.next().is_none().then_some(index)
            })
            .ok_or("Choose an installed app from the library.")?;
        self.app = index;
        self.item = 0;
        self.screen = Screen::Items;
        Ok(())
    }

    pub(crate) fn tab_lines(
        &self,
        rows: usize,
        offset: &Cell<usize>,
        shortcuts: bool,
    ) -> Vec<String> {
        if self.waiting() {
            return vec!["Loading app…".into()];
        }
        if !matches!(self.screen, Screen::Items) {
            return vec![
                if shortcuts {
                    "App unavailable · Enter for library"
                } else {
                    "App unavailable · Open library"
                }
                .into(),
            ];
        }
        let app = self.current();
        let count = rows.saturating_sub(1);
        offset.set(offset.get().min(app.items.len().saturating_sub(count)));
        let name = crate::forum_panel::clean(&app.view.name, false);
        let mut lines = vec![if shortcuts {
            format!("{name} · Enter open")
        } else {
            name
        }];
        lines.extend(
            app.items
                .iter()
                .skip(offset.get())
                .take(count)
                .map(|item| crate::forum_panel::clean(&item.values.title, false)),
        );
        lines
    }

    pub(crate) fn editing(&self) -> bool {
        matches!(self.screen, Screen::Form(_))
            || (matches!(self.screen, Screen::Spaces) && self.spaces.editing())
    }

    pub(crate) fn waiting(&self) -> bool {
        matches!(self.screen, Screen::Pending(_))
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if matches!(self.screen, Screen::Spaces) {
            self.notice = self.spaces.paste(text).err().map(Err);
        } else if let Screen::Form(form) = &mut self.screen {
            self.notice = form.insert(text).err().map(Err);
        }
    }

    fn current(&self) -> &LocalApp {
        &self.library[self.app]
    }

    fn run(&mut self, command: Command) -> Result<(), String> {
        let list = matches!(command, Command::List);
        let proposal = matches!(command, Command::CreateFromTab { .. });
        let remove = matches!(command, Command::DeleteApp { .. });
        let new_item = matches!(command, Command::SaveItem { id: None, .. });
        let revision = if list { None } else { self.revision };
        let reply = execute(&self.directory, AppsRequest { revision, command })?;
        if proposal
            && !reply.focus.as_ref().is_some_and(|id| {
                installation_id(id) && reply.apps.iter().any(|app| &app.id == id && app.mine)
            })
        {
            return Err("Could not confirm the new app. Reload your apps.".into());
        }
        self.adopt(reply, new_item);
        self.screen = if list || remove || self.library.is_empty() {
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
                let group = match layout {
                    AppLayout::Date => left.values.date.cmp(&right.values.date),
                    AppLayout::Tag => left.values.tag.cmp(&right.values.tag),
                    _ => std::cmp::Ordering::Equal,
                };
                group.then_with(|| right.favorite.cmp(&left.favorite))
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
            scroll: ReviewScroll::default(),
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
    fn review_key(&mut self, key: Key) -> Result<Option<Operation>, String> {
        let preview = self.preview.as_mut().expect("active review");
        match key {
            Key::Tab => {
                preview.source = !preview.source;
                preview.scroll = ReviewScroll::default();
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
                return Ok(Some(Operation::Run(command)));
            }
            Key::Char(c @ '1'..='4') => {
                let Some(field) = preview.available.get((c as u8 - b'1') as usize) else {
                    return Ok(None);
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
                    return Ok(Some(Operation::ReviewShare(Some(selection))));
                }
            }
            _ => preview.scroll.key(key, self.visible.get()),
        }
        Ok(None)
    }

    fn back(&mut self) -> bool {
        self.screen = match &self.screen {
            Screen::Pending(p) if p.writing => return false,
            Screen::Pending(_) | Screen::Library => return true,
            Screen::Spaces if self.spaces.back() => Screen::Spaces,
            Screen::Spaces => Screen::Library,
            Screen::Items | Screen::RemoveApp(_) => Screen::Library,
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
            Screen::Spaces => return self.spaces.select(index),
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

    pub(crate) fn wheel_info(&mut self, event: crossterm::event::MouseEvent, key: Key) -> bool {
        let visible = self.visible.get();
        match self.screen {
            Screen::Library => self.library_offset.step(key, self.library.len(), visible),
            Screen::Items => self
                .item_offset
                .step(key, self.current().items.len(), visible),
            Screen::History(_) => {
                self.history_offset
                    .step(key, self.current().history.len(), visible)
            }
            Screen::Spaces => return self.spaces.wheel_info(event, key),
            _ => {}
        }
        // The normal key path still advances the selection and clears stale hit targets.
        false
    }

    pub(crate) fn key(&mut self, key: Key, mods: Mods, worker: &mut Worker) -> bool {
        if key == Key::Esc && mods.is_empty() {
            self.notice = None;
            return self.back();
        }
        if !self.editing() && !mods.is_empty() {
            return false;
        }
        self.notice = None;
        match self.action(key, mods) {
            Ok(Some(operation)) => worker.submit(self, operation),
            Ok(None) => {}
            Err(error) => self.notice = Some(Err(error)),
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

    fn action(&mut self, key: Key, mods: Mods) -> Result<Option<Operation>, String> {
        let count = self.library.len();
        match &mut self.screen {
            Screen::Spaces => return self.spaces.key(key, mods, &self.library),
            Screen::Library => match key {
                Key::Char('r') => return Ok(Some(Operation::Run(Command::List))),
                _ if self.revision.is_none() => {}
                Key::Char('s') if self.transport.is_some() => {
                    self.screen = Screen::Spaces;
                    return Ok(Some(Operation::Space(spaces::Job::Index)));
                }
                Key::Char('n') => self.form(Purpose::Create),
                Key::Char('o') => self.form(Purpose::Open),
                Key::Enter if count != 0 => {
                    self.item = 0;
                    self.screen = Screen::Items;
                }
                Key::Char('d') if count != 0 => {
                    self.screen = Screen::RemoveApp(ReviewScroll::default())
                }
                _ => navigate(
                    &mut self.app,
                    &self.library_offset,
                    count,
                    key,
                    self.visible.get(),
                ),
            },
            Screen::Form(form) if key == Key::Enter && mods.is_empty() => {
                return Ok(Some(match form.purpose {
                    Purpose::Open => Operation::ReviewFile(form.text(0).to_owned()),
                    Purpose::Save => Operation::SaveFile(form.text(0).to_owned()),
                    _ => Operation::Run(form.command(self.library.get(self.app), self.item)?),
                }));
            }
            Screen::Form(form) => form.key(key, mods)?,
            Screen::Review => return self.review_key(key),
            Screen::Items => {
                let app = &self.library[self.app];
                let item = app.items.get(self.item);
                match key {
                    Key::Char('n') => self.form(Purpose::Add),
                    Key::Enter if item.is_some() => self.form(Purpose::EditItem),
                    Key::Char('d') if item.is_some() => {
                        self.screen = Screen::RemoveItem(ReviewScroll::default())
                    }
                    Key::Char('f') if item.is_some() => {
                        let item = &app.items[self.item];
                        return Ok(Some(Operation::Run(Command::Favorite {
                            app: app.id.clone(),
                            id: item.id.clone(),
                            favorite: !item.favorite,
                        })));
                    }
                    Key::Char('a') => self.form(Purpose::Edit),
                    Key::Char('s') => return Ok(Some(Operation::ReviewShare(None))),
                    Key::Char('p') if !app.mine && !changed(app).is_empty() => {
                        return Ok(Some(Operation::ReviewShare(Some(changed(app)))));
                    }
                    Key::Char('h') if !app.history.is_empty() => self.screen = Screen::History(0),
                    _ => navigate(
                        &mut self.item,
                        &self.item_offset,
                        app.items.len(),
                        key,
                        self.visible.get(),
                    ),
                }
            }
            Screen::History(index) => {
                let app = &self.library[self.app];
                if key == Key::Char('r') {
                    let command = Command::Restore {
                        app: app.id.clone(),
                        index: *index as u32,
                    };
                    return Ok(Some(Operation::Run(command)));
                } else {
                    navigate(
                        index,
                        &self.history_offset,
                        app.history.len(),
                        key,
                        self.visible.get(),
                    );
                }
            }
            Screen::RemoveApp(_) if key == Key::Char('y') => {
                return Ok(Some(Operation::Run(Command::DeleteApp {
                    app: self.current().id.clone(),
                })));
            }
            Screen::RemoveItem(_) if key == Key::Char('y') => {
                let app = self.current();
                return Ok(Some(Operation::Run(Command::DeleteItem {
                    app: app.id.clone(),
                    id: app.items[self.item].id.clone(),
                })));
            }
            Screen::RemoveApp(scroll) | Screen::RemoveItem(scroll) => {
                scroll.key(key, self.visible.get());
            }
            _ => {}
        }
        Ok(None)
    }
}

fn navigate(index: &mut usize, offset: &ListOffset, count: usize, key: Key, visible: usize) {
    if crate::scroll::page_key(key) {
        offset.step(key, count, visible);
    }
    if let Some(to) = crate::scroll::position(key, *index, count.saturating_sub(1), visible) {
        *index = to;
    }
}
