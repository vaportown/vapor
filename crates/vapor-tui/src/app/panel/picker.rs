// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Choosing an installed app shares its opaque reference with this conversation.
//! An installation can disappear or move between painting a row and pressing Enter.

use super::*;
use crate::local_apps::AppsPage;

#[derive(Clone, Debug)]
pub(super) struct Picker {
    index: usize,
    installed: Option<Box<Installed>>,
}

#[derive(Clone, Debug)]
struct Installed {
    panel_revision: u64,
    page: Option<AppsPage>,
    checking: Option<(u64, String)>,
    changed: bool,
    selected: usize,
    list: PanelList,
}

impl Picker {
    pub(super) fn builtins(index: usize) -> Self {
        Self {
            index,
            installed: None,
        }
    }
}

impl TuiState {
    pub(crate) fn picker_shortcuts(&self) -> &'static [&'static str] {
        let Some(visit) = self
            .panel
            .picker
            .as_ref()
            .and_then(|p| p.installed.as_ref())
        else {
            return &["Esc back", "↑↓ select", "Enter choose", "Home/End jump"];
        };
        if matches!(self.frame.borrow().app_choice, Some(Control::Installed(_))) {
            &["Esc back", "↑↓ select", "Enter pin", "Home/End jump"]
        } else if visit.page.as_ref().is_some_and(|page| !page.waiting()) {
            &["Esc back", "r reload"]
        } else {
            &["Esc back"]
        }
    }

    pub(super) fn choose_app(&mut self, index: usize) {
        let Some(&(app, _, name)) = APPS.get(index) else {
            return;
        };
        let Some(picker) = &mut self.panel.picker else {
            return;
        };
        if picker.installed.is_some() {
            return;
        }
        if app == App::Custom {
            let Some(panel) = &self.panel.panel else {
                return;
            };
            picker.index = index;
            picker.installed = Some(Box::new(Installed {
                panel_revision: panel.revision,
                page: self
                    .apps_directory
                    .clone()
                    .map(|path| AppsPage::open(path, &mut self.apps_worker)),
                checking: None,
                changed: false,
                selected: 0,
                list: PanelList::default(),
            }));
            self.frame.borrow_mut().clear();
        } else {
            self.panel.add_app(app, name, None);
        }
    }

    pub(super) fn check_installation(&mut self, id: String) {
        let Some(visit) = self
            .panel
            .picker
            .as_mut()
            .and_then(|p| p.installed.as_mut())
        else {
            return;
        };
        let Some(dir) = self.apps_directory.as_ref() else {
            return;
        };
        if visit.changed || visit.checking.is_some() {
            return;
        }
        let Some((revision, rows)) = visit.page.as_ref().and_then(|page| page.installations(dir))
        else {
            return;
        };
        if !rows.iter().any(|app| app.id == id) {
            return;
        }
        // Keep the ID, never a position in the next library snapshot.
        let page = AppsPage::open(dir.clone(), &mut self.apps_worker);
        // A full worker queue can reject a read immediately. Keep retry available.
        visit.checking = page.waiting().then_some((revision, id));
        visit.page = Some(page);
        self.frame.borrow_mut().clear();
    }

    pub(crate) fn poll_installations(&mut self, wait: bool) {
        let Some(visit) = self
            .panel
            .picker
            .as_mut()
            .and_then(|p| p.installed.as_mut())
        else {
            return;
        };
        let Some(page) = visit.page.as_mut() else {
            return;
        };
        if !self.apps_worker.collect_page(page, wait) {
            return;
        }
        self.frame.borrow_mut().clear();
        let Some((revision, id)) = visit.checking.take() else {
            return;
        };
        let current = self
            .apps_directory
            .as_ref()
            .and_then(|dir| page.installations(dir));
        if !current
            .is_some_and(|(now, rows)| now == revision && rows.iter().any(|app| app.id == id))
            || self
                .panel
                .panel
                .as_ref()
                .is_none_or(|p| p.revision != visit.panel_revision)
        {
            visit.changed = true;
            return;
        }
        self.panel.picker = None;
        if self.panel_focused() {
            // The host and agents may read tab titles. Keep local names and items private.
            self.panel.add_app(App::Custom, "Custom app", Some(id));
        }
    }

    pub(super) fn picker_input(&mut self, key: Key, wheel: bool) -> Option<TuiAction> {
        let picker = self.panel.picker.as_mut()?;
        if matches!(key, Key::Esc | Key::Char('q')) {
            if picker.installed.take().is_none() {
                self.panel.picker = None;
            }
            self.frame.borrow_mut().clear();
            return None;
        }
        if key == Key::Char('d') {
            return Some(TuiAction::OpenPanelDocs);
        }
        let painted = self.frame.borrow().app_choice.clone();
        if let Some(visit) = &mut picker.installed {
            let dir = self.apps_directory.as_ref()?;
            if visit.checking.is_some() {
                return None;
            }
            match key {
                Key::Char('r') => {
                    let index = picker.index;
                    picker.installed = None;
                    self.choose_app(index);
                }
                Key::Char('6') => {
                    self.panel.picker = None;
                    self.panel.focused = false;
                    return self.handle_key(Key::Char('6'));
                }
                _ if visit.changed => {}
                _ => {
                    let (_, rows) = visit.page.as_ref()?.installations(dir)?;
                    if key == Key::Enter {
                        if let Some(Control::Installed(id)) = painted
                            && rows.get(visit.selected).is_some_and(|app| app.id == id)
                        {
                            self.check_installation(id);
                        }
                    } else {
                        visit.selected =
                            visit
                                .list
                                .navigate(key, wheel, visit.selected, rows.len())?;
                    }
                }
            }
        } else if key == Key::Enter {
            let index = picker.index;
            if painted == Some(Control::Choose(index)) {
                self.choose_app(index);
            }
        } else {
            picker.index = self
                .panel
                .picker_list
                .navigate(key, wheel, picker.index, APPS.len())?;
        }
        None
    }

    // spec[impl app.panel.custom]
    pub(super) fn draw_picker(&self, frame: &mut Frame, body: Rect, picker: &Picker) {
        let rows = usize::from(body.height.saturating_sub(1).max(1));
        let mut row = |y: usize, action: Control, label: String, selected: bool| {
            if selected {
                self.frame.borrow_mut().app_choice = Some(action.clone());
            }
            self.panel_item(
                frame,
                Rect::new(body.x, body.y + y as u16, body.width, 1),
                action,
                &label,
                selected,
            );
        };
        if let Some(visit) = &picker.installed {
            let message = match (&self.apps_directory, &visit.page) {
                (Some(dir), Some(page)) if !visit.changed => {
                    if let Some((_, apps)) = page.installations(dir) {
                        let start = visit.list.reveal(visit.selected, apps.len(), rows);
                        for (y, (i, app)) in
                            apps.iter().enumerate().skip(start).take(rows).enumerate()
                        {
                            let selected = i == visit.selected;
                            let marker = if selected { "›" } else { " " };
                            row(
                                y,
                                Control::Installed(app.id.clone()),
                                format!("{marker}◇  {}", clean(&app.view.name, false)),
                                selected,
                            );
                        }
                        apps.is_empty().then_some("No apps installed")
                    } else if page.waiting() {
                        Some(if visit.checking.is_some() {
                            "Checking app…"
                        } else {
                            "Loading apps…"
                        })
                    } else {
                        Some("Can't load apps")
                    }
                }
                _ if visit.changed => Some("Apps changed"),
                _ => Some("Open Apps on the local host"),
            };
            if let Some(message) = message {
                frame.render_widget(
                    Line::styled(message, Style::new().fg(color(surface::MUTED))),
                    body,
                );
            }
            if body.height > 1 && self.apps_directory.is_some() && visit.checking.is_none() {
                let y = body.bottom() - 1;
                self.panel_item(
                    frame,
                    Rect::new(body.x, y, body.width.min(9), 1),
                    Control::Library,
                    "6 Library",
                    false,
                );
                if body.width >= 21 && visit.page.as_ref().is_some_and(|page| !page.waiting()) {
                    self.panel_item(
                        frame,
                        Rect::new(body.x + 12, y, 8, 1),
                        Control::ReloadApps,
                        "r Reload",
                        false,
                    );
                }
            }
            return;
        }
        // spec[impl app.panel.discovery] spec[impl app.panel.vocabulary]
        let index = picker.index;
        let start = self.panel.picker_list.reveal(index, APPS.len(), rows);
        for (y, (i, (_, icon, name))) in APPS.iter().enumerate().skip(start).take(rows).enumerate()
        {
            row(
                y,
                Control::Choose(i),
                format!("{}{icon}  {name}", if i == index { "›" } else { " " }),
                i == index,
            );
        }
        if body.height > 1 {
            let label = if body.width >= 46 {
                "d Docs · Ask your agent to create a custom app"
            } else {
                "d Docs · Ask agent for an app"
            };
            row(
                usize::from(body.height - 1),
                Control::Docs,
                label.into(),
                false,
            );
        }
    }
}
