// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native renderers for the shared session presentation and Forum page.
mod mission_overview;
use crate::{app::TuiState, pointer::WidgetId, scroll::Pane, ui::color, voice};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::surface;
use vapor_proto::{UiSlotId as S, ViewNode, ViewportClass};

const PANEL: Color = color(surface::PANEL);
const INK: Color = color(surface::PAPER);
const ACCENT: Color = color(surface::ACCENT);
const MUTED: Color = color(surface::MUTED);
const ALERT: Color = color(surface::ERROR);

fn block<'a>(title: impl Into<Line<'a>>) -> Block<'a> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .style(Style::default().fg(INK).bg(PANEL))
}

/// Readable terminal equivalents for the same declarative nodes used by Apple clients.
fn caption(node: &ViewNode, default: &str) -> String {
    match node {
        ViewNode::DefaultSlot => default.into(),
        ViewNode::BadgePill { label, .. } | ViewNode::ActionButton { label, .. } => label.clone(),
        ViewNode::StatusBanner { message, .. } => message.clone(),
        ViewNode::IconTile {
            fallback_glyph,
            child,
            ..
        } => [
            fallback_glyph.clone(),
            child
                .as_deref()
                .map(|n| caption(n, default))
                .unwrap_or_default(),
        ]
        .join(" ")
        .trim()
        .to_owned(),
        ViewNode::KeyValueCard { title, rows } => {
            let mut text = title.clone();
            for (k, v) in rows {
                text.push_str(" · ");
                text.push_str(k);
                text.push(' ');
                text.push_str(v);
            }
            text
        }
        ViewNode::Stack { axis, children, .. } => {
            let gap = if *axis == vapor_proto::StackAxis::Horizontal {
                "  "
            } else {
                "\n"
            };
            let mut text = String::new();
            for child in children {
                let part = caption(child, default);
                if !part.is_empty() {
                    if !text.is_empty() {
                        text.push_str(gap);
                    }
                    text.push_str(&part);
                }
            }
            text
        }
        ViewNode::ThreadView { title, posts, .. } => {
            let mut text = title.clone();
            for post in posts {
                text.push('\n');
                text.push_str(&post.author);
                text.push_str("  ");
                text.push_str(&post.body);
            }
            text
        }
        ViewNode::SectionList { sections } => {
            let mut text = String::new();
            for (i, section) in sections.iter().enumerate() {
                if i != 0 {
                    text.push_str(" · ");
                }
                text.push_str(&section.title);
                for row in &section.items {
                    text.push_str(" · ");
                    text.push_str(&row.title);
                }
            }
            text
        }
        ViewNode::IsolatedWebSurface { title, .. } => {
            format!("{title} · Open this page in Vapor on Mac or iOS")
        }
        ViewNode::Canvas2D { width, height, .. } => format!("▧ {width}×{height}"),
    }
}
fn projected(
    state: &TuiState,
    task: Option<&vapor_proto::TaskRecord>,
    name: &str,
    default: &str,
) -> String {
    state
        .slot(task, name)
        .map_or_else(|| default.to_owned(), |n| caption(n, default))
}

/// A lens may offer one of these draft-only edits. Its JavaScript never receives the draft.
pub(crate) const DRAFT_ACTIONS: [(u8, &str); 3] = [
    (3, "composer.trim"),
    (4, "composer.quote"),
    (5, "composer.bullets"),
];

pub(crate) fn draft_action_label<'a>(state: &'a TuiState, action: &str) -> Option<&'a str> {
    fn find<'a>(node: &'a ViewNode, action: &str) -> Option<&'a str> {
        match node {
            ViewNode::ActionButton { id, label, .. } if id == action => Some(label),
            ViewNode::Stack { children, .. } => {
                children.iter().find_map(|child| find(child, action))
            }
            _ => None,
        }
    }
    find(state.slot(None, S::COMPOSER_TEXT_TRANSFORMS)?, action)
}

