// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    AppDefinition, AppLayout, AppProperty, AppsPage, Key, Kind, Preview, Purpose, Screen, changed,
    form::{Form, Input, field_name},
    item_fields,
};
use crate::{
    TuiState,
    forum_panel::clean,
    pointer::WidgetId,
    scroll::ListOffset,
    ui::{color, shortcut_rows_with_targets},
    wrapped::Wrapped,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vapor_app_core::local_apps::AppItem;
use vapor_proto::{portable_app::AppField, surface};

pub(super) fn layout_name(layout: AppLayout) -> &'static str {
    match layout {
        AppLayout::List => "List",
        AppLayout::Cards => "Cards",
        AppLayout::Date => "By date",
        AppLayout::Tag => "By tag",
        AppLayout::Author => "By author",
    }
}

fn label(field: &AppProperty) -> &'static str {
    match field {
        AppProperty::Name => "Name",
        AppProperty::ItemLabel => "Item label",
        AppProperty::Layout => "Layout",
        AppProperty::Fields => "Fields",
    }
}

fn description(design: &AppDefinition) -> String {
    let mut parts = vec![layout_name(design.layout), "Title"];
    parts.extend(design.fields.iter().copied().map(field_name));
    parts.join(" · ")
}

fn primary() -> Style {
    Style::new()
        .fg(color(surface::ACCENT))
        .add_modifier(Modifier::BOLD)
}

type Action = (&'static str, Key);
impl AppsPage {
    fn header(&self) -> (&str, Vec<Action>) {
        let mut keys = vec![];
        let title = match &self.screen {
            Screen::Pending(_) => "Apps",
            Screen::Spaces => return self.spaces.header(),
            Screen::Library => {
                if self.revision.is_some() {
                    keys.extend([
                        ("n New app", Key::Char('n')),
                        ("o Open app", Key::Char('o')),
                    ]);
                    if self.transport.is_some() {
                        keys.push(("s Spaces", Key::Char('s')));
                    }
                    if !self.library.is_empty() {
                        keys.extend([("Enter Open", Key::Enter), ("d Remove", Key::Char('d'))]);
                    }
                    if self.library.len() > 1 {
                        keys.push(("↑↓ Select", Key::Down));
                    }
                }
                keys.push(("r Reload", Key::Char('r')));
                "Apps"
            }
            Screen::Items => {
                let app = self.current();
                keys.extend([
                    ("n Add item", Key::Char('n')),
                    ("a Edit app", Key::Char('a')),
                    ("s Share", Key::Char('s')),
                ]);
                if let Some(item) = app.items.get(self.item) {
                    let favorite = if item.favorite {
                        "f Unfavorite"
                    } else {
                        "f Favorite"
                    };
                    keys.extend([
                        ("Enter Edit item", Key::Enter),
                        (favorite, Key::Char('f')),
                        ("d Remove", Key::Char('d')),
                    ]);
                }
                if !app.mine && !changed(app).is_empty() {
                    keys.push(("p Suggest edits", Key::Char('p')));
                }
                if !app.history.is_empty() {
                    keys.push(("h History", Key::Char('h')));
                }
                if app.items.len() > 1 {
                    keys.push(("↑↓ Select", Key::Down));
                }
                &app.view.name
            }
            Screen::Form(form) => {
                let (title, action) = match form.purpose {
                    Purpose::Create => ("New app", "Enter Create app"),
                    Purpose::Open => ("Open app", "Enter Review app"),
                    Purpose::Save => ("Save as", "Enter Save file"),
                    Purpose::Edit => ("Edit app", "Enter Save design"),
                    Purpose::Add => ("Add item", "Enter Add item"),
                    Purpose::EditItem => ("Edit item", "Enter Save item"),
                };
                keys.push((action, Key::Enter));
                if !matches!(form.fields[form.focus].1, Input::Text(_)) {
                    keys.push(("←→ Change", Key::Right));
                }
                if form.fields.len() > 1 {
                    keys.push(("Tab Next field", Key::Tab));
                }
                title
            }
            Screen::Review => {
                let preview = self.preview.as_ref().expect("active review");
                let (title, action) = match preview.review.kind {
                    Kind::Share => ("Share", ("Enter Save as", Key::Enter)),
                    Kind::Suggest => ("Suggest edits", ("Enter Save as", Key::Enter)),
                    Kind::Add => ("Open app", ("a Add app", Key::Char('a'))),
                    Kind::Update => ("Update app", ("a Apply update", Key::Char('a'))),
                    Kind::Proposal => ("Suggested edits", ("a Apply edits", Key::Char('a'))),
                };
                if !preview.selection.as_ref().is_some_and(Vec::is_empty) {
                    keys.push(action);
                }
                let label = if preview.source {
                    "Tab Design"
                } else {
                    "Tab Source"
                };
                keys.extend([(label, Key::Tab), ("↑↓ Scroll", Key::Down)]);
                title
            }
            Screen::History(_) => {
                keys.extend([
                    ("r Restore design", Key::Char('r')),
                    ("↑↓ Choose", Key::Down),
                ]);
                "History"
            }
            Screen::RemoveApp(_) => {
                keys.push(("y Remove app", Key::Char('y')));
                "Remove app?"
            }
            Screen::RemoveItem(_) => {
                keys.push(("y Remove item", Key::Char('y')));
                "Remove item?"
            }
        };
        (title, keys)
    }

    pub(crate) fn draw(&self, frame: &mut Frame, state: &TuiState) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let message = self.notice.as_ref().map(|result| {
            let (message, tone) = match result {
                Ok(message) => (message, surface::OK),
                Err(message) => (message, surface::ERROR),
            };
            Paragraph::new(clean(message, false))
                .wrap(Wrap { trim: true })
                .style(Style::new().fg(color(tone)))
        });
        let rows = message
            .as_ref()
            .map_or(0, |text| text.line_count(area.width).min(3)) as u16;
        let question = match self.screen {
            Screen::RemoveApp(_) => {
                let name = clean(&self.current().view.name, false);
                Some(format!("Remove {name} and all its items from this device?"))
            }
            Screen::RemoveItem(_) => {
                let title = clean(&self.current().items[self.item].values.title, false);
                Some(format!("Remove {title} from this app?"))
            }
            _ => None,
        }
        .map(|text| Wrapped::new(Text::from(text), area.width));
        let (title, mut actions) = self.header();
        // Reserve the heading and confirmation key before offering a scroll shortcut.
        if let Some(text) = &question
            && text.rows > usize::from(area.height.saturating_sub(2 + rows))
        {
            actions.push(("↑↓ Scroll", Key::Down));
        }
        let labels: Vec<_> = actions.iter().map(|(label, _)| *label).collect();
        let mut targets = Vec::new();
        let hints = shortcut_rows_with_targets(
            area.width,
            (area.height / 3).clamp(1, 6),
            &labels,
            |index, rect| {
                targets.push((rect, actions[index].1));
            },
        );
        let [heading, body, notice, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(rows),
            Constraint::Length(hints.len() as u16),
        ])
        .areas(area);
        frame.render_widget(
            Block::default().style(
                Style::new()
                    .bg(color(surface::PANEL))
                    .fg(color(surface::PAPER)),
            ),
            area,
        );
        let [name, back] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(8)]).areas(heading);
        frame.render_widget(Line::styled(clean(title, false), primary()), name);
        frame.render_widget(Line::styled("Esc Back", primary()), back);
        state.record(back, WidgetId::AppKey(Key::Esc));
        if let Some(message) = message {
            frame.render_widget(message, notice);
        }
        for (mut rect, key) in targets {
            rect.x = rect.x.saturating_add(footer.x);
            rect.y = rect.y.saturating_add(footer.y);
            state.record(rect.intersection(footer), WidgetId::AppKey(key));
        }
        frame.render_widget(Paragraph::new(hints), footer);
        if body.is_empty() {
            return;
        }
        self.visible.set(usize::from(body.height));
        match &self.screen {
            Screen::Spaces => self.spaces.draw(frame, state, body, &self.library),
            Screen::Pending(pending) => paragraph(frame, body, pending.label),
            Screen::Library if self.library.is_empty() => {
                if self.revision.is_some() {
                    paragraph(
                        frame,
                        body,
                        "Create an app or open a file from a friend. Your items stay on this device.",
                    );
                }
            }
            Screen::Library => rows_at(
                frame,
                state,
                body,
                self.library.len(),
                (self.app, &self.library_offset),
                1,
                |i| {
                    let app = &self.library[i];
                    let count = app.items.len();
                    let unit = if count == 1 { "item" } else { "items" };
                    vec![Line::from(format!(
                        "{} · {count} {unit}",
                        clean(&app.view.name, false)
                    ))]
                },
            ),
            Screen::Items => {
                let app = self.current();
                if app.items.is_empty() {
                    paragraph(frame, body, "Add your first item here.");
                    return;
                }
                let height = if app.view.layout == AppLayout::Cards && body.height > 1 {
                    2
                } else {
                    1
                };
                self.visible.set(usize::from(body.height / height));
                rows_at(
                    frame,
                    state,
                    body,
                    app.items.len(),
                    (self.item, &self.item_offset),
                    height,
                    |i| item_lines(&app.items[i], &app.view),
                );
            }
            Screen::Form(form) => form.draw(frame, state, body),
            Screen::Review => self
                .preview
                .as_ref()
                .expect("active review")
                .draw(frame, state, body),
            Screen::History(selected) => {
                self.visible.set(usize::from(body.height / 2));
                let history = &self.current().history;
                rows_at(
                    frame,
                    state,
                    body,
                    history.len(),
                    (*selected, &self.history_offset),
                    2,
                    |i| {
                        let app = &history[i];
                        vec![
                            Line::from(clean(&app.name, false)),
                            Line::from(description(app)),
                        ]
                    },
                );
            }
            Screen::RemoveApp(scroll) | Screen::RemoveItem(scroll) => {
                let text = question.expect("removal question");
                let first = scroll.measure(text.rows, body.height);
                text.draw(frame, body, first);
            }
        }
    }
}