fn draft_action_hints(state: &TuiState) -> String {
    DRAFT_ACTIONS
        .iter()
        .filter_map(|(key, action)| {
            draft_action_label(state, action).map(|label| format!("F{key} {label}"))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn menu_items(state: &TuiState) -> Vec<(String, String)> {
    fn actions(node: &ViewNode, out: &mut Vec<(String, String)>) {
        match node {
            ViewNode::DefaultSlot => out.push(("session.open".into(), "Open session".into())),
            ViewNode::ActionButton { id, label, .. }
                if matches!(id.as_str(), "session.open" | "composer.open") =>
            {
                out.push((id.clone(), label.clone()))
            }
            ViewNode::Stack { children, .. } => {
                for child in children {
                    actions(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    actions(
        state
            .slot(state.selected_task(), S::SESSION_ROW_CONTEXT_MENU)
            .unwrap_or(&ViewNode::DefaultSlot),
        &mut out,
    );
    if out.is_empty() {
        actions(&ViewNode::DefaultSlot, &mut out);
    }
    if state.may_read_chapters() {
        out.push(("session.chapters".into(), "Read chapters".into()));
    }
    // Opening another pane is a built-in command. A lens cannot supply its target.
    if state.rex_target().is_some() {
        out.push(("session.rex".into(), "Open in Rex".into()));
    }
    state.add_mark_actions(&mut out);
    out
}

fn back_block<'a>(state: &TuiState, area: Rect, title: &'a str, label: &'a str) -> Block<'a> {
    let target = Rect::new(
        area.x.saturating_add(1),
        area.y,
        (label.chars().count() as u16).min(area.width.saturating_sub(2)),
        1,
    )
    .intersection(area);
    state.record(target, WidgetId::Back);
    let style = if state.hovered(&WidgetId::Back) {
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::UNDERLINED)
    } else {
        Style::default().fg(ACCENT)
    };
    block(Line::from(vec![
        Span::styled(label, style),
        Span::raw(" "),
        Span::styled(title, Style::default().fg(INK)),
    ]))
}

/// Clamp to the final visible row after a host refresh, a resize, or repeated scrolling.
fn draw_scrolled(frame: &mut Frame, area: Rect, state: &TuiState, text: Text<'_>) {
    draw_wrapped(
        frame,
        area,
        state,
        crate::wrapped::Wrapped::new(text, area.width),
    );
}

fn draw_wrapped(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    page: crate::wrapped::Wrapped<'_>,
) {
    let last = page.rows.saturating_sub(usize::from(area.height));
    let skip = state.page_scroll.get().min(last);
    state.page_scroll.set(skip);
    state.document(frame, Pane::Page, area, skip, page.rows);
    page.draw(frame, area, skip);
}

fn plugins(frame: &mut Frame, area: Rect, state: &TuiState) {
    if let Some((page, node)) = &state.workspace_page {
        let title: String = page.title.chars().filter(|c| !c.is_control()).collect();
        let panel = back_block(state, area, &title, "‹ Pages");
        let body = panel.inner(area);
        frame.render_widget(panel, area);
        state.record(body, WidgetId::PageBody);
        let text: String = caption(node, "")
            .chars()
            .filter(|ch| *ch == '\n' || !ch.is_control())
            .collect();
        let viewport = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length((body.height / 3).min(7)),
        ])
        .split(body);
        let rendered = crate::canvas::draw(frame, state, viewport[1], node);
        let rect = if rendered { viewport[0] } else { body };
        draw_scrolled(frame, rect, state, Text::from(text));
        return;
    }
    let lifecycle_active = state.lifecycle_active();
    let lifecycle = if state.plugins.is_empty() {
        0
    } else {
        let available = if state.workspace_pages.is_empty() {
            area.height.saturating_sub(3)
        } else {
            area.height / 3
        };
        (state
            .plugins
            .len()
            .saturating_add(2)
            .min(usize::from(available.max(3)))) as u16
    };
    let sections =
        Layout::vertical([Constraint::Min(1), Constraint::Length(lifecycle)]).split(area);
    let catalog = block("Workspace pages").inner(sections[0]);
    state.record(sections[0], WidgetId::Pages);
    let entries: Vec<_> = state
        .workspace_pages
        .iter()
        .map(|page| {
            ListItem::new(
                format!("{}   {}", page.title, page.plugin_id)
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .collect::<String>(),
            )
            .style(
                if state.hovered(&WidgetId::Page(page.id.clone(), page.plugin_id.clone())) {
                    Style::default().add_modifier(Modifier::UNDERLINED)
                } else {
                    Style::default()
                },
            )
        })
        .collect();
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new("No workspace pages available").block(block("Workspace pages")),
            sections[0],
        );
    } else {
        let mut cursor = state
            .lists
            .catalog
            .cursor(state.page_selection, entries.len(), catalog);
        frame.render_stateful_widget(
            List::new(entries)
                .block(block("Workspace pages"))
                .highlight_symbol("› ")
                .highlight_style(Style::default().fg(if lifecycle_active {
                    MUTED
                } else {
                    ACCENT
                })),
            sections[0],
            &mut cursor,
        );
        state.document(
            frame,
            Pane::Catalog,
            catalog,
            cursor.offset(),
            state.workspace_pages.len(),
        );
        for (index, page) in state
            .workspace_pages
            .iter()
            .skip(cursor.offset())
            .take(usize::from(catalog.height))
            .enumerate()
        {
            state.record(
                Rect::new(catalog.x, catalog.y + index as u16, catalog.width, 1),
                WidgetId::Page(page.id.clone(), page.plugin_id.clone()),
            );
        }
    }
    if lifecycle > 0 {
        let hooks = state.plugins.iter().map(|p| {
            ListItem::new(format!(
                "{}   {}",
                crate::forum_panel::clean(&p.name, false),
                if p.enabled { "Enabled" } else { "Disabled" }
            ))
        });
        let border = block("Lifecycle plugins");
        let body = border.inner(sections[1]);
        let mut cursor =
            state
                .lists
                .lifecycle
                .cursor(state.lifecycle_selection, state.plugins.len(), body);
        frame.render_stateful_widget(
            List::new(hooks)
                .block(border)
                .highlight_symbol(if lifecycle_active { "› " } else { "  " })
                .highlight_style(Style::default().fg(if lifecycle_active { ACCENT } else { INK })),
            sections[1],
            &mut cursor,
        );
        state.document(
            frame,
            Pane::Lifecycle,
            body,
            cursor.offset(),
            state.plugins.len(),
        );
        state.record(sections[1], WidgetId::Lifecycle);
    }
}

pub fn draw(frame: &mut Frame, area: Rect, state: &TuiState) {
    match state.workspace {
        WorkspaceTab::Sessions if state.editor == InputMode::Composer => {}
        WorkspaceTab::Sessions => sessions(frame, area, state),
        WorkspaceTab::Forum => forum(frame, area, state),
        WorkspaceTab::Missions => missions(frame, area, state),
        WorkspaceTab::Plugins => plugins(frame, area, state),
        WorkspaceTab::Pool => {}
    }
    match state.editor {
        InputMode::Normal => {}
        mode => {
            let width = area.width.saturating_sub(4).min(72);
            let inner_width = width.saturating_sub(2);
            let room = area.height.saturating_sub(2);
            let limit = if mode == InputMode::Composer && state.voice.notice.is_some() {
                room
            } else {
                room.min(10)
            };
            let mut caret = None;
            // A menu item occupies one row. Use the same list for geometry,
            // rendering, and hit testing even when a label exceeds the width.
            let menu = (mode == InputMode::ContextMenu).then(|| menu_items(state));
            let text: Text<'static> = match mode {
                InputMode::ContextMenu => Text::default(),
                InputMode::Composer => {
                    state.composer_width.set(inner_width);
                    let (text, at) = composer_text(state, inner_width, limit);
                    caret = Some(at);
                    text
                }
                InputMode::Search => {
                    // Search edits the end of the query. Page keys and the wheel
                    // navigate results, so keep the insertion point in view.
                    let query = crate::forum_panel::clean(&state.draft, true);
                    let columns = usize::from(inner_width.saturating_sub(1).max(1));
                    let mut starts = crate::document::row_starts(&query, columns);
                    let first = starts.len().saturating_sub(usize::from(limit));
                    starts.push(query.len());
                    let lines: Vec<_> = starts[first..]
                        .windows(2)
                        .map(|pair| {
                            let row = &query[pair[0]..pair[1]];
                            Line::raw(row.trim_end_matches('\n').to_owned())
                        })
                        .collect();
                    if let Some(last) = lines.last() {
                        caret = Some((last.width() as u16, (lines.len() - 1) as u16));
                    }
                    Text::from(lines)
                }
                InputMode::Normal => unreachable!(),
            };
            let paragraph = Paragraph::new(text);
            let paragraph = if mode == InputMode::Search {
                paragraph
            } else {
                paragraph.wrap(Wrap { trim: false })
            };
            let rows = menu
                .as_ref()
                .map_or_else(|| paragraph.line_count(inner_width), Vec::len)
                .min(usize::from(limit)) as u16;
            let height = area.height.min(rows.saturating_add(2).max(5));
            let rect = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            let title = match mode {
                InputMode::Search => "Search sessions",
                InputMode::Composer => "New prompt",
                InputMode::ContextMenu => state.mark_menu_title(),
                InputMode::Normal => unreachable!(),
            };
            state.record(rect, WidgetId::Overlay);
            frame.render_widget(Clear, rect);
            if let Some(items) = menu {
                let rows: Vec<_> = items
                    .iter()
                    .enumerate()
                    .map(|(i, (_, label))| {
                        let text = crate::forum_panel::clean(label, false);
                        ListItem::new(text).style(if state.hovered(&WidgetId::MenuItem(i)) {
                            Style::default().add_modifier(Modifier::UNDERLINED)
                        } else {
                            Style::default()
                        })
                    })
                    .collect();
                let body = block(title).inner(rect);
                let mut cursor = state
                    .lists
                    .menu
                    .cursor(state.menu_selection, items.len(), body);
                frame.render_stateful_widget(
                    List::new(rows)
                        .block(block(title))
                        .highlight_symbol("› ")
                        .highlight_style(Style::default().fg(ACCENT)),
                    rect,
                    &mut cursor,
                );
                state.document(frame, Pane::Menu, body, cursor.offset(), items.len());
                for (i, index) in (cursor.offset()..items.len())
                    .take(usize::from(body.height))
                    .enumerate()
                {
                    state.record(
                        Rect::new(body.x, body.y + i as u16, body.width, 1),
                        WidgetId::MenuItem(index),
                    );
                }
                return;
            }

            let mut frame_block = block(title);
            if mode == InputMode::Composer && width > 18 {
                frame_block = frame_block.title(
                    Line::styled(state.composer.scroll_hint(), Style::new().fg(ACCENT))
                        .right_aligned(),
                );
            }
            if mode == InputMode::Composer
                && let Some(row) = voice_row(state, width)
            {
                frame_block = frame_block.title_bottom(row);
            }
            frame.render_widget(paragraph.block(frame_block), rect);
            if let Some((x, y)) = caret
                && x < rect.width.saturating_sub(2)
                && y < rect.height.saturating_sub(2)
                && !state.voice.recording()
            {
                frame.set_cursor_position((rect.x + 1 + x, rect.y + 1 + y));
            }
        }
    }
}

/// Use the logical block's tone on every wrapped row, with its Markdown markers still visible.
pub(crate) fn composer_line(
    text: String,
    tone: crate::compose::LineTone,
    starts_line: bool,
) -> Line<'static> {
    use crate::compose::LineTone;
    let dim = Style::default().fg(MUTED).add_modifier(Modifier::DIM);
    match tone {
        LineTone::Code => Line::styled(text, dim),
        LineTone::Heading if starts_line => {
            let first = text.trim_start_matches(' ');
            let marker_end = text.len() - first.trim_start_matches('#').len();
            let (marker, rest) = text.split_at(marker_end);
            Line::from(vec![
                Span::styled(marker.to_owned(), dim),
                Span::styled(
                    rest.to_owned(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ])
        }
        LineTone::Heading => Line::styled(text, Style::default().add_modifier(Modifier::BOLD)),
        LineTone::Plain => Line::from(text),
    }
}

/// The visible wrapped body plus the surrounding plugin and dictation rows.
fn composer_text(state: &TuiState, width: u16, height: u16) -> (Text<'static>, (u16, u16)) {
    let chips = projected(state, None, S::COMPOSER_CHIPS, "");
    let hints = draft_action_hints(state);
    let tools = projected(state, None, S::COMPOSER_TOOLS, "");
    let voice = &state.voice;
    let dim = Style::default().fg(MUTED).add_modifier(Modifier::DIM);
    let mut lines = Vec::new();
    if !chips.is_empty() {
        lines.extend(Text::from(chips).lines);
    }
    let reserved = lines.len()
        + hints.lines().count()
        + tools.lines().count()
        + voice.notice.as_ref().map_or(0, |notice| {
            Paragraph::new(notice.as_str())
                .wrap(Wrap { trim: false })
                .line_count(width)
        });
    let available = usize::from(height).saturating_sub(reserved).max(1) as u16;
    let view = state.composer.view(&state.draft, width, available);
    let caret = (
        view.caret.0,
        view.caret
            .1
            .saturating_add(lines.len().min(u16::MAX as usize) as u16),
    );
    let mut body: Vec<_> = view
        .lines
        .into_iter()
        .zip(view.tones)
        .zip(view.source_offsets)
        .map(|((text, tone), at)| {
            let starts_line = at == 0 || state.draft.as_bytes().get(at - 1) == Some(&b'\n');
            composer_line(text, tone, starts_line)
        })
        .collect();
    if state.draft.is_empty() && !voice.recording() && voice.notice.is_none() {
        body = vec![Line::styled("Describe the work", dim)];
    }
    let caption =
        voice.phase == voice::VoicePhase::Listening && voice.piece() > voice::CAPTION_AFTER;
    let mut anchor = Vec::new();
    if voice.recording() && !voice.live.is_empty() && !caption {
        let at = state.composer.cursor().min(state.draft.len());
        let gap = if state
            .draft
            .get(..at)
            .is_none_or(|before| before.is_empty() || before.ends_with(char::is_whitespace))
        {
            ""
        } else {
            " "
        };
        anchor.push(Span::styled(format!("{gap}{}", voice.live), dim));
    }
    if voice.phase == voice::VoicePhase::Listening {
        anchor.push(Span::styled("▍", Style::default().fg(ACCENT)));
    }
    if !anchor.is_empty()
        && let Some(line) = body.get_mut(usize::from(view.caret.1))
    {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;
        let contents = line.to_string();
        let mut col = 0;
        let split = contents
            .grapheme_indices(true)
            .find_map(|(i, g)| {
                if col >= usize::from(view.caret.0) {
                    Some(i)
                } else {
                    col += g.width();
                    None
                }
            })
            .unwrap_or(contents.len());
        let (before, after) = contents.split_at(split);
        line.spans = vec![Span::raw(before.to_owned())];
        line.spans.extend(anchor);
        line.spans.push(Span::raw(after.to_owned()));
    }
    lines.extend(body);
    let room = usize::from(width);
    if caption && width >= 30 && !voice.live.is_empty() {
        let chars: Vec<char> = voice.live.chars().collect();
        let line = if chars.len() > room {
            let tail: String = chars[chars.len() + 1 - room..].iter().collect();
            format!("…{tail}")
        } else {
            voice.live.clone()
        };
        lines.push(Line::styled(line, dim));
    }
    for block in [hints, tools] {
        if !block.is_empty() {
            lines.extend(Text::from(block).lines);
        }
    }
    if let Some(notice) = &voice.notice {
        lines.push(Line::styled(notice.clone(), Style::default().fg(MUTED)));
    }
    (Text::from(lines), caret)
}

/// The voice row in the composer's bottom border: a glyph and a word for each state,
/// narrowing below 60 and 30 columns. Nothing is drawn while voice is off and idle.
pub(crate) fn voice_row(state: &TuiState, width: u16) -> Option<Line<'static>> {
    use voice::{VoiceMode, VoicePhase};
    let v = &state.voice;
    let tier = if width >= 60 {
        2
    } else if width >= 30 {
        1
    } else {
        0
    };
    let pick = |wide: String, mid: String, narrow: String| [narrow, mid, wide][tier].clone();
    let ink = |text: String| Some(Line::from(Span::styled(text, Style::default().fg(INK))));
    let s = |text: &str| text.to_owned();
    let time = voice::clock(v.elapsed());
    if v.warming() {
        return ink(pick(s("keep holding…"), s("keep holding…"), s("…")));
    }
    match &v.phase {
        VoicePhase::Idle => match v.mode {
            _ if !state.draft.is_empty() => None,
            VoiceMode::Off => None,
            VoiceMode::Hold => ink(pick(
                s("hold Space to talk · F2 dictate · Enter send"),
                s("Space or F2 to talk"),
                s("F2 talk"),
            )),
            VoiceMode::Tap => ink(pick(
                s("tap Space to talk · F2 dictate · Enter send"),
                s("Space or F2 to talk"),
                s("F2 talk"),
            )),
        },
        // The helper says nothing while macOS asks for the microphone the first time.
        VoicePhase::Arming if v.arming_long() => ink(pick(
            s("Starting… allow the microphone if macOS asks  F2 cancel"),
            s("Allow the microphone?"),
            s("…"),
        )),
        VoicePhase::Arming => ink(pick(s("Starting…  F2 cancel"), s("Starting…"), s("…"))),
        VoicePhase::Listening => {
            let (dot, style) = if state.no_color {
                ("*", Style::default().fg(INK))
            } else {
                ("●", Style::default().fg(ALERT))
            };
            Some(Line::from(vec![
                Span::styled(dot, style),
                Span::styled(
                    pick(
                        format!(" Listening {time}  F2 or Esc to pause"),
                        format!(" {time}  F2 pause"),
                        format!(" {time}"),
                    ),
                    Style::default().fg(INK),
                ),
            ]))
        }
        VoicePhase::Finishing => ink(pick(s("Finishing…"), s("Finishing…"), s("…"))),
        VoicePhase::Paused => Some(Line::from(vec![
            Span::styled(
                pick(s("▶ Resume F2"), s("▶ Resume F2"), s("▶ F2")),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                pick(
                    format!(" · Paused {time} · Enter send"),
                    format!(" · {time}"),
                    String::new(),
                ),
                Style::default().fg(MUTED),
            ),
        ])),
        VoicePhase::Failed(reason) => {
            let text = format!("Failed: {reason}");
            let room = usize::from(width.saturating_sub(4));
            ink(if tier == 0 {
                s("Failed")
            } else if text.chars().count() > room {
                format!(
                    "{}…",
                    text.chars()
                        .take(room.saturating_sub(1))
                        .collect::<String>()
                )
            } else {
                text
            })
        }
    }
}

fn row_visual<'a>(
    state: &'a TuiState,
    row: &'a vapor_app_core::PresentedSessionRow,
) -> (&'a str, Option<&'a str>) {
    fn leading(node: &ViewNode) -> Option<(&str, Option<&str>)> {
        match node {
            ViewNode::IconTile {
                fallback_glyph,
                icon_sha256,
                ..
            } => Some((fallback_glyph, icon_sha256.as_deref())),
            ViewNode::BadgePill { label, .. } => Some((label, None)),
            ViewNode::Stack { children, .. } => children.iter().find_map(leading),
            _ => None,
        }
    }
    state
        .slot(Some(&row.task), S::SESSION_ROW_LEADING_VISUAL)
        .and_then(leading)
        .unwrap_or_else(|| {
            (
                if row.task.facets.contains_key("session-art")
                    && !row
                        .fallback_glyph
                        .chars()
                        .any(|c| matches!(c as u32, 0xe000..=0xf8ff|0xf0000..=0x10ffff))
                {
                    &row.fallback_glyph
                } else {
                    crate::ui::provider(row.task.provider).0
                },
                row.icon_sha256.as_deref(),
            )
        })
}

use crate::app::work_list::Row as MissionRow;
use vapor_app_core::PresentedSessionRow;
use vapor_proto::chapters::SessionSummary;

enum SessionLine<'a> {
    Section(&'a str),
    Mission(MissionRow<'a>),
    MissionState(MissionRow<'a>),
    Title(&'a PresentedSessionRow),
    ChapterMatch(&'a PresentedSessionRow, &'a str),
    Turn(&'a PresentedSessionRow, &'a str, bool),
    Question(&'a PresentedSessionRow, &'a str),
    Activity(&'a PresentedSessionRow),
    Reply(&'a PresentedSessionRow, &'a str),
}

/// Keep the last cell for an ellipsis only after finding another grapheme.
/// The byte count is an upper bound on cells, so short labels need no scan.
fn card_preview(text: &str, mut room: usize) -> String {
    use crate::forum_panel::{clean, safe};
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if room == 0 {
        return String::new();
    }
    if text.len() > room {
        let mut cut = 0;
        for (at, cluster) in text.grapheme_indices(true) {
            if room > 0 {
                cut = at;
            }
            // Single-line cleaning turns each control into a space, including
            // both characters in a CRLF pair. Only copy the visible prefix.
            let cells = if cluster.chars().all(safe) {
                cluster.width()
            } else {
                cluster.chars().count()
            };
            let Some(rest) = room.checked_sub(cells) else {
                let mut visible = clean(&text[..cut], false);
                visible.push('…');
                return visible;
            };
            room = rest;
        }
    }
    clean(text, false)
}

impl<'a> SessionLine<'a> {
    fn row(&self) -> Option<&'a PresentedSessionRow> {
        match self {
            Self::Section(_) | Self::Mission(_) | Self::MissionState(_) => None,
            Self::Title(row)
            | Self::ChapterMatch(row, _)
            | Self::Turn(row, ..)
            | Self::Question(row, _)
            | Self::Activity(row)
            | Self::Reply(row, _) => Some(row),
        }
    }

    fn render(&self, state: &TuiState, width: u16) -> Paragraph<'a> {
        let preview = |text: &str, prefix: usize| {
            card_preview(text, usize::from(width).saturating_sub(prefix))
        };
        let line = match *self {
            Self::Section(name) => Line::styled(
                name,
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Self::Mission(row) => Line::from(vec![
                Span::styled("◆  ", Style::new().fg(ACCENT)),
                Span::styled(
                    preview(row.title(), 3),
                    Style::new().fg(INK).add_modifier(Modifier::BOLD),
                ),
            ]),
            Self::MissionState(row) => {
                let kind = if matches!(row, MissionRow::Kept(..)) {
                    "kept · "
                } else {
                    ""
                };
                let status = format!("   {kind}{}", row.status());
                let mut line = Line::styled(preview(&status, 0), Style::new().fg(ACCENT));
                let project = row.project();
                if !project.is_empty() && line.width() + 4 < usize::from(width) {
                    line.push_span(Span::styled(
                        format!(" · {}", preview(project, line.width() + 3)),
                        Style::new().fg(MUTED),
                    ));
                }
                line
            }
            Self::Title(row) => {
                let task = Some(&row.task);
                let (_, _, color) = crate::ui::provider(row.task.provider);
                let symbol = Span::styled(
                    crate::forum_panel::clean(row_visual(state, row).0, false),
                    Style::new().fg(color).add_modifier(Modifier::BOLD),
                );
                let title = session_title(state, &row.task, S::SESSION_ROW_TITLE);
                let title = preview(&title, symbol.width() + 1);
                let mut line = Line::from(vec![
                    symbol,
                    Span::raw(" "),
                    Span::styled(title, Style::new().fg(INK).add_modifier(Modifier::BOLD)),
                ]);
                for slot in [S::SESSION_ROW_BADGES, S::SESSION_ROW_TRAILING_ACTIONS] {
                    let badge = projected(state, task, slot, "");
                    if !badge.is_empty() {
                        line.push_span(Span::raw("  "));
                        line.push_span(Span::raw(crate::forum_panel::clean(&badge, false)));
                    }
                }
                line
            }
            Self::ChapterMatch(_, text) => {
                let prefix = Span::styled("   Chapter · ", Style::new().fg(MUTED));
                let body = preview(text, prefix.width());
                Line::from(vec![prefix, Span::raw(body)])
            }
            Self::Turn(_, text, pending) => {
                // Put the reason first in narrow lists. The detail keeps the
                // full status and a pending reply always keeps its own words.
                let compact = if !pending && !vapor_proto::chapters::has_original(text) {
                    text.strip_prefix("Summary unavailable. ").unwrap_or(text)
                } else {
                    text
                };
                let marker = if pending || !crate::session_detail::generated(text) {
                    "   "
                } else {
                    " ✦ "
                };
                let prefix = Span::styled(marker, Style::new().fg(MUTED));
                let mut line = style_summary(state, preview(compact, prefix.width()), pending);
                line.spans.insert(0, prefix);
                line
            }
            Self::Question(_, text) => Line::from(vec![
                Span::raw("   "),
                Span::styled(preview(text, 3), Style::new().fg(color(surface::WARN))),
            ]),
            Self::Reply(_, text) => {
                let prefix = Span::styled("   Reply · ", Style::new().fg(MUTED));
                let body = preview(text, prefix.width());
                Line::from(vec![prefix, Span::raw(body)])
            }
            Self::Activity(row) => {
                let (status, tone) = session_status(state, row);
                let (_, provider, _) = crate::ui::provider(row.task.provider);
                let meta = projected(
                    state,
                    Some(&row.task),
                    S::SESSION_ROW_META,
                    &row.project_label,
                );
                let mission = row.task.facets.get("vapor.mission").is_some_and(|mission| {
                    mission["mission_id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty())
                        && mission["run_id"].as_str().is_some_and(|id| !id.is_empty())
                });
                let mut line = Line::styled(format!("   {status}"), Style::new().fg(tone));
                let project = crate::forum_panel::clean(&meta, false);
                session_context(&mut line, width, provider, mission, project.trim());
                line
            }
        };
        let mut style = Style::default();
        if let Self::Mission(row) | Self::MissionState(row) = self {
            if row.selected(state) {
                style = style.bg(color(surface::SELECTION));
            }
            if state.hovered(&WidgetId::WorkMission(row.target())) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
        }
        if let Some(row) = self.row() {
            if row.selected && !state.mission_focused() {
                style = style.bg(color(surface::SELECTION));
            }
            if state.hovered(&WidgetId::Session(
                row.task.host_id.clone(),
                row.task.id.clone(),
            )) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
        }
        Paragraph::new(line).style(style)
    }
}

// spec[impl session.grid.activity] spec[impl ui.chip.project-label]
fn session_context(line: &mut Line<'_>, width: u16, provider: &str, mission: bool, project: &str) {
    use unicode_width::UnicodeWidthStr;

    // In a narrow split, keep the last label at the right edge as activity
    // changes. A 41-column pane has 39 cells between borders, enough for
    // the indent, "Running commands · Antigravity · app".
    const SPACED_CONTEXT: u16 = 39;
    let room = usize::from(width).saturating_sub(line.width());

    // Prefer the Mission and project to repeating the provider. Detail
    // includes the project and provider even when an entire label won't fit.
    let mission = if mission { "Mission" } else { "" };
    for (name, label) in [(provider, project), ("", project), (provider, ""), ("", "")] {
        let fields = [(name, MUTED), (mission, ACCENT), (label, MUTED)];
        let shown = fields.iter().filter(|(text, _)| !text.is_empty());
        let (cells, gaps) = shown.clone().fold((0, 0), |(cells, gaps), (text, _)| {
            (cells + text.width(), gaps + 1)
        });
        if cells + 2 * gaps > room {
            continue;
        }
        let gap = if width >= SPACED_CONTEXT && cells + 3 * gaps <= room {
            " · "
        } else {
            let padding = room - cells - 2 * gaps;
            if gaps > 0 && padding > 0 {
                line.push_span(Span::raw(" ".repeat(padding)));
            }
            "  "
        };
        for (text, ink) in shown {
            line.push_span(Span::styled(format!("{gap}{text}"), Style::new().fg(*ink)));
        }
        break;
    }
}

// spec[impl session.title.automatic]
fn session_title(state: &TuiState, task: &vapor_proto::TaskRecord, slot: &str) -> String {
    // A changing chapter is still searchable and available in the reader.
    // Both headings stay with the session while its summary refreshes.
    projected(state, Some(task), slot, &task.title)
}

// spec[impl session.activity.thinking-first]
// Only the current public label is eligible. The current response summary
// stays beside it in the grid and detail even with just a working signal.
fn live_activity(task: &vapor_proto::TaskRecord) -> &'static str {
    use vapor_proto::LiveActivity;
    LiveActivity::from_label(&task.headline)
        .unwrap_or(LiveActivity::Working)
        .label()
}

// spec[impl session.grid.activity]
pub(crate) fn session_status<'a>(
    state: &'a TuiState,
    row: &PresentedSessionRow,
) -> (&'a str, Color) {
    use vapor_proto::{AttentionKind, TaskState};
    let task = &row.task;
    if row.bucket == vapor_app_core::SessionBucket::NeedsYou
        && let Some(attention) = &task.attention
    {
        let reason = match attention.kind {
            AttentionKind::Permission => "Approval",
            AttentionKind::Question => "Question",
            AttentionKind::Auth => "Sign in",
            AttentionKind::Limit => "Quota limit",
            AttentionKind::Error => "Error",
        };
        return (reason, color(surface::WARN));
    }
    match task.state {
        TaskState::Working => (
            state
                .counted_activity(task)
                .unwrap_or_else(|| live_activity(task)),
            ACCENT,
        ),
        TaskState::Launching => ("Launching", ACCENT),
        TaskState::Waiting => ("Waiting", ACCENT),
        TaskState::Idle if row.bucket == vapor_app_core::SessionBucket::Working => {
            ("Watching PR", ACCENT)
        }
        TaskState::Idle => ("Ready", color(surface::OK)),
        TaskState::Failed => ("Failed", ALERT),
        TaskState::Exited => ("Ended", MUTED),
    }
}

// spec[impl session.summary.generated+2] spec[impl summary.pending.original]
fn session_sections(
    state: &TuiState,
    row: &SessionSummary,
    prompt: &str,
) -> Option<crate::session_detail::Sections> {
    let generated = row.source == "supplied_digests";
    let pending = row.pending_turn.is_some();
    let (chapter, latest) = if let Some(preview) = &row.pending_turn {
        let label = if state.summary_phase.is_some() {
            "Request"
        } else {
            "Request · Summarizing"
        };
        (
            (label, preview.request.as_str()),
            ("Response", preview.response.as_str()),
        )
    } else if let Some(reply) = &row.reply_excerpt {
        // Keep the verified chapter above the newer local reply. The indexed
        // activity counts are not a summary of the person's conversation.
        let first = if generated {
            ("✦ Chapter", row.chapter.summary.as_str())
        } else {
            ("Prompt", prompt)
        };
        (first, ("Reply excerpt", reply.summary.as_str()))
    } else if generated {
        let label = if row.pending_from.is_some() {
            "✦ Previous turn"
        } else {
            "✦ Latest turn"
        };
        (
            ("✦ Chapter", row.chapter.summary.as_str()),
            (label, row.latest_turn.summary.as_str()),
        )
    } else {
        return None;
    };
    Some(crate::session_detail::Sections {
        pending,
        same_digest: generated
            && (pending || row.reply_excerpt.is_none())
            && !row.chapter.summary.is_empty()
            && row.chapter.summary == row.latest_turn.summary,
        confirmed: (pending && generated).then(|| {
            [
                summary_line(state, &row.chapter.summary, false),
                summary_line(state, &row.latest_turn.summary, false),
            ]
        }),
        chapter: (chapter.0, summary_line(state, chapter.1, pending)),
        latest: (latest.0, summary_line(state, latest.1, pending)),
    })
}

// spec[impl summary.pending.original]
fn summary_line(state: &TuiState, text: &str, pending: bool) -> Line<'static> {
    style_summary(state, crate::forum_panel::clean(text, false), pending)
}

fn style_summary(state: &TuiState, text: String, pending: bool) -> Line<'static> {
    use unicode_segmentation::UnicodeSegmentation;
    let Some(phase) = state.summary_phase.filter(|_| pending) else {
        return Line::from(text);
    };
    // A low-contrast band moves over the preview without changing its contents or width.
    let pos = phase % 16 * 4;
    let mut edges = text.grapheme_indices(true);
    let start = edges.nth(pos).map_or(text.len(), |(n, _)| n);
    let end = edges.nth(5).map_or(text.len(), |(n, _)| n);
    Line::from(vec![
        Span::raw(text[..start].to_string()),
        Span::styled(text[start..end].to_string(), Style::default().fg(ACCENT)),
        Span::raw(text[end..].to_string()),
    ])
}

/// A row of cells stays together when a neighboring summary arrives. Compute
/// offsets in document rows so a long session list cannot wrap at 65,536.
struct SessionLayout<'a> {
    list: Option<Rect>,
    detail: Option<Rect>,
    columns: usize,
    first: usize,
    last: usize,
    count: usize,
    lines: Vec<(Rect, SessionLine<'a>)>,
}

// spec[impl ui.terminal.responsive] spec[impl session.grid.activity]
impl<'a> SessionLayout<'a> {
    fn new(area: Rect, state: &'a TuiState) -> Self {
        let regular = ViewportClass::from_terminal_cols(area.width) == ViewportClass::Regular;
        let largest = state
            .sessions
            .sections
            .iter()
            .map(|s| s.rows.len())
            .max()
            .unwrap_or(0);
        let width = if regular {
            // Keep room for two 28-cell tiles, a gutter and both borders
            // at the first regular width. A single column favors reading.
            let share = if largest > 1 { 60 } else { 38 };
            (u32::from(area.width) * share / 100) as u16
        } else if state.detail_open {
            0
        } else {
            area.width
        };
        let mut layout = Self {
            list: (width > 0).then_some(Rect { width, ..area }),
            detail: (width < area.width).then(|| Rect {
                x: area.x + width,
                width: area.width - width,
                ..area
            }),
            columns: 1,
            first: 0,
            last: 0,
            count: 0,
            lines: Vec::new(),
        };
        let Some(list) = layout.list else {
            return layout;
        };
        let inner = block("").inner(list);
        if inner.is_empty() {
            return layout;
        }
        let cols = if regular {
            ((inner.width + 1) / 29).max(1)
        } else {
            1
        };
        layout.columns = usize::from(cols).min(largest.max(1));
        let mut y = 0usize;
        let mut positions = Vec::new();
        let mut bands = Vec::new();
        let mut selected = usize::MAX;
        let mut needed = 0;
        let mut section = None;
        for (index, mission) in state.work_rows().enumerate() {
            use crate::app::work_list::{ARCHIVE_TITLE, archived};
            bands.push((index, y));
            let title = match mission {
                MissionRow::Scheduled(m) if archived(m) => ARCHIVE_TITLE,
                _ => "Missions",
            };
            if section != Some(title) {
                positions.push((y, inner.x, inner.width, SessionLine::Section(title)));
                section = Some(title);
                y += 1;
            }
            positions.push((y, inner.x, inner.width, SessionLine::Mission(mission)));
            positions.push((
                y + 1,
                inner.x,
                inner.width,
                SessionLine::MissionState(mission),
            ));
            if mission.selected(state) {
                selected = index;
                needed = (y + 2).saturating_sub(usize::from(inner.height)).min(y);
            }
            y += 2;
            layout.count += 1;
        }
        for section in &state.sessions.sections {
            positions.push((
                y,
                inner.x,
                inner.width,
                SessionLine::Section(&section.title),
            ));
            y += 1;
            for (index, band) in section.rows.chunks(layout.columns).enumerate() {
                // A section heading belongs to its first row. It cannot be
                // the only thing to disappear on a wheel gesture.
                let start = if index == 0 { y - 1 } else { y };
                bands.push((layout.count + index * layout.columns, start));
                let mut height = 0;
                for (i, row) in band.iter().enumerate() {
                    let edge = |index: usize| {
                        inner.x + ((usize::from(inner.width) + 1) * index / layout.columns) as u16
                    };
                    let x = edge(i);
                    let width = edge(i + 1) - x - 1;
                    let mut count = 0;
                    let mut push = |line| {
                        positions.push((y + count, x, width, line));
                        count += 1;
                    };
                    push(SessionLine::Title(row));
                    push(SessionLine::Activity(row));
                    // Keep the actual question in view beside the other reader.
                    // Never project an approval, sign-in detail or error as text.
                    if state.can_manage_sessions()
                        && row.bucket == vapor_app_core::SessionBucket::NeedsYou
                        && let Some(request) = &row.task.attention
                        && request.kind == vapor_proto::AttentionKind::Question
                        && !request.message.trim().is_empty()
                    {
                        push(SessionLine::Question(row, &request.message));
                    }
                    if let Some(summary) = state.session_summary(&row.task) {
                        // Explain a private search hit without turning the
                        // changing chapter into the session's name.
                        if !state.sessions.query.is_empty()
                            && let Some(title) = summary.chapter.title.as_deref()
                            && title != "Summary unavailable"
                            && title != row.task.title
                        {
                            let lower = title.to_lowercase();
                            if state
                                .sessions
                                .query
                                .split_whitespace()
                                .any(|word| lower.contains(&word.to_lowercase()))
                            {
                                push(SessionLine::ChapterMatch(row, title));
                            }
                        }
                        if summary.source == "supplied_digests" && summary.reply_excerpt.is_none() {
                            push(SessionLine::Turn(row, &summary.latest_turn.summary, false));
                        }
                        if let Some(pending) = &summary.pending_turn {
                            push(SessionLine::Turn(row, &pending.response, true));
                        } else if let Some(reply) = &summary.reply_excerpt {
                            push(SessionLine::Reply(row, &reply.summary));
                        }
                    }
                    height = height.max(count);
                }
                if !state.mission_focused() && band.iter().any(|r| r.selected) {
                    selected = bands.len() - 1;
                    needed = (y + height)
                        .saturating_sub(usize::from(inner.height))
                        .min(y);
                }
                y += height;
            }
            layout.count += section.rows.len();
        }
        // Showing the last title need not show its activity or summary.
        // Find the first complete band that fits the entire tail, using the
        // same line geometry for the thumb, movement and subsequent draws.
        let offset = if bands.is_empty() {
            0
        } else {
            let bottom = y.saturating_sub(usize::from(inner.height));
            let last = bands
                .partition_point(|&(_, top)| top < bottom)
                .min(bands.len() - 1);
            let first = bands
                .partition_point(|&(_, top)| top < needed)
                .min(selected);
            let wanted = state.lists.sessions.get();
            let anchor = bands
                .partition_point(|&(index, _)| index <= wanted)
                .saturating_sub(1);
            let current = anchor.clamp(first, last.min(selected));
            layout.first = bands[current].0;
            layout.last = bands[last].0;
            bands[current].1.max(needed)
        };
        for (y, x, width, line) in positions {
            if y < offset || y - offset >= usize::from(inner.height) {
                continue;
            }
            let row = inner.y + (y - offset) as u16;
            if matches!(line, SessionLine::Section(_)) && row + 1 == inner.bottom() {
                continue;
            }
            layout.lines.push((Rect::new(x, row, width, 1), line));
        }
        layout
    }
}

pub(crate) fn visible_rows(
    state: &TuiState,
    screen: Rect,
) -> Vec<(u16, u16, &PresentedSessionRow)> {
    // Refresh the same titles while the search box is active. A withdrawal
    // must take effect before the person closes the editor.
    if state.workspace != WorkspaceTab::Sessions || state.chapters.is_some() {
        return vec![];
    }
    let [_, main, _] = crate::ui::workspace_areas(state, screen);
    SessionLayout::new(main, state)
        .lines
        .into_iter()
        .filter_map(|(cell, line)| match line {
            SessionLine::Title(row) if cell.width >= 2 => Some((cell.x + 1, cell.y + 1, row)),
            _ => None,
        })
        .collect()
}

pub(crate) fn visible_icons(state: &TuiState, screen: Rect) -> Vec<(u16, u16, &str)> {
    if state.editor != InputMode::Normal {
        return Vec::new();
    }
    visible_rows(state, screen)
        .into_iter()
        .filter_map(|(x, y, row)| Some((x, y, row_visual(state, row).1?)))
        .collect()
}

// spec[impl ui.navigation.compact-detail]
fn sessions(frame: &mut Frame, area: Rect, state: &TuiState) {
    let title = if state.sessions.query.is_empty() {
        "Sessions".into()
    } else {
        format!("Sessions / {}", state.sessions.query)
    };
    if state.work_count() == 0 {
        state.detail_reader.clear();
        let (message, action, target) =
            if state.sessions.query.is_empty() && state.showing_archive() {
                (
                    "No archived sessions",
                    state.archive_shortcut(),
                    WidgetId::Archive,
                )
            } else if state.sessions.query.is_empty() && state.session_count() < state.tasks.len() {
                (
                    "All sessions archived",
                    state.archive_shortcut(),
                    WidgetId::Archive,
                )
            } else if state.sessions.query.is_empty() {
                (
                    "No tracked sessions",
                    state.prompt_shortcut(),
                    WidgetId::NewPrompt,
                )
            } else if state.has_work_missions() {
                ("No matching rows", "Esc clear search", WidgetId::Back)
            } else {
                ("No matching sessions", "Esc clear search", WidgetId::Back)
            };
        let border = block(title);
        let inner = border.inner(area);
        let mut lines = vec![Line::raw(message)];
        if state.editor == InputMode::Normal && inner.height >= 2 {
            let mut style = Style::new().fg(ACCENT);
            if state.hovered(&target) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            lines.push(Line::styled(action, style));
            state.record(
                Rect::new(
                    inner.x,
                    inner.y + 1,
                    inner.width.min(action.len() as u16),
                    1,
                ),
                target,
            );
        }
        frame.render_widget(Paragraph::new(lines).block(border), area);
        return;
    }

    let layout = SessionLayout::new(area, state);
    state.frame.borrow_mut().grid_columns = layout.columns;
    if let Some(rect) = layout.list {
        let border = block(if state.sessions.query.is_empty() {
            ""
        } else {
            title.as_str()
        });
        let border =
            if state.editor == InputMode::Normal && !state.replying() && !state.panel_focused() {
                border.border_style(Style::new().fg(ACCENT))
            } else {
                border
            };
        let inner = border.inner(rect);
        frame.render_widget(border, rect);
        state.record(inner, WidgetId::Sessions);
        let visible = layout
            .lines
            .iter()
            .filter(|(_, line)| matches!(line, SessionLine::Title(_) | SessionLine::Mission(_)))
            .count();
        if visible != 0 {
            state.lists.sessions.set(layout.first);
        }
        state.track(
            frame,
            Pane::Sessions,
            inner,
            layout.first..layout.first + visible,
            layout.count,
            layout.last,
        );
        for (cell, line) in layout.lines {
            frame.render_widget(line.render(state, cell.width), cell);
            if let SessionLine::Title(row) = &line
                && state.graphics_mode == crate::GraphicsMode::KittyGraphics
                && state.editor == InputMode::Normal
                && cell.width >= 2
            {
                let mut ctx = state.frame.borrow_mut();
                if let Some(sha) = row_visual(state, row).1 {
                    ctx.session_icons
                        .push((Rect::new(cell.x, cell.y, 2, 1), sha.to_owned()));
                } else if !row.task.facets.contains_key("session-art")
                    && state
                        .slot(Some(&row.task), S::SESSION_ROW_LEADING_VISUAL)
                        .is_none()
                {
                    ctx.provider_marks.push(crate::provider_marks::Mark {
                        x: cell.x,
                        y: cell.y,
                        provider: row.task.provider,
                        selected: row.selected && !state.mission_focused(),
                    });
                }
            }
            if let SessionLine::Mission(mission) | SessionLine::MissionState(mission) = &line {
                state.record(cell, WidgetId::WorkMission(mission.target()));
            }
            if let Some(row) = line.row() {
                state.record(
                    cell,
                    WidgetId::Session(row.task.host_id.clone(), row.task.id.clone()),
                );
            }
        }
    }
    let Some(detail_area) = layout.detail else {
        state.detail_reader.clear();
        return;
    };
    if state.mission_focused() {
        state.detail_reader.clear();
        let border = if layout.list.is_none() {
            back_block(state, detail_area, "", "‹ Sessions")
        } else {
            block("Mission detail")
        };
        let Some(row) = state.work_selection() else {
            frame.render_widget(
                Paragraph::new("Mission changed. Select a row.")
                    .wrap(Wrap { trim: true })
                    .block(border),
                detail_area,
            );
            return;
        };
        let inner = border.inner(detail_area);
        let plain = |text: &str| crate::app::work_list::label(text);
        let mut lines = Vec::new();
        let action = match row {
            MissionRow::Kept(..) => state.kept_session().map(|(target, source)| {
                (
                    "s Open session",
                    WidgetId::WorkSession(target, Box::new(source)),
                )
            }),
            MissionRow::Scheduled(_) => {
                Some(("Enter Open Mission", WidgetId::WorkMission(row.target())))
            }
        };
        if let Some((label, target)) = action
            && inner.height > 0
            && inner.width >= label.len() as u16
        {
            let mut style = Style::new().fg(ACCENT);
            if state.hovered(&target) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            state.record(Rect::new(inner.x, inner.y, label.len() as u16, 1), target);
            lines.push(Line::styled(label, style));
        }
        lines.extend([
            Line::styled(
                plain(row.title()),
                Style::new().fg(INK).add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                format!("{} · {}", row.kind(), plain(row.status())),
                Style::new().fg(ACCENT),
            ),
            Line::raw(plain(row.project())),
            Line::raw(format!("Host  {}", plain(row.host()))),
        ]);
        if let MissionRow::Kept(_, kept) = row
            && kept.can_prompt
        {
            lines.push(Line::raw("n New prompt, then F8 to choose a kept Mission."));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: true })
                .block(border),
            detail_area,
        );
        return;
    }
    let Some(row) = state.selected_session_row() else {
        return;
    };
    let t = &row.task;
    // spec[impl session.timeline.composer]
    // Reserve the reply below the conversation before laying out pinned tabs.
    let detail_area = state.reply_area(frame, detail_area);
    let detail_area = state.mission_jump_area(frame, detail_area);
    let detail_area = state.panel_area(frame, detail_area);
    let title = session_title(state, t, S::SESSION_DETAIL_HEADER_VISUAL);
    let border = if layout.list.is_none() {
        let label = if detail_area.width < 40 && state.current_turn().is_some() {
            ""
        } else {
            "Session detail"
        };
        back_block(state, detail_area, label, "‹ Sessions")
    } else {
        block("Session detail")
    };
    let inner = border.inner(detail_area);
    frame.render_widget(border, detail_area);
    state.original_button(frame, detail_area);
    if state.draw_original(frame, inner, &crate::forum_panel::clean(&title, false)) {
        return;
    }
    let prompt = state.session_prompt(t);
    let repeats_title = prompt == title;
    let summary = state.session_summary(t);
    let sections = summary.and_then(|row| session_sections(state, row, prompt));
    // A preview needs four rows for the heading and four for both summaries.
    // While writing, keep live activity first even when long titles wrap.
    let compact = state.replying() || inner.height < 4 || (sections.is_some() && inner.height < 8);
    let (status, tone) = session_status(state, row);
    let label = Span::styled(title, Style::default().add_modifier(Modifier::BOLD));
    let mut body = if compact {
        Text::from(Line::from(vec![
            Span::styled(format!("{status} · "), Style::default().fg(tone)),
            label,
        ]))
    } else {
        Text::from(vec![
            Line::from(label),
            Line::styled(
                format!(
                    "{} · {}",
                    crate::forum_panel::clean(&t.project, false),
                    crate::ui::provider(t.provider).1
                ),
                Style::default().fg(MUTED),
            ),
            Line::default(),
        ])
    };
    // spec[impl session.live.freshness]
    // A state change can carry the last activity in the headline. Keep the
    // detail and list in sync without hiding a question or an attention card.
    if t.state == vapor_proto::TaskState::Working {
        if !compact {
            body.push_line(Line::styled(status, Style::default().fg(tone)));
        }
    } else {
        let repeated_result = matches!(
            t.state,
            vapor_proto::TaskState::Idle | vapor_proto::TaskState::Exited
        ) && t.attention.is_none()
            && summary.is_some_and(|s| {
                s.pending_turn.is_none()
                    && ((s.source == "supplied_digests" && s.chapter.summary == t.headline)
                        || s.reply_excerpt.as_ref().map_or_else(
                            || {
                                s.source == "supplied_digests"
                                    && s.latest_turn.summary == t.headline
                            },
                            |r| r.summary == t.headline,
                        ))
            });
        let headline = if t.headline.is_empty()
            || repeated_result
            || vapor_proto::LiveActivity::from_label(&t.headline).is_some()
        {
            status
        } else {
            &t.headline
        };
        let attention = projected(state, Some(t), S::SESSION_DETAIL_ATTENTION_CARD, headline);
        if !compact || attention != status {
            // The list may be hidden. Keep the reason for attention or a
            // missing reply prompt alongside the last public report.
            let show_state = !compact
                && attention != status
                && (row.bucket == vapor_app_core::SessionBucket::NeedsYou
                    || matches!(
                        t.state,
                        vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
                    ));
            let mut message = Text::from(attention);
            if show_state && let Some(first) = message.lines.first_mut() {
                first.spans.insert(
                    0,
                    Span::styled(format!("{status} · "), Style::default().fg(tone)),
                );
            }
            body.extend(message);
        }
    }
    if sections.is_none() || state.slot(Some(t), S::SESSION_DETAIL_BODY_CARDS).is_some() {
        let fallback = if sections.is_none() && !repeats_title {
            prompt
        } else {
            ""
        };
        let content = projected(state, Some(t), S::SESSION_DETAIL_BODY_CARDS, fallback);
        if !content.is_empty() {
            body.push_line("");
            body.extend(Text::from(content));
        }
    }
    let canvas = state
        .slot(Some(t), S::SESSION_DETAIL_BODY_CARDS)
        .and_then(crate::canvas::find);
    let graphic_height = if canvas.is_some() {
        detail_area.height.saturating_sub(6).min(7)
    } else {
        0
    };
    let footer = projected(state, Some(t), S::SESSION_DETAIL_FOOTER, "");
    if !footer.is_empty() {
        body.push_line(footer);
    }
    let text = Rect {
        height: inner.height.saturating_sub(graphic_height),
        ..inner
    };
    let body = crate::wrapped::Wrapped::new(body, text.width);
    crate::session_detail::draw(frame, state, text, inner.bottom(), body, sections);
    if state.editor == InputMode::Normal
        && let Some(node) = canvas
    {
        crate::canvas::draw(
            frame,
            state,
            Rect::new(inner.x, text.bottom(), inner.width, graphic_height),
            node,
        );
    }
}