fn paragraph(frame: &mut Frame, area: Rect, message: impl Into<String>) {
    frame.render_widget(
        Paragraph::new(message.into()).wrap(Wrap { trim: true }),
        area,
    );
}

pub(super) fn rows_at(
    frame: &mut Frame,
    state: &TuiState,
    area: Rect,
    count: usize,
    (selected, offset): (usize, &ListOffset),
    height: u16,
    mut content: impl FnMut(usize) -> Vec<Line<'static>>,
) {
    let visible = usize::from(area.height / height.max(1)).max(1);
    let first = offset.reveal(selected, count, visible);
    for index in first..count.min(first + visible) {
        let y = area.y + (index - first) as u16 * height;
        let region = Rect::new(area.x, y, area.width, height).intersection(area);
        let id = WidgetId::AppRow(index);
        let mut style = if index == selected {
            Style::new()
                .bg(color(surface::SELECTION))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        if state.hovered(&id) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        state.record(region, id);
        frame.render_widget(Paragraph::new(content(index)).style(style), region);
    }
}

fn item_lines(item: &AppItem, design: &AppDefinition) -> Vec<Line<'static>> {
    let values = &item.values;
    let mut details = vec![];
    let mut title = if item.favorite {
        "★ ".to_owned()
    } else {
        String::new()
    };
    for field in item_fields(design) {
        let value = match field {
            AppField::Note => &values.note,
            AppField::Url => &values.url,
            AppField::Date if design.layout == AppLayout::Date && values.date.is_empty() => {
                "No date"
            }
            AppField::Tag if design.layout == AppLayout::Tag && values.tag.is_empty() => "No tag",
            AppField::Date => &values.date,
            AppField::Tag => &values.tag,
            AppField::Author => "You",
        };
        if value.is_empty() {
            continue;
        }
        if matches!(
            (design.layout, field),
            (AppLayout::Tag, AppField::Tag)
                | (AppLayout::Date, AppField::Date)
                | (AppLayout::Author, AppField::Author)
        ) {
            title.push_str(&clean(value, false));
            title.push_str(" · ");
        } else {
            details.push(clean(value, false));
        }
    }
    title.push_str(&clean(&values.title, false));
    if design.layout == AppLayout::Cards {
        return vec![
            Line::from(title),
            Line::from(format!("  {}", details.join(" · "))),
        ];
    }
    details.insert(0, title);
    vec![Line::from(details.join(" · "))]
}

impl Form {
    pub(super) fn draw(&self, frame: &mut Frame, state: &TuiState, area: Rect) {
        self.draw_with_hint(frame, state, area, None)
    }

    pub(super) fn draw_with_hint(
        &self,
        frame: &mut Frame,
        state: &TuiState,
        area: Rect,
        custom: Option<&str>,
    ) {
        let hint = match self.purpose {
            Purpose::Open => "Choose a signed .json app, update, or suggestion.",
            Purpose::Save => "Enter a new .json path. Your items stay here.",
            Purpose::Edit => "Show or hide fields. Hidden values stay on this device.",
            Purpose::Create => "Start with an empty app.",
            _ => match self.fields[self.focus].0 {
                "Link" => "Use an HTTPS link.",
                "Date" => "Use YYYY-MM-DD.",
                _ => "Only the title is required.",
            },
        };
        let hint = Paragraph::new(custom.unwrap_or(hint)).wrap(Wrap { trim: true });
        let height = hint.line_count(area.width).min(3) as u16;
        let space = if area.height > height + 1 { height } else { 0 };
        let [fields, help] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(space)]).areas(area);
        frame.render_widget(hint, help);
        let mut cursor = None;
        rows_at(
            frame,
            state,
            fields,
            self.fields.len(),
            // A form follows the focused field. Its caret uses this same top-aligned window.
            (self.focus, &ListOffset::default()),
            1,
            |index| {
                let (name, field) = &self.fields[index];
                let label = format!("{name}  ");
                let value = match field {
                    Input::Text(text) if index == self.focus => {
                        let before = &text[..self.cursor];
                        let room = usize::from(fields.width).saturating_sub(label.width() + 1);
                        let mut width = 0;
                        let mut start = before.len();
                        for (at, cluster) in before.grapheme_indices(true).rev() {
                            if width + cluster.width() > room {
                                break;
                            }
                            start = at;
                            width += cluster.width();
                        }
                        let x = label.width() + width;
                        let y = index.min(usize::from(fields.height.saturating_sub(1)));
                        if x < usize::from(fields.width) {
                            cursor = Some((fields.x + x as u16, fields.y + y as u16));
                        }
                        clean(&text[start..], false)
                    }
                    Input::Text(text) => clean(text, false),
                    Input::Layout(layout) => format!("‹ {} ›", layout_name(*layout)),
                    Input::Show(_, true) => "Shown".into(),
                    Input::Show(_, false) => "Hidden".into(),
                };
                vec![Line::from(vec![
                    Span::styled(label, primary()),
                    Span::raw(value),
                ])]
            },
        );
        if let Some(position) = cursor {
            frame.set_cursor_position(position);
        }
    }
}

impl Preview {
    fn draw(&self, frame: &mut Frame, state: &TuiState, area: Rect) {
        let design = &self.review.definition;
        let title = format!("{} · v{}", clean(&design.name, false), design.version);
        let note = match self.review.kind {
            Kind::Add => "Start empty. Anyone can reuse this design.",
            Kind::Update => "Your items and personal edits stay here.",
            Kind::Proposal if self.available.is_empty() => {
                "Your edits overlap every suggestion. Restore the original design to apply these edits."
            }
            Kind::Proposal => "Apply edits to your design. Share it when ready.",
            Kind::Suggest => "Only selected edits go in this file. Your items stay here.",
            Kind::Share if self.original => {
                "Anyone can reuse the original design. Your edits and items stay here."
            }
            Kind::Share => "Your items stay here. Anyone can reuse this design.",
        };
        let mut lines = vec![Line::styled(title, primary()), Line::from(note)];
        let mut targets = vec![];
        if !self.available.is_empty() && !self.source {
            lines.push(Line::from("Choose edits by number."));
            for (i, field) in self.available.iter().enumerate() {
                let included = self.selection.as_ref().is_some_and(|v| v.contains(field));
                let marker = if included { "[x]" } else { "[ ]" };
                let action = format!("{} {marker} {}", i + 1, label(field));
                let before = Wrapped::new(Text::from(lines.clone()), area.width).rows;
                targets.push((
                    before,
                    action.width(),
                    Key::Char(char::from(b'1' + i as u8)),
                ));
                lines.push(Line::from(action));
            }
        }
        if self.review.kind == Kind::Update && !self.review.changes.is_empty() {
            let edits = self
                .review
                .changes
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(Line::from(format!("Changes · {edits}")));
        }
        if !self.review.conflicts.is_empty() {
            let kept = self
                .review
                .conflicts
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(Line::from(format!("Keep yours · {kept}")));
        }
        lines.push(Line::from(description(design)));
        lines.push(Line::from(format!(
            "Item label · {}",
            clean(&design.item_label, false)
        )));
        // spec[impl app.share.definition]
        if self.source
            && let Ok(source) = serde_json::to_string_pretty(design)
        {
            lines.extend(source.lines().map(|line| Line::from(clean(line, false))));
        }
        let signer = if matches!(self.review.kind, Kind::Suggest | Kind::Proposal) {
            "Contributor"
        } else {
            "Publisher"
        };
        let key = &self.review.publisher;
        if self.source {
            lines.push(Line::from(format!("{signer} · {key}")));
            lines.push(Line::from(format!("Digest · {}", self.review.digest)));
        } else {
            lines.push(Line::from(format!(
                "{signer} · {}",
                key.chars().take(12).collect::<String>()
            )));
        }
        let view = Wrapped::new(Text::from(lines), area.width);
        let scroll = self.scroll.measure(view.rows, area.height);
        for (offset, width, key) in targets {
            if let Some(row) = offset.checked_sub(scroll)
                && row < usize::from(area.height)
            {
                let target =
                    Rect::new(area.x, area.y + row as u16, area.width.min(width as u16), 1);
                state.record(target, WidgetId::AppKey(key));
            }
        }
        view.draw(frame, area, scroll);
    }
}