pub(crate) fn mission_status(m: &vapor_proto::missions::Mission) -> &'static str {
    crate::app::work_list::scheduled_status(m).unwrap_or("waiting")
}

fn missions(frame: &mut Frame, area: Rect, state: &TuiState) {
    use crate::forum_panel::clean;
    let selected = state
        .missions
        .get(state.mission_selection)
        .filter(|_| state.mission_detail);
    if selected.is_none() {
        state.mission_reading.clear();
    }
    if let Some(m) = selected {
        if state.draw_mission_edit(frame, area) {
            return;
        }
        let area = state.chat_area(frame, area);
        let area = state.mission_jump_area(frame, area);
        let area = state.panel_area(frame, area);
        let border = back_block(state, area, "", "‹ Missions");
        let inner = border.inner(area);
        frame.render_widget(border, area);
        if inner.is_empty() {
            return;
        }
        state.record(inner, WidgetId::PageBody);
        let reading = &state.mission_reading;
        let (page, rows) = reading.layout(m, inner.width);
        let inner = state.draw_result_links(frame, inner);
        let wrap = |lines| crate::wrapped::Wrapped::new(Text::from(lines), inner.width);
        let heading = |title, color| {
            vec![
                Line::from(""),
                Line::styled(title, Style::default().fg(color)),
            ]
        };
        let width = usize::from(inner.width);
        let (overview, more) = mission_overview::lines(m, width, state.pool_now_secs());
        let mut content = wrap(overview);
        let result_start = content.rows;
        if let Some(result) = &page.latest {
            if let Some(excerpt) = page.excerpt.as_ref().filter(|_| !reading.expanded.get()) {
                let label = if m.result_summary().is_some() {
                    "✦ Latest result"
                } else {
                    "Latest result · Excerpt"
                };
                content.append(wrap(heading(label, MUTED)));
                content.append(wrap(excerpt.lines().map(Line::raw).collect::<Vec<_>>()));
            } else {
                content.append(wrap(heading("Latest result", MUTED)));
                content.indexed(result.for_width(width), &rows.latest);
            }
            if page.excerpt.is_some() && state.detail_buttons() {
                // The disclosure remains reachable even at the end of a long log.
                let label = if reading.expanded.get() {
                    " x Collapse "
                } else {
                    " x Show result "
                };
                let target = WidgetId::MissionKey(crossterm::event::KeyCode::Char('x'));
                let rect = Rect::new(
                    inner.x,
                    inner.bottom(),
                    inner.width.min(label.len() as u16),
                    1,
                );
                let mut style = Style::new().fg(ACCENT);
                if state.hovered(&target) {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                frame.render_widget(Line::styled(label, style), rect);
                state.record(rect, target);
            }
        }
        let result_end = content.rows;
        let mut lines = vec![
            Line::from(""),
            Line::from(format!(
                "Project   {}  ·  {}",
                clean(&m.brief.project, false),
                clean(&m.host, false)
            )),
            Line::from(format!("Model preferences    {:?}", m.pass_work_class())),
        ];
        lines.extend(more);
        if let Some(pool) = &m.funding_pool {
            lines.push(Line::from(format!("Fuel pool    {}", clean(pool, false))));
        }
        if let Some(policy) = &m.brief.spare_capacity {
            lines.push(Line::from(format!(
                "Interactive reserve    {:.2} fuel",
                policy.interactive_reserve_microfuel as f64 / 1e6
            )));
        }
        for goal in &m.goals {
            lines.push(Line::from(format!(
                "[{}] {}",
                if goal.done { "x" } else { " " },
                clean(&goal.title, false)
            )));
        }
        content.append(wrap(lines));
        if !page.brief.text().is_empty() {
            content.append(wrap(heading("Instructions", MUTED)));
            content.indexed(page.brief.for_width(width), &rows.brief);
        }
        let history = &state.mission_history;
        let (passes, starts) = history.layout(width);
        let mut buttons = Vec::new();
        if let Some((label, key)) = history.footer() {
            history.top.set(content.rows + 1);
            if history.reveal.replace(false) {
                state.page_scroll.set(history.top.get());
            }
            content.append(wrap(heading("Pass history", ACCENT)));
            let mut button =
                |start: usize, label: &'static str, key: Option<crossterm::event::KeyCode>| {
                    use crossterm::event::KeyCode as Key;
                    let label = match key {
                        Some(Key::Char('[')) if !state.detail_shortcuts() => "Newer passes",
                        Some(Key::Char(']')) if !state.detail_shortcuts() => "Older passes",
                        Some(Key::Enter) if !state.detail_buttons() => "Read failed",
                        Some(Key::Enter) if !state.detail_shortcuts() => "Read failed · Retry",
                        _ => label,
                    };
                    let mut style = Style::new().fg(MUTED);
                    let target = key
                        .filter(|_| state.detail_buttons())
                        .map(WidgetId::MissionKey);
                    if let Some(target) = &target {
                        style = style.fg(ACCENT);
                        if state.hovered(target) {
                            style = style.add_modifier(Modifier::UNDERLINED);
                        }
                    }
                    let part = wrap(vec![Line::styled(label, style)]);
                    if let Some(target) = target {
                        buttons.push((start, start + part.rows, label, target));
                    }
                    part
                };
            if let Some((label, key)) = history.header() {
                content.append(button(content.rows, label, key));
            }
            if !history.is_empty() {
                content.indexed(passes, &starts);
            }
            content.append(button(content.rows, label, key));
        }
        draw_wrapped(frame, inner, state, content);
        for (start, end, label, target) in buttons {
            let y = start.saturating_sub(state.page_scroll.get());
            let end = end
                .saturating_sub(state.page_scroll.get())
                .min(usize::from(inner.height));
            if y < end {
                let width = inner.width.min(label.chars().count() as u16);
                state.record(
                    Rect::new(inner.x, inner.y + y as u16, width, (end - y) as u16),
                    target,
                );
            }
        }
        if page.excerpt.is_some() && !reading.expanded.get() && state.detail_buttons() {
            let offset = state.page_scroll.get();
            let y = result_start.saturating_sub(offset);
            let end = result_end
                .saturating_sub(offset)
                .min(usize::from(inner.height));
            if y < end {
                state.record(
                    Rect::new(inner.x, inner.y + y as u16, inner.width, (end - y) as u16),
                    WidgetId::MissionKey(crossterm::event::KeyCode::Char('x')),
                );
            }
        }
        return;
    }
    if state.missions.is_empty() {
        frame.render_widget(
            Paragraph::new(clean(
                state.mission_notice.as_deref().unwrap_or(
                    "No Missions on this host. Press n to start a setup interview with an agent.",
                ),
                false,
            ))
            .wrap(Wrap { trim: true })
            .block(block("Missions")),
            area,
        );
        return;
    }
    let border = block("Missions");
    let body = border.inner(area);
    let rows = state.missions.iter().map(|m| {
        let status = mission_status(m);
        // Reserve the selection marker and the status before fitting the title.
        let room = usize::from(body.width).saturating_sub(status.len() + 4);
        ListItem::new(format!("{}  {status}", card_preview(&m.brief.title, room))).style(
            Style::default().add_modifier(match &state.hover {
                Some(WidgetId::Mission(host, id, revision))
                    if host == &m.host && id == &m.id && *revision == m.revision =>
                {
                    Modifier::UNDERLINED
                }
                _ => Modifier::empty(),
            }),
        )
    });
    let mut selection =
        state
            .lists
            .missions
            .cursor(state.mission_selection, state.missions.len(), body);
    frame.render_stateful_widget(
        List::new(rows)
            .block(border)
            .highlight_symbol("› ")
            .highlight_style(Style::default().bg(color(surface::SELECTION)).fg(ACCENT)),
        area,
        &mut selection,
    );
    state.document(
        frame,
        Pane::Missions,
        body,
        selection.offset(),
        state.missions.len(),
    );
    for (y, mission) in state
        .missions
        .iter()
        .skip(selection.offset())
        .take(usize::from(body.height))
        .enumerate()
    {
        state.record(
            Rect::new(body.x, body.y + y as u16, body.width, 1),
            WidgetId::Mission(mission.host.clone(), mission.id.clone(), mission.revision),
        );
    }
}

/// Reading a long Forum index is separate from choosing a thread for Enter.
#[derive(Clone, Debug, Default)]
pub(crate) struct ForumIndexScroll {
    pub(crate) reading: std::cell::Cell<bool>,
    /// A positional fallback after refresh must be visible before Enter can open it.
    pub(crate) can_open: std::cell::Cell<bool>,
    /// Index after matching by identity, and the title row in the old viewport.
    pub(crate) restore: std::cell::Cell<Option<(usize, usize)>>,
    offset: std::cell::Cell<usize>,
    page_step: std::cell::Cell<usize>,
    layout: std::cell::RefCell<Option<ForumIndexLayout>>,
}

impl ForumIndexScroll {
    pub(crate) fn title_row(&self, index: usize) -> Option<usize> {
        if self.reading.get() {
            return None;
        }
        if let Some((pending, row)) = self.restore.get()
            && pending == index
        {
            return Some(row);
        }
        let cached = self.layout.borrow();
        let title = cached.as_ref()?.threads.get(index)?.start;
        title.checked_sub(self.offset.get())
    }

    /// A title must be in the last painted page. A buffered scroll or a
    /// replaced document retires this target until the next frame.
    pub(crate) fn visible_title(&self, view: crate::scroll::Viewport) -> Option<usize> {
        if self.offset.get() != view.first || view.area.is_empty() {
            return None;
        }
        let cached = self.layout.borrow();
        let threads = &cached.as_ref()?.threads;
        let first = threads.partition_point(|rows| rows.start < view.first);
        (threads.get(first)?.start < view.first + view.visible).then_some(first)
    }

    pub(crate) fn seek(&self, offset: usize) {
        self.restore.set(None);
        self.reading.set(true);
        self.offset.set(offset);
    }
    pub(crate) fn invalidate(&mut self) {
        *self.layout.get_mut() = None;
        self.page_step.set(0);
    }

    pub(crate) fn scrollable(&self) -> bool {
        self.page_step.get() > 0
    }

    pub(crate) fn handle(&mut self, key: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        let top = self.offset.get();
        let step = self.page_step.get();
        if step == 0 {
            return false;
        }
        let next = match key {
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            KeyCode::PageUp => top.saturating_sub(step),
            KeyCode::PageDown => top.saturating_add(step),
            KeyCode::Up | KeyCode::Char('k') if self.reading.get() => top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if self.reading.get() => top.saturating_add(1),
            _ => return false,
        };
        self.seek(next);
        true
    }
}

/// A refresh or a resize changes line breaks. Moving the selection only
/// needs the row offset of one thread and the visible slice of the document.
#[derive(Clone, Debug, Default)]
struct ForumIndexLayout {
    width: usize,
    text: crate::document::Document,
    starts: Vec<usize>,
    threads: Vec<std::ops::Range<usize>>,
}

impl ForumIndexLayout {
    fn line(&mut self, value: &str, style: Style) -> usize {
        if !self.text.text().is_empty() {
            self.text.push("\n", Style::default());
        }
        let start = self.text.text().len();
        self.text
            .push(&crate::forum_panel::clean(value, true), style);
        start
    }

    fn new(sections: &[vapor_proto::ViewSection], width: usize) -> Self {
        let mut layout = Self {
            width,
            ..Self::default()
        };
        let muted = Style::default().fg(MUTED);
        for section in sections.iter().filter(|s| !s.items.is_empty()) {
            let title = match (section.id.as_str(), section.title.as_str()) {
                ("kept_decisions", "Kept Decisions") => "Kept decisions",
                ("open_questions", "Open Questions") => "Open questions",
                ("fenced_tasks", "Active Fenced Claims") => "Active claims",
                (_, title) => title,
            };
            layout.line(title, Style::default().fg(ACCENT));
            for item in &section.items {
                let start = layout.line(&item.title, Style::default());
                if let Some(details) = item.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
                    if matches!(
                        section.id.as_str(),
                        "fenced_tasks" | "reported_claims" | "expired_claims"
                    ) && Line::from(details).width() > width
                    {
                        for part in details.split(" · ") {
                            layout.line(part, muted);
                        }
                    } else {
                        layout.line(details, muted);
                    }
                }
                if section.id == "threads" {
                    layout.threads.push(start..layout.text.text().len());
                }
            }
        }
        layout.starts = crate::document::row_starts(layout.text.text(), width);
        // Convert byte ranges to rows once. Reveal the title together
        // with its author whenever the pair fits in the viewport.
        for range in &mut layout.threads {
            range.start = layout.starts.partition_point(|start| *start < range.start);
            range.end = layout.starts.partition_point(|start| *start <= range.end);
        }
        layout
    }
}

fn forum(frame: &mut Frame, area: Rect, state: &TuiState) {
    let border = block("");
    let inner = border.inner(area);
    if let Some(view) = &state.forum_view {
        use crate::forum_thread::Role;
        let visible: Vec<_> = view
            .visible(inner.width, inner.height)
            .into_iter()
            .map(|(role, line)| match role {
                Role::Title => line.style(Style::default().fg(ACCENT)),
                Role::Author => line.style(Style::default().fg(MUTED)),
                Role::Body => line,
            })
            .collect();
        frame.render_widget(Paragraph::new(visible).block(border), area);
        state.document(frame, Pane::Thread, inner, view.offset.get(), view.rows());
        return;
    }
    let Some(ViewNode::SectionList { sections }) = state.forum_page() else {
        let message = state
            .status_message
            .as_deref()
            .unwrap_or("Forum is unavailable");
        frame.render_widget(
            Paragraph::new(crate::forum_panel::clean(message, true))
                .block(border)
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    };
    if !state.forum_has_items() {
        frame.render_widget(
            Paragraph::new("No threads yet\n\nAgents share questions, decisions, and updates here in the Field.")
                .block(border)
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let scroll = &state.forum_index;
    let width = usize::from(inner.width.max(1));
    let height = usize::from(inner.height);
    let mut cache = scroll.layout.borrow_mut();
    if cache.as_ref().is_none_or(|layout| layout.width != width) {
        *cache = Some(ForumIndexLayout::new(sections, width));
    }
    let layout = cache.as_ref().expect("Forum layout initialized");
    let count = layout.starts.len();
    if height > 0 && count > height {
        scroll.page_step.set(height.saturating_sub(1).max(1));
    } else {
        scroll.page_step.set(0);
        scroll.reading.set(false);
    }
    let mut top = scroll.offset.get().min(count.saturating_sub(height));
    let mut selected = None;
    if !scroll.reading.get()
        && height > 0
        && let Some(rows) = layout.threads.get(state.forum_selection)
    {
        if let Some((index, row)) = scroll.restore.take()
            && index == state.forum_selection
        {
            top = rows
                .start
                .saturating_sub(row)
                .min(count.saturating_sub(height));
        }
        top = top.clamp(rows.end.saturating_sub(height).min(rows.start), rows.start);
        selected = Some(rows.start - top);
        scroll.can_open.set(inner.width > 0);
    }
    scroll.offset.set(top);
    let mut hover = None;
    let start = layout.threads.partition_point(|rows| rows.end <= top);
    for (i, rows) in layout
        .threads
        .iter()
        .enumerate()
        .skip(start)
        .take_while(|(_, rows)| rows.start < top + height)
    {
        let Some(thread) = state.forum_threads().get(i) else {
            continue;
        };
        let target = WidgetId::Thread(thread.id.clone());
        if state.hovered(&target) {
            hover = Some(rows.clone());
        }
        let y = rows.start.saturating_sub(top);
        let end = (rows.end - top).min(height);
        state.record(
            Rect::new(inner.x, inner.y + y as u16, inner.width, (end - y) as u16),
            target,
        );
    }
    let visible = (top..count).take(height).map(|row| {
        let item = ListItem::new(layout.text.row(&layout.starts, row));
        if hover.as_ref().is_some_and(|range| range.contains(&row)) {
            item.style(Style::default().add_modifier(Modifier::UNDERLINED))
        } else {
            item
        }
    });
    frame.render_stateful_widget(
        List::new(visible)
            .block(border)
            .highlight_style(Style::default().bg(color(surface::SELECTION)).fg(ACCENT)),
        area,
        &mut ListState::default().with_selected(selected),
    );
    state.document(frame, Pane::Threads, inner, top, count);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_preview_keeps_whole_graphemes_and_marks_only_overflow() {
        for (text, room, expected) in [
            ("abc", 0, ""),
            ("a", 1, "a"),
            ("界", 1, "…"),
            ("a界", 3, "a界"),
            ("a界b", 3, "a…"),
            ("a界b", 2, "a…"),
            ("e\u{301}xy", 2, "e\u{301}…"),
            ("👩‍💻xy", 3, "👩‍💻…"),
            ("a\r\nb", 4, "a  b"),
            ("a\u{202e}bc", 3, "a …"),
        ] {
            assert_eq!(card_preview(text, room), expected, "{text:?} at {room}");
        }
    }

    #[test]
    fn session_preview_keeps_the_pending_highlight_on_visible_cells() {
        let mut state = TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        let text = "Read e\u{301}界 and continue";
        for phase in [0, 1, 15] {
            state.summary_phase = Some(phase);
            let line = style_summary(&state, card_preview(text, 9), true);
            assert_eq!(line.to_string(), "Read e\u{301}界…");
            assert_eq!(line.width(), 9);
            assert_eq!(line.spans[1].style.fg, Some(ACCENT));
            assert_eq!(line.spans[1].content.contains('…'), phase == 1);
        }
    }
}
