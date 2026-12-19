// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ratatui layout and Kitty Graphics Protocol overlay renderer for Vapor.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table, TableState},
};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{AccountReadiness, AccountRecord, BasisPoints, ModelTier, ProviderKind};

use crate::{
    app::{ActivePane, TuiState, observed_usage},
    graphics::{
        GraphicsMode, KittyImage, Overlay, render_capacity_gauge_pixmap, usage_gradient_rgb,
    },
    pointer::KeyboardOwner,
};

use vapor_proto::surface;

pub(crate) const fn color(token: surface::Swatch) -> Color {
    let [r, g, b] = token.rgb;
    Color::Rgb(r, g, b)
}

/// A displayed date must be exact. Timestamp clamps clocks outside its range.
pub fn utc(seconds: u64) -> Option<String> {
    let stamp = vapor_events::Timestamp::from_secs(seconds);
    if stamp.millis() / 1_000 != seconds {
        return None;
    }
    let time = stamp.to_string();
    Some(format!("{} {}", &time[..10], &time[11..19]))
}

const BG_SURFACE: Color = color(surface::FOOTER);
const BG_PANEL: Color = color(surface::PANEL);
const BG_SELECTED: Color = color(surface::SELECTION);
const BORDER_DIM: Color = color(surface::HAIRLINE);
const ACCENT: Color = color(surface::ACCENT);
const READY: Color = color(surface::OK);
const WARN: Color = color(surface::WARN);
const LIMITED: Color = color(surface::ERROR);
const TEXT_PRIMARY: Color = color(surface::PAPER);
const TEXT_MUTED: Color = color(surface::MUTED);
const PILL_CLAUDE: Color = color(surface::CLAUDE);
const PILL_CODEX: Color = color(surface::CODEX);
const PILL_AGY: Color = color(surface::ANTIGRAVITY);

const KITTY_GAUGE_COLS: u16 = 20;
const MIN_GAUGE_WIDTH: u16 = 58;

const PAGE_LINK_LABEL: &str = "Open in Vapor";

fn workspace_web_surface(node: &vapor_proto::ViewNode) -> bool {
    use vapor_proto::ViewNode;
    match node {
        ViewNode::IsolatedWebSurface { .. } => true,
        ViewNode::Stack { children, .. } => children.iter().any(workspace_web_surface),
        ViewNode::IconTile {
            child: Some(child), ..
        } => workspace_web_surface(child),
        _ => false,
    }
}

/// Coordinates refer to exactly the visible label painted by the footer.
pub(crate) fn page_hyperlink(state: &TuiState, area: Rect) -> Option<(u16, u16, &str)> {
    if state.guide.is_some() || state.workflows.is_some() || state.apps.is_some() {
        return None;
    }
    if state.workspace != WorkspaceTab::Plugins
        || !state.terminal_links
        || state.status_message.is_some()
        || state.editor != InputMode::Normal
        || area.width < PAGE_LINK_LABEL.len() as u16
        || area.height < 11
    {
        return None;
    }
    let (_, node) = state.workspace_page.as_ref()?;
    if !workspace_web_surface(node) {
        return None;
    }
    let uri = state.page_link.as_deref()?;
    Some((area.x, area.bottom() - 1 - tab_rows(state, area), uri))
}

pub(crate) fn page_link_label() -> &'static str {
    PAGE_LINK_LABEL
}

fn tab_width(state: &TuiState) -> usize {
    WorkspaceTab::ALL
        .iter()
        .map(|tab| tab.label().len() + 3)
        .sum::<usize>()
        + "q Quit".len()
        + usize::from(state.apps_directory.is_some()) * "6 Apps ".len()
}

fn tab_rows(state: &TuiState, area: Rect) -> u16 {
    if area.height >= 12 && wrap_composer_controls(state, area.width) {
        return 2;
    }
    // Two labeled rows fit from 27 columns. Leave six body rows on short terminals.
    1 + u16::from(
        state.editor == InputMode::Normal
            && area.height >= 13
            && (27..tab_width(state)).contains(&usize::from(area.width)),
    )
}

pub(crate) fn workspace_areas(state: &TuiState, area: Rect) -> [Rect; 3] {
    let extra = u16::from(
        state.keep_awake.is_some() && state.editor == InputMode::Normal && area.height >= 12,
    );
    // The reply footer replaces all workspace tabs with one row of commands.
    let footer = if state.workspace == WorkspaceTab::Sessions && state.replying() {
        1
    } else {
        1 + tab_rows(state, area) + extra
    };
    Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Length(footer),
    ])
    .areas(area)
}

/// Renders a complete Ratatui frame for the current [`TuiState`].
pub fn draw_frame(frame: &mut Frame, state: &TuiState) {
    draw_surface(frame, state);
    finish_frame(frame, state.no_color);
}

// spec[impl ui.focus.navigation]
// Resolve the palette once on the finished viewport, including modal screens.
// Ratatui then diffs the attributes actually sent to the terminal, so a moved
// selection or a retired OSC 8 link repaints correctly without color support.
pub(crate) fn finish_frame(frame: &mut Frame, no_color: bool) {
    if !no_color {
        return;
    }
    for cell in &mut frame.buffer_mut().content {
        if matches!(cell.bg, BG_SELECTED | ACCENT | WARN) {
            cell.modifier.insert(Modifier::REVERSED);
        }
        match cell.fg {
            ACCENT if cell.modifier.contains(Modifier::BOLD) => {
                cell.modifier.insert(Modifier::UNDERLINED);
            }
            ACCENT | LIMITED | WARN => cell.modifier.insert(Modifier::BOLD),
            BORDER_DIM | Color::DarkGray => cell.modifier.insert(Modifier::DIM),
            _ => {}
        }
        cell.fg = Color::Reset;
        cell.bg = Color::Reset;
    }
}

fn draw_surface(frame: &mut Frame, state: &TuiState) {
    state.canvas.borrow_mut().clear_placement();
    let keyboard = state.keyboard_owner();
    {
        let mut ctx = state.frame.borrow_mut();
        ctx.clear();
        ctx.keyboard = Some(keyboard);
    }
    state.returning_to_prompt.set(false);
    state.returning_from_guide.set(false);
    state.reset_kept_key();
    if let Some(review) = &state.kept.review {
        review.draw(frame, state);
        return;
    }
    if let Some(guide) = &state.guide {
        guide.draw(frame, state);
        return;
    }
    if let Some(review) = state.mission_review.as_deref().filter(|r| r.open) {
        review.draw(frame, state);
        return;
    }
    if let Some(reader) = &state.chapters {
        reader.draw(frame, state);
        return;
    }
    if let Some(page) = &state.apps {
        page.draw(frame, state);
        return;
    }
    if let Some(open) = &state.workflows {
        open.draw(frame);
        return;
    }
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(BG_SURFACE)),
        area,
    );
    if state.draw_browser(frame) || state.draw_full_forum(frame) {
        return;
    }

    let root = workspace_areas(state, area);
    draw_header(frame, root[0], state, keyboard, root[2].is_empty());
    let mut can_reset = false;
    if state.workspace == WorkspaceTab::Pool {
        let ranked = state.ranked_accounts();
        can_reset = state.active_pane == ActivePane::Pool
            && ranked
                .get(state.selected_account)
                .is_some_and(|row| state.can_reset(row));
        draw_main_split(frame, root[1], state, &ranked);
    } else {
        crate::workspace::draw(frame, root[1], state);
    }
    draw_footer(frame, root[2], state, can_reset);
}

/// Return the placements for diagnostics and the headless rendering tests.
pub fn render_kitty_overlay(state: &TuiState, area: Rect) -> Option<String> {
    let commands = kitty_overlay(state, area).changes(&Overlay::default());
    (!commands.is_empty()).then_some(commands)
}

pub(crate) fn kitty_overlay(state: &TuiState, area: Rect) -> Overlay {
    let mut out = Overlay::for_viewport(area);
    if state.graphics_mode != GraphicsMode::KittyGraphics
        || state.guide.is_some()
        || state.editor != InputMode::Normal
        || state.reviewing_mission()
        || state.workflows.is_some()
        || state.apps.is_some()
        || area.height < 6
    {
        return out;
    }
    if state.browser_expanded() {
        state.browser_overlay(&mut out);
        return out;
    }
    if state.reading_full_forum() {
        state.forum_image_overlay(&mut out);
        return out;
    }
    if state.chapters.is_some() {
        state.attachment_overlay(&mut out);
        return out;
    }
    if state.workspace == WorkspaceTab::Pool {
        if area.width >= MIN_GAUGE_WIDTH {
            pool_gauge(state, area, &mut out);
        }
    } else {
        state.attachment_overlay(&mut out);
        state.file_overlay(&mut out);
        state.canvas.borrow().overlay(&mut out);
        let ctx = state.frame.borrow();
        for (area, sha) in &ctx.session_icons {
            if let Some(image) = state.icons.get(sha) {
                out.place(image, *area);
            }
        }
    }
    crate::provider_marks::append(&mut out, &state.frame.borrow().provider_marks);
    out
}

fn pool_gauge(state: &TuiState, area: Rect, out: &mut Overlay) {
    let (_, Some(available)) = readiness(&state.snapshot.accounts) else {
        return;
    };
    let mut cache = state.gauge.borrow_mut();
    if cache
        .as_ref()
        .is_none_or(|(previous, _)| *previous != available)
    {
        let Some(gauge) = render_capacity_gauge_pixmap(220, 22, available, surface::ACCENT.rgb)
            .and_then(|pixmap| KittyImage::new(1, &pixmap))
        else {
            return;
        };
        *cache = Some((available, gauge));
    }
    if let Some((_, gauge)) = &*cache {
        let x = area.right().saturating_sub(KITTY_GAUGE_COLS + 2);
        out.place(gauge, Rect::new(x, area.y + 1, KITTY_GAUGE_COLS, 1));
    }
}

// spec[impl ui.action.gesture]
fn session_shortcuts(frame: &mut Frame, area: Rect, state: &TuiState, keyboard: KeyboardOwner) {
    use crate::pointer::WidgetId;
    if state.editor != InputMode::Normal || state.work_count() == 0 || area.height < 3 {
        return;
    }
    let row = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 1);
    let prompt = state.prompt_shortcut();
    let (prompt, rex, search) = match keyboard {
        KeyboardOwner::Workspace => (prompt, "o Open in Rex", "/ search"),
        KeyboardOwner::Panel => {
            // Clicking an action releases the panel. A keyboard shortcut at
            // this point would instead belong to the app above the session.
            (
                prompt.trim_start_matches("n "),
                "Open in Rex",
                "Find sessions",
            )
        }
        _ => return,
    };
    let mut actions = vec![prompt];
    if state.rex_target().is_some() {
        actions.push(rex);
    }
    actions.push(search);
    if state.can_manage_sessions() && matches!(keyboard, KeyboardOwner::Workspace) {
        actions.push(state.archive_shortcut());
    }
    let lines = shortcut_rows_with_targets(row.width, 1, &actions, |index, hit| {
        let target = match actions[index] {
            label if label == prompt => WidgetId::NewPrompt,
            label if label == rex => WidgetId::RexPane,
            label if label == state.archive_shortcut() => WidgetId::Archive,
            _ => WidgetId::Search,
        };
        state.record(Rect::new(row.x + hit.x, row.y, hit.width, 1), target);
    });
    frame.render_widget(Paragraph::new(lines), row);
}

fn draw_header(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    keyboard: KeyboardOwner,
    no_footer: bool,
) {
    if state.workspace != WorkspaceTab::Pool {
        let combined = state.workspace == WorkspaceTab::Sessions && state.has_work_missions();
        let mut text = format!(
            " VAPOR   {}",
            if state.workspace == WorkspaceTab::Sessions && state.showing_archive() {
                "Archive"
            } else if combined && area.width >= 44 {
                "Sessions and Missions"
            } else {
                state.workspace.label()
            }
        );
        // A short screen can lose both the second header row and the footer.
        let back = match (keyboard, state.workspace) {
            (KeyboardOwner::Panel, WorkspaceTab::Sessions) => Some("v Session"),
            (KeyboardOwner::Panel, WorkspaceTab::Missions) => Some("v Mission"),
            _ => None,
        }
        .filter(|_| state.editor == InputMode::Normal && area.height >= 2);
        let guide = back.is_some() && no_footer && state.can_show_keys();
        let reserve = back.map_or(0, |label| label.len() + 2) + if guide { 8 } else { 0 };
        if guide && text.len() + reserve > usize::from(area.width) {
            text = format!(" {}", state.workspace.label());
        }
        if state.workspace == WorkspaceTab::Forum {
            text.push_str(" · ");
            if state.forum_project().is_empty() {
                text.push_str("All projects");
            } else {
                text.push_str(&crate::forum_panel::clean(state.forum_project(), false));
            }
        }
        if state.workspace == WorkspaceTab::Sessions && (!state.tasks.is_empty() || combined) {
            let total = state.session_count()
                + if combined {
                    state.missions.len() + state.work.kept.as_ref().map_or(0, |p| p.missions.len())
                } else {
                    0
                };
            let count = if state.sessions.query.is_empty() {
                format!(" ({total})")
            } else {
                format!(" ({} of {total})", state.work_count())
            };
            if text.len() + count.len() + reserve <= usize::from(area.width) {
                text.push_str(&count);
            }
        }
        let title = Line::from(text);
        let used = title.width();
        frame.render_widget(
            Paragraph::new(title)
                .style(Style::default().fg(TEXT_PRIMARY).bg(BG_PANEL))
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(ACCENT)),
                ),
            area,
        );
        if let Some(label) = back
            && used + label.len() + 2 <= usize::from(area.width)
        {
            let width = label.len() as u16;
            let hit = Rect::new(area.right() - width - 1, area.y, width, 1);
            state.record(hit, crate::pointer::WidgetId::FocusDetail);
            frame.render_widget(shortcuts(width, &[label]), hit);
            if guide && used + reserve <= usize::from(area.width) {
                state.panel_keys_trigger(frame, Rect::new(area.x, area.y, hit.x - area.x, 1));
            }
        }
        if state.workspace == WorkspaceTab::Sessions {
            session_shortcuts(frame, area, state, keyboard);
        }
        state.draw_keys_trigger(frame, area, used);
        return;
    }
    let total_accounts = state.snapshot.accounts.len();
    let (ready_accounts, ready_bps) = readiness(&state.snapshot.accounts);
    let active_sessions = state.snapshot.leases.len();
    let session_label = match (active_sessions, area.width) {
        (_, 0..=32) => format!("{active_sessions} live"),
        (1, _) => "1 session".into(),
        _ => format!("{active_sessions} sessions"),
    };

    let gfx_style = match state.graphics_mode {
        GraphicsMode::KittyGraphics => Style::default()
            .fg(BG_SURFACE)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD),
        GraphicsMode::UnicodeTruecolor => Style::default()
            .fg(TEXT_PRIMARY)
            .bg(BORDER_DIM)
            .add_modifier(Modifier::BOLD),
    };

    let mut spans = vec![
        Span::styled(
            " VAPOR ",
            Style::default()
                .fg(BG_SURFACE)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("{ready_accounts}/{total_accounts} ready"),
            Style::default().fg(if ready_accounts > 0 { READY } else { WARN }),
        ),
        Span::styled(" · ", Style::default().fg(TEXT_MUTED)),
        Span::styled(session_label, Style::default().fg(ACCENT)),
    ];

    // Reserve space for the Kitty image. Ancillary diagnostics must fit as a group.
    let limit = usize::from(area.width.saturating_sub(2));
    let available = if state.graphics_mode == GraphicsMode::KittyGraphics
        && area.width >= MIN_GAUGE_WIDTH
        && ready_bps.is_some()
    {
        limit.saturating_sub(usize::from(KITTY_GAUGE_COLS) + 1)
    } else {
        limit
    };
    let context = [
        Span::styled(" · ", Style::new().fg(TEXT_MUTED)),
        Span::styled(&state.rex_summary, Style::default().fg(TEXT_PRIMARY)),
        Span::styled(" · ", Style::default().fg(TEXT_MUTED)),
        Span::styled(
            format!(" {} ", state.daemon_label),
            Style::default().fg(READY).bg(BG_SELECTED),
        ),
        Span::raw(" "),
        Span::styled(format!(" {} ", state.graphics_mode.badge()), gfx_style),
    ];
    let occupied = |items: &[Span<'_>]| items.iter().map(Span::width).sum::<usize>();
    if state.graphics_mode == GraphicsMode::UnicodeTruecolor
        && let Some(available_bps) = ready_bps
    {
        let gauge = Span::styled(
            format!("  {}", unicode_bar(available_bps, 8)),
            Style::default().fg(bps_color(10_000 - available_bps)),
        );
        if occupied(&spans) + gauge.width() <= available {
            spans.insert(3, gauge);
        }
    }
    if area.width >= 76 && occupied(&spans) + occupied(&context) <= available {
        spans.extend(context);
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(BG_PANEL));

    let header = Paragraph::new(Line::from(spans)).block(block);
    frame.render_widget(header, area);
    state.draw_keys_trigger(frame, area, 1);
}

fn draw_main_split(frame: &mut Frame, area: Rect, state: &TuiState, ranked: &[&AccountRecord]) {
    let side_by_side = area.width >= 155;
    state.frame.borrow_mut().side_by_side = side_by_side;
    let chunks = if side_by_side {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(
                    (ranked.len().min(usize::from(u16::MAX - 3)) as u16 + 3)
                        .max(6)
                        .min(area.height.saturating_sub(4).max(area.height / 2)),
                ),
                Constraint::Fill(1),
            ])
            .split(area)
    };

    state.record(chunks[0], crate::pointer::WidgetId::Pool(ActivePane::Pool));
    state.record(
        chunks[1],
        crate::pointer::WidgetId::Pool(ActivePane::Sessions),
    );
    draw_pool_table(frame, chunks[0], state, ranked);
    draw_sessions_table(frame, chunks[1], state);
}

// A full session row needs 15 cells for the harness, 44 for the other
// columns, five gaps, and two borders. In the side panel use horizontal
// dividers so a sign-out can never squeeze a name or move either meter.
const WIDE_POOL: u16 = 66;

fn pool_block(title: &'static str, is_active: bool, width: u16) -> Block<'static> {
    let border_color = if is_active { ACCENT } else { BORDER_DIM };

    Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(if is_active { ACCENT } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ))
        .title_style(Style::new().fg(if is_active { ACCENT } else { TEXT_MUTED }))
        .borders(if width < WIDE_POOL {
            Borders::TOP | Borders::BOTTOM
        } else {
            Borders::ALL
        })
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(BG_PANEL))
}

fn draw_pool_table(frame: &mut Frame, area: Rect, state: &TuiState, ranked: &[&AccountRecord]) {
    let is_active = state.active_pane == ActivePane::Pool;
    let block = pool_block(" Harnesses · quota left ", is_active, area.width);

    if ranked.is_empty() {
        let empty = Paragraph::new(vec![
            Line::styled("No harnesses in the pool.", Style::new().fg(TEXT_PRIMARY)),
            Line::styled("Run in another terminal", Style::new().fg(TEXT_MUTED)),
            Line::styled("vapor harness import", Style::new().fg(ACCENT)),
        ])
        .alignment(Alignment::Center)
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let selected = ranked[state.selected_account.min(ranked.len() - 1)];
    // Keep a two-cell icon even where the provider name moves to the selected row.
    // Provider, harness, readiness, and two gaps take 14 + 15 + 10 + 2.
    let named = area.width >= 41;
    let full = area.width >= 88;
    let meters = area.width >= 52;
    let reset = area.width >= 58;
    let mut note = String::new();
    if !named {
        note.push_str(provider(selected.provider).1);
    }
    if !meters {
        let [short, week] = meter_values(selected, state.pool_now_secs()).map(compact_quota);
        if !note.is_empty() {
            note.push(' ');
        }
        // Preserve both complete readings, including the maximum "100%".
        let width = usize::from(area.width);
        let total = note.len() + short.chars().count() + week.chars().count() + 7;
        if total > width + 2 {
            note.clear();
        }
        if total > width && !note.is_empty() {
            note.push_str(&format!("5h{short} 7d{week}"));
        } else {
            note.push_str(&format!("5h {short} 7d {week}"));
        }
    }
    if !reset && meters && is_active && state.can_reset(selected) {
        if !note.is_empty() {
            note.push_str(" · ");
        }
        note.push_str("RESET");
    }
    if note.is_empty() && selected.facets.contains_key("vapor-trail-runway") {
        note = format!("Trail · {}", account_runway(selected));
    }
    let block = if note.is_empty() {
        block
    } else if note.chars().count() + 2 > usize::from(area.width) {
        block.title_bottom(note)
    } else {
        block.title_bottom(format!(" {note} "))
    };
    let mut fields = Vec::with_capacity(8);
    fields.extend([
        (
            if named { "Provider" } else { "" },
            Constraint::Length(if named { 14 } else { 2 }),
        ),
        ("Harness", Constraint::Min(10)),
        ("Readiness", Constraint::Length(10)),
    ]);
    if meters {
        let size = Constraint::Length(if full { 14 } else { 4 });
        fields.extend([
            (if full { "5h left" } else { "5h" }, size),
            (if full { "7d left" } else { "7d" }, size),
        ]);
    }
    if full {
        fields.push(("Sess", Constraint::Length(6)));
    }
    if reset {
        fields.push(("Reset", Constraint::Length(5)));
    }
    let header = table_header(fields.iter().map(|(name, _)| *name));
    let widths = fields.iter().map(|(_, width)| *width);
    let mut names = std::collections::BTreeSet::new();
    let mut repeated = std::collections::BTreeSet::new();
    for email in ranked.iter().filter_map(|row| row.login_email()) {
        if !names.insert(email) {
            repeated.insert(email);
        }
    }
    let rows = ranked.iter().map(|acc| {
        let mut row = Vec::with_capacity(fields.len());
        row.push(provider_cell(acc.provider, named));
        let name = acc.display_name();
        let display = if repeated.contains(name) {
            let id = acc
                .id
                .0
                .split_once(':')
                .map_or(acc.id.0.as_str(), |(_, id)| id);
            crate::forum_panel::clean(&format!("{id} · {name}"), false)
        } else {
            crate::forum_panel::clean(name, false)
        };
        row.push(Cell::from(display).style(Style::new().fg(TEXT_PRIMARY)));
        row.push(readiness_badge_cell(&acc.readiness));
        if meters {
            for used in meter_values(acc, state.pool_now_secs()) {
                row.push(quota_cell(used, full));
            }
        }
        if full {
            let sessions = if acc.active_frontier_sessions > 0 {
                format!("{}({}F)", acc.active_sessions, acc.active_frontier_sessions)
            } else {
                acc.active_sessions.to_string()
            };
            row.push(
                Cell::from(sessions).style(Style::new().fg(if acc.active_sessions > 0 {
                    ACCENT
                } else {
                    TEXT_MUTED
                })),
            );
        }
        if reset {
            row.push(if state.can_reset(acc) {
                Cell::from("RESET").style(
                    Style::new()
                        .fg(BG_SURFACE)
                        .bg(WARN)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Cell::from("·").style(Style::new().fg(TEXT_MUTED))
            });
        }
        Row::new(row)
    });

    let inner = block.inner(area);
    frame.render_widget(block, area);
    pool_table(
        frame,
        inner,
        state,
        ActivePane::Pool,
        ranked.len(),
        |i| ranked[i].provider,
        Table::new(rows, widths).header(header),
    );
}

/// A wall-clock estimate at the last observation, scoped to a single measured meter.
pub fn account_runway(account: &AccountRecord) -> String {
    let Some(row) = account.facets.get("vapor-trail-runway") else {
        return "runway unknown".into();
    };
    let bucket = match row["bucket"].as_str() {
        Some("primary") => "primary meter",
        Some("weekly") => "weekly meter",
        _ => return "runway unknown".into(),
    };
    if row["reset_first"] == true {
        return format!("{bucket} resets before projected exhaustion");
    }
    match (row["hours"][0].as_f64(), row["hours"][1].as_f64()) {
        (Some(low), Some(high)) => format!("{bucket} · {low:.1}–{high:.1}h at recent pace"),
        _ => "runway unknown".into(),
    }
}

fn table_header(labels: impl IntoIterator<Item = &'static str>) -> Row<'static> {
    Row::new(labels).style(Style::new().fg(TEXT_MUTED).add_modifier(Modifier::BOLD))
}

// RunnerConfig generates vapor-<pid>-<start>. In an eight-cell column
// its common prefix hides all but two digits. Keep custom IDs intact.
fn pool_session_label(id: &str) -> &str {
    if let Some((pid, start)) = id.strip_prefix("vapor-").and_then(|s| s.split_once('-'))
        && [pid, start]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        pid
    } else {
        id
    }
}

fn draw_sessions_table(frame: &mut Frame, area: Rect, state: &TuiState) {
    let is_active = state.active_pane == ActivePane::Sessions;
    let mut block = pool_block(" Active sessions ", is_active, area.width);
    let leases = &state.snapshot.leases;

    if leases.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "No active sessions.",
            Style::default().fg(TEXT_MUTED),
        )))
        .alignment(Alignment::Center)
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let compact = area.width < WIDE_POOL;
    let named = area.width >= 46;
    // Two icon cells, eight for the session, fifteen for the harness,
    // six for age, and three gaps. Below that, follow the highlighted row.
    let show_age = area.width >= 34;
    // Renewals extend the lease without an event. Its start stays the same,
    // so show time on this harness instead of predicting when work will end.
    let age = |lease: &vapor_proto::Lease| {
        let text = match state.pool_now_secs().checked_sub(lease.acquired_at_secs) {
            Some(seconds)
                if lease.acquired_at_secs != 0
                    && lease.expires_at_secs > state.snapshot.generated_at_secs =>
            {
                format_age(seconds)
            }
            _ => "n/a".into(),
        };
        Span::styled(text, Style::new().fg(TEXT_MUTED))
    };
    let selected = &leases[state.selected_session.min(leases.len() - 1)];
    if !show_age {
        block = block
            .title_top(Line::from(vec![" Age ".into(), age(selected), " ".into()]).right_aligned());
    }
    let id = &selected.session_id.0;
    if id.len() > 8 {
        block = block.title_bottom(format!(" {} ", crate::forum_panel::clean(id, false)));
    }
    let columns: &[(&str, Constraint)] = if !named {
        &[
            ("", Constraint::Length(2)),
            ("Session", Constraint::Length(8)),
            ("Harness", Constraint::Min(9)),
            ("Age", Constraint::Length(6)),
        ]
    } else if compact {
        &[
            ("Provider", Constraint::Length(14)),
            ("Session", Constraint::Min(8)),
            // Leave space for provider, session, age, and three gaps.
            ("Harness", Constraint::Length((area.width - 31).min(16))),
            ("Age", Constraint::Length(6)),
        ]
    } else {
        &[
            ("Provider", Constraint::Length(14)),
            ("Session", Constraint::Min(8)),
            ("Host", Constraint::Length(8)),
            ("Harness", Constraint::Min(15)),
            ("Tier", Constraint::Length(8)),
            ("Age", Constraint::Length(6)),
        ]
    };
    let columns = if show_age { columns } else { &columns[..3] };
    let header = table_header(columns.iter().map(|&(label, _)| label));
    let widths = columns.iter().map(|&(_, width)| width);
    let rows = leases.iter().map(|lease| {
        let label = |id: &str, tone| {
            Cell::from(crate::forum_panel::clean(id, false)).style(Style::new().fg(tone))
        };
        let mut fields = Vec::with_capacity(columns.len());
        fields.push(provider_cell(lease.provider, named));
        fields.push(label(pool_session_label(&lease.session_id.0), TEXT_PRIMARY));
        if !compact {
            fields.push(label(&lease.host_id.0, TEXT_MUTED));
        }
        fields.push(label(&lease.account_id.0, TEXT_PRIMARY));
        if !compact {
            let tier = match lease.tier {
                ModelTier::Frontier => "Frontier",
                ModelTier::Standard => "Standard",
                ModelTier::Hydrogen => "Hydrogen",
            };
            fields.push(Cell::from(tier).style(Style::new().fg(ACCENT)));
        }
        if show_age {
            fields.push(Cell::from(age(lease)));
        }
        Row::new(fields)
    });

    let inner = block.inner(area);
    frame.render_widget(block, area);
    pool_table(
        frame,
        inner,
        state,
        ActivePane::Sessions,
        leases.len(),
        |i| leases[i].provider,
        Table::new(rows, widths).header(header),
    );
}

// spec[impl ui.action.gesture]
fn pool_table(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    pane: ActivePane,
    count: usize,
    provider_at: impl Fn(usize) -> ProviderKind,
    table: Table,
) {
    let selected = match pane {
        ActivePane::Pool => state.selected_account,
        ActivePane::Sessions => state.selected_session,
    };
    let mut style = Style::new().bg(BG_SELECTED);
    if state.active_pane == pane {
        style = style.add_modifier(Modifier::BOLD);
    }
    let body = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    let offset = state
        .lists
        .pool(pane)
        .reveal(selected, count, usize::from(body.height));
    let mut cursor = TableState::default()
        .with_offset(offset)
        .with_selected(selected.min(count - 1));
    frame.render_stateful_widget(table.row_highlight_style(style), area, &mut cursor);
    state.document(
        frame,
        crate::scroll::Pane::Pool(pane),
        body,
        cursor.offset(),
        count,
    );
    for (i, index) in (cursor.offset()..count)
        .take(usize::from(area.height.saturating_sub(1)))
        .enumerate()
    {
        let row = Rect::new(area.x, area.y + 1 + i as u16, area.width, 1);
        state.record(row, crate::pointer::WidgetId::PoolRow(pane, index));
        // Both tables lead with the provider. Use the actual scroll offset,
        // including selection changes, when positioning its image.
        if state.graphics_mode == GraphicsMode::KittyGraphics && row.width >= 2 {
            state
                .frame
                .borrow_mut()
                .provider_marks
                .push(crate::provider_marks::Mark {
                    x: row.x,
                    y: row.y,
                    provider: provider_at(index),
                    selected: cursor.selected() == Some(index),
                });
        }
    }
}

const MANUAL_MISSION: &str = "Ctrl+N Mission";
const KEPT_MISSION: &str = "F8 Kept Mission";
const REVIEW_KEPT: &str = "F8 Review send";
const KEEP_SESSION: &str = "F8 Keep Mission";

pub(crate) const SEPARATOR: &str = " · ";

fn composer_controls(state: &TuiState) -> &'static [&'static str] {
    match state.voice.phase {
        crate::voice::VoicePhase::Finishing => &[],
        crate::voice::VoicePhase::Arming => &["F2 cancel"],
        crate::voice::VoicePhase::Listening
            if state.sending() || state.needs_dispatch_review() || state.unresolved_prompt() =>
        {
            &["Esc pause"]
        }
        _ if state.needs_dispatch_review() => &["Ctrl+R retry", "Esc close", "Ctrl+G edit"],
        crate::voice::VoicePhase::Listening => &["Esc pause", "Enter send"],
        _ if state.sending() || state.withdrawn_prompt() => &["Esc close", "Ctrl+G edit"],
        _ if state.draft.trim().is_empty() && state.voice.host.is_ok() => {
            &["F2 dictate", "Esc close", "Ctrl+G edit"]
        }
        _ if state.draft.trim().is_empty() => &["Esc close", "Ctrl+G edit"],
        _ if state.show_kept_key() => {
            if state.unresolved_prompt() {
                &[REVIEW_KEPT, "Esc close"]
            } else if state.voice.host.is_err() {
                &[
                    "Enter send",
                    MANUAL_MISSION,
                    "Esc close",
                    KEPT_MISSION,
                    "Ctrl+G edit",
                ]
            } else {
                &[
                    "Enter send",
                    MANUAL_MISSION,
                    "Esc close",
                    KEPT_MISSION,
                    "F2 dictate",
                    "Ctrl+G edit",
                ]
            }
        }
        _ if state.manual_missions && state.voice.host.is_err() => {
            &["Enter send", MANUAL_MISSION, "Esc close", "Ctrl+G edit"]
        }
        _ if state.manual_missions => &[
            "Enter send",
            MANUAL_MISSION,
            "Esc close",
            "F2 dictate",
            "Ctrl+G edit",
        ],
        _ if state.voice.host.is_err() => &["Enter send", "Esc close", "Ctrl+G edit"],
        _ => &["Enter send", "Esc close", "F2 dictate", "Ctrl+G edit"],
    }
}

// The status line takes one of the two rows normally available for these keys.
fn wrap_composer_controls(state: &TuiState, width: u16) -> bool {
    use unicode_width::UnicodeWidthStr;

    if state.editor != InputMode::Composer
        || !state.manual_missions
        || state.status_message.is_none()
    {
        return false;
    }
    let controls = composer_controls(state);
    let [send, MANUAL_MISSION, close, ..] = controls else {
        return false;
    };
    let extra = if controls.contains(&KEPT_MISSION) {
        KEPT_MISSION.width() + SEPARATOR.width()
    } else {
        0
    };
    send.width() + MANUAL_MISSION.width() + close.width() + 2 * SEPARATOR.width() + extra
        > usize::from(width)
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &TuiState, can_reset: bool) {
    if state.editing_mission() {
        return;
    }
    if state.replying() {
        let actions: &[&str] = if area.width < 37 && state.can_offer_mission_edit() {
            &["Ctrl+E edit", "Ctrl+Z undo"]
        } else if let Some(delivery) = state.delivery_actions() {
            delivery
        } else if state.has_reply_tab() {
            &["Esc keep draft", "Tab grid", "Ctrl+Z undo", "Ctrl+Y redo"]
        } else {
            &["Esc keep draft", "Ctrl+Z undo", "Ctrl+Y redo"]
        };
        frame.render_widget(shortcuts(area.width, actions), area);
        return;
    }
    if state.choosing_app() {
        frame.render_widget(
            Paragraph::new(shortcut_rows_with_targets(
                area.width,
                area.height,
                state.picker_shortcuts(),
                |_, _| {},
            )),
            area,
        );
        return;
    }
    if state.panel_focused() {
        if let Some(actions) = state
            .tab_shortcuts()
            .or_else(|| state.temporary_reader_shortcuts())
            .or_else(|| state.reader_edit_shortcuts())
        {
            frame.render_widget(shortcuts(area.width, actions), area);
            return;
        }
        let area = state.panel_keys_trigger(frame, area);
        let compact = area.width < 29;
        let switch = if compact { "←→" } else { "←→ tab" };
        let tab = state.panel_tab();
        let pin = if state.viewing_note_library() {
            "Read only"
        } else if tab.is_some_and(|tab| tab.pinned) {
            "p unpin"
        } else {
            "p pin"
        };
        let actions: &[&str] = if state.can_expand_browser() {
            &[
                "e expand",
                "Esc back",
                switch,
                pin,
                "[] move",
                "Del close",
                "F2 rename",
                "Space collapse",
                "- = resize",
            ]
        } else if tab.is_some_and(|tab| tab.app == vapor_proto::panel::App::Browser) {
            // Inspect a pinned tab only on an explicit key press.
            &[
                "Esc back",
                switch,
                pin,
                "[] move",
                "Del close",
                "F2 rename",
                "Space collapse",
                "- = resize",
            ]
        } else {
            &[
                "Esc back",
                switch,
                if compact { "↑↓" } else { "↑↓ select" },
                "Enter open",
                pin,
                "[] move",
                "Del close",
                "- = resize",
            ]
        };
        frame.render_widget(shortcuts(area.width, actions), area);
        return;
    }
    let tab_height = tab_rows(state, frame.area());
    let area = if area.height == 2 + tab_height
        && let Some(status) = state.keep_awake
    {
        let [switch, footer] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1 + tab_height)])
                .areas(area);
        let label = status.label();
        frame.render_widget(
            Paragraph::new(label).style(Style::default().fg(ACCENT)),
            switch,
        );
        state.record(
            Rect::new(
                switch.x,
                switch.y,
                switch.width.min(label.chars().count() as u16),
                1,
            ),
            crate::pointer::WidgetId::KeepAwake,
        );
        footer
    } else {
        area
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(tab_height)])
        .split(area);

    if state.editor != InputMode::Normal {
        let controls: &[&str] = match state.editor {
            InputMode::Search if state.work_count() == 0 => &["Esc clear", "Enter apply"],
            InputMode::Search => &["Esc clear", "Enter apply", "↑↓ select"],
            InputMode::ContextMenu => &["Enter choose", "Esc close", "↑↓ select"],
            InputMode::Composer if tab_height == 1 && wrap_composer_controls(state, area.width) => {
                &["Enter send", "Esc close"]
            }
            InputMode::Composer => composer_controls(state),
            InputMode::Normal => &[],
        };
        if state.withdrawn_prompt() {
            frame.render_widget(Paragraph::new("Check Mission. Edit to send."), rows[0]);
        } else if let Some(message) = &state.status_message {
            frame.render_widget(
                Paragraph::new(crate::forum_panel::clean(message, false)),
                rows[0],
            );
        }
        if controls.contains(&MANUAL_MISSION) || controls.contains(&REVIEW_KEPT) {
            let slots = if state.status_message.is_some() {
                rows[1]
            } else {
                area
            };
            let help =
                shortcut_rows_with_targets(slots.width, slots.height, controls, |i, mut rect| {
                    let key = match controls[i] {
                        MANUAL_MISSION => crossterm::event::KeyCode::Char('n'),
                        KEPT_MISSION | REVIEW_KEPT => crossterm::event::KeyCode::F(8),
                        _ => return,
                    };
                    rect.y += slots.y;
                    state.record(rect, crate::pointer::WidgetId::MissionKey(key));
                });
            frame.render_widget(Paragraph::new(help), slots);
        } else {
            frame.render_widget(shortcuts(rows[1].width, controls), rows[1]);
        }
        return;
    }

    let actions = workspace_actions(state, can_reset, area.width);
    if page_hyperlink(state, frame.area()).is_some() {
        let link = if rows[0].width >= (PAGE_LINK_LABEL.len() + 12) as u16 {
            format!("{PAGE_LINK_LABEL} · Esc pages")
        } else {
            PAGE_LINK_LABEL.to_owned()
        };
        frame.render_widget(Paragraph::new(link), rows[0]);
    } else if let Some(message) = &state.status_message
        && !(state.workspace == WorkspaceTab::Forum && state.forum_page().is_none())
    {
        frame.render_widget(
            Paragraph::new(crate::forum_panel::clean(message, false)),
            rows[0],
        );
    } else {
        let area = rows[0];
        let help = shortcut_rows_with_targets(area.width, 1, &actions, |i, mut rect| {
            let target = match actions[i] {
                KEEP_SESSION => {
                    crate::pointer::WidgetId::MissionKey(crossterm::event::KeyCode::F(8))
                }
                FOCUS_THREAD => crate::pointer::WidgetId::FocusThread,
                OPEN_CODE => crate::pointer::WidgetId::OpenCode,
                "Esc threads" | "Esc list" => crate::pointer::WidgetId::Back,
                _ => return,
            };
            rect.x += area.x;
            rect.y += area.y;
            state.record(rect, target);
        });
        frame.render_widget(Paragraph::new(help), area);
    }
    state.frame.borrow_mut().shortcuts = actions;
    draw_tabs(frame, rows[1], state);
}

/// Keep the highest priority commands visible. Drop whole hints, never half a command.
fn shortcuts(width: u16, actions: &[&'static str]) -> Line<'static> {
    shortcut_rows(Rect::new(0, 0, width, 1), actions)
        .pop()
        .unwrap_or_default()
}

pub(crate) fn shortcut_rows(area: Rect, actions: &[&'static str]) -> Vec<Line<'static>> {
    shortcut_rows_with_targets(
        area.width,
        (area.height / 6).clamp(1, 3),
        actions,
        |_, _| {},
    )
}

/// Report only displayed shortcuts. Positions are relative to the first row.
pub(crate) fn shortcut_rows_with_targets(
    width: u16,
    max_rows: u16,
    actions: &[&'static str],
    register: impl FnMut(usize, Rect),
) -> Vec<Line<'static>> {
    shortcut_rows_with_separator(width, max_rows, actions, SEPARATOR, register)
}

pub(crate) fn shortcut_rows_with_separator(
    width: u16,
    max_rows: u16,
    actions: &[&'static str],
    separator: &'static str,
    mut register: impl FnMut(usize, Rect),
) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;
    let max_rows = usize::from(max_rows);
    let width = usize::from(width);
    let mut rows = Vec::new();
    let mut spans = Vec::new();
    let mut remaining = width;
    for (index, &action) in actions.iter().enumerate() {
        if action.width() > width {
            continue;
        }
        if !spans.is_empty() && action.width() + separator.width() > remaining {
            if rows.len() + 1 == max_rows {
                continue;
            }
            rows.push(Line::from(std::mem::take(&mut spans)));
            remaining = width;
        }
        remaining -= action.width();
        if !spans.is_empty() {
            remaining -= separator.width();
            spans.push(Span::styled(separator, Style::new().fg(TEXT_MUTED)));
        }
        register(
            index,
            Rect::new(
                (width - remaining - action.width()) as u16,
                rows.len() as u16,
                action.width() as u16,
                1,
            ),
        );
        let (key, effect) = action.split_at(action.find(' ').unwrap_or(action.len()));
        spans.push(Span::styled(
            key,
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(effect, Style::new().fg(TEXT_PRIMARY)));
    }
    rows.push(Line::from(spans));
    rows
}

// Keep the document switch visible alongside Back. At 39 columns the
// full labels for Back, source, and scrolling fit on one line.
fn reading_hint(width: u16, source: bool, panels: bool) -> &'static str {
    match (width < 39, source, panels) {
        (true, false, _) => "Tab source",
        (true, true, false) => "Tab text",
        (true, true, true) => "Tab panels",
        (false, false, _) => "Tab show source",
        (false, true, false) => "Tab show text",
        (false, true, true) => "Tab show panels",
    }
}

fn scroll_hint(width: u16) -> &'static str {
    if width < 34 { "↑↓" } else { "j/k scroll" }
}

const FOCUS_THREAD: &str = "Tab focus";
const OPEN_CODE: &str = "o OpenCode";

fn workspace_actions(state: &TuiState, can_reset: bool, width: u16) -> Vec<&'static str> {
    let mut keys = Vec::with_capacity(8);
    match state.workspace {
        WorkspaceTab::Sessions => {
            let compact = vapor_proto::ViewportClass::from_terminal_cols(width)
                == vapor_proto::ViewportClass::Compact;
            let mission = state.work_selection();
            if state.detail_reader.scrolled() {
                keys.push("Esc top");
            } else if compact && state.detail_open {
                keys.push("Esc back");
            } else if mission.is_some() || state.selected_task().is_some() {
                if !state.sessions.query.is_empty() {
                    keys.push("Esc clear");
                }
                if compact {
                    keys.push("Enter detail");
                }
            }
            if state.mission_focused() {
                if mission.is_none() {
                    keys.push("Select a row");
                } else if !compact
                    && matches!(mission, Some(crate::app::work_list::Row::Scheduled(_)))
                {
                    keys.push("Enter detail");
                }
                if (!compact || state.detail_open) && state.can_jump_to_kept() {
                    keys.push("s session");
                }
                if !compact || !state.detail_open {
                    if mission.is_some_and(|row| row.has_previous(state)) {
                        keys.push("[ previous");
                    }
                    if mission.and_then(|row| row.next_id(state)).is_some() {
                        keys.push("] next");
                    }
                    if state.work_count() > 1 {
                        keys.push("j/k select");
                    }
                }
            } else if state.selected_task().is_some() {
                if state.show_kept_key() {
                    keys.push(KEEP_SESSION);
                }
                keys.push(". actions");
                if state.rex_target().is_some() && width < 41 {
                    keys.push(if width < 35 { "/" } else { "/ search" });
                }
                if state.work_count() > 1 {
                    if state.frame.borrow().grid_columns > 1 {
                        keys.push("←↑↓→ move");
                    }
                    keys.push("j/k select");
                }
                if !compact && state.has_reply_tab() {
                    keys.push("Tab reply");
                }
            } else if !state.tasks.is_empty() {
                keys.push("/ search");
            }
        }
        WorkspaceTab::Missions => {
            if state.mission_detail {
                keys.push("Esc back");
                if let Some(mission) = state.missions.get(state.mission_selection) {
                    keys.push(reading_hint(
                        width,
                        state.mission_reading.source.get(),
                        false,
                    ));
                    if state.mission_reading.shows_workflows(mission) {
                        keys.push("W Workflows");
                    }
                }
                keys.push(scroll_hint(width));
            } else if state.missions.get(state.mission_selection).is_some() {
                keys.push("Enter detail");
            }
            keys.extend(state.mission_controls().iter().map(|(_, label, _)| *label));
            if !state.mission_detail {
                if !state.mission_cursors.is_empty() {
                    keys.push("[ previous");
                }
                if state.mission_has_next {
                    keys.push("] next");
                }
            }
            keys.push("n setup interview");
            keys.push("r refresh");
        }
        WorkspaceTab::Pool => {
            if can_reset {
                keys.push("r reset");
            }
            if state.opencode == crate::OpenCodeLaunch::Offered {
                keys.push(OPEN_CODE);
            }
            if !state.snapshot.accounts.is_empty() || !state.snapshot.leases.is_empty() {
                keys.extend(["Tab pane", "j/k nav", "p probe"]);
                if state.frame.borrow().side_by_side {
                    keys.push("←→ pane");
                }
            }
            keys.push("g graphics");
        }
        WorkspaceTab::Forum => {
            if state.forum_thread.is_some() {
                keys.push("Esc back");
            }
            if let Some(view) = &state.forum_view
                && view.has_reading()
            {
                keys.push(reading_hint(width, view.source, view.has_panels));
            }
            if state.forum_cursor().is_some() {
                keys.push("[ previous");
            }
            if state.next_forum_cursor().is_some() {
                keys.push("] next");
            }
            if let Some(view) = &state.forum_view {
                if !view.workflow_links.is_empty() {
                    keys.push("W Workflows");
                }
                keys.push(scroll_hint(width));
            } else if state.forum_thread.is_none() && state.forum_index.reading.get() {
                let back = if state.forum_threads().is_empty() {
                    "Esc list"
                } else {
                    "Esc threads"
                };
                keys.push(back);
                if state
                    .viewport(crate::scroll::Pane::Threads)
                    .and_then(|page| state.forum_index.visible_title(page))
                    .is_some()
                {
                    keys.push(FOCUS_THREAD);
                }
                keys.extend(["j/k scroll", "PgUp/PgDn page"]);
            } else if state.forum_thread.is_none() {
                let threads = state.forum_threads().len();
                if threads > 0 {
                    keys.push("Enter open");
                }
                if state.forum_index.scrollable() {
                    keys.push("PgUp/PgDn read");
                }
                if threads > 1 {
                    keys.push("j/k select thread");
                }
            }
            keys.push("r refresh");
        }
        WorkspaceTab::Plugins if state.workspace_page.is_some() => {
            keys.extend(["Esc pages", "j/k scroll"]);
        }
        WorkspaceTab::Plugins if state.lifecycle_active() => {
            if state.workspace_pages.is_empty() {
                keys.extend([scroll_hint(width), "4 refresh"]);
            } else {
                keys.extend(["Tab pages", scroll_hint(width)]);
            }
        }
        WorkspaceTab::Plugins if !state.workspace_pages.is_empty() => {
            if !state.plugins.is_empty() {
                keys.push("Tab plugins");
            }
            keys.extend(["Enter open", "j/k select page"]);
        }
        WorkspaceTab::Plugins => keys.push("4 refresh"),
    }
    keys
}

// spec[impl ui.action.gesture]
fn draw_tabs(frame: &mut Frame, area: Rect, state: &TuiState) {
    use crate::pointer::WidgetId;
    let width = usize::from(area.width);
    let apps = state.apps_directory.is_some();
    // Reserve every tab key and q before adding words. In a short window
    // there can be just one row even at widths that normally get two.
    let count = WorkspaceTab::ALL.len() + usize::from(apps);
    let gap = if width >= tab_width(state) + if apps { 12 } else { 10 } {
        "   "
    } else if width <= count * 2 {
        ""
    } else {
        " "
    };
    let compact = width < tab_width(state) && area.height == 1;
    let mut offset = 0;
    let mut spans = Vec::new();
    let mut row = area.y;
    for tab in WorkspaceTab::ALL {
        if tab == WorkspaceTab::Plugins && area.height == 2 {
            frame.render_widget(
                Line::from(std::mem::take(&mut spans)),
                Rect::new(area.x, row, area.width, 1),
            );
            row += 1;
            offset = 0;
        }
        let key = tab.number_shortcut();
        let selected = tab == state.workspace;
        let narrow_row =
            apps && row != area.y && width < "4 Plugins 5 Missions 6 Apps q Quit".len();
        let fits = width >= count * 2 + 2 + tab.label().len();
        let label = if !(compact || narrow_row) || (selected && fits) {
            format!("{key} {}", tab.label())
        } else {
            key.to_string()
        };
        let target = WidgetId::Tab(key);
        let mut style = if selected {
            Style::new()
                .fg(BG_SURFACE)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(TEXT_PRIMARY)
        };
        if state.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        let hit = Rect::new(area.x.saturating_add(offset), row, label.len() as u16, 1);
        state.record(hit.intersection(area), target);
        offset = offset.saturating_add((label.len() + gap.len()) as u16);
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(gap));
    }
    if apps {
        let label = if usize::from(offset) + "6 Apps".len() + gap.len() < width {
            "6 Apps"
        } else {
            "6"
        };
        let target = WidgetId::Tab('6');
        let hit = Rect::new(area.x.saturating_add(offset), row, label.len() as u16, 1);
        state.record(hit.intersection(area), target.clone());
        let mut style = Style::new().fg(TEXT_PRIMARY);
        if state.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        offset = offset.saturating_add((label.len() + gap.len()) as u16);
        spans.extend([Span::styled(label, style), Span::raw(gap)]);
    }
    let quit = if usize::from(offset) + "q Quit".len() <= width {
        "q Quit"
    } else {
        "q"
    };
    spans.push(Span::styled(quit, Style::new().fg(TEXT_MUTED)));
    frame.render_widget(
        Line::from(spans),
        Rect::new(area.x, row, area.width, 1).intersection(area),
    );
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn a_short_footer_keeps_every_key_without_partial_labels() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    for apps in [false, true] {
        state.apps_directory = apps.then(|| "apps".into());
        for tab in WorkspaceTab::ALL {
            state.workspace = tab;
            for width in 12..=80 {
                let mut view = Terminal::new(TestBackend::new(width, 1)).unwrap();
                view.draw(|f| draw_tabs(f, f.area(), &state)).unwrap();
                let row: String = view
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                let row = row.trim_end();
                assert!(
                    row.ends_with('q') || row.ends_with("q Quit"),
                    "{width}: {row}"
                );
                for key in if apps { "123456" } else { "12345" }.chars() {
                    assert!(row.contains(key), "{width}: {row}");
                }
                if width >= 22 {
                    assert!(row.contains(tab.label()), "{width}: {row}");
                }
            }
        }
    }
}

/// Keep the same two cells in Rex, plain terminals, and screen readers.
/// No private-use glyphs, emoji selectors, or font detection.
pub(crate) fn provider(kind: ProviderKind) -> (&'static str, &'static str, Color) {
    match kind {
        ProviderKind::Claude => ("* ", "Claude Code", PILL_CLAUDE),
        ProviderKind::Codex => (">_", "Codex", PILL_CODEX),
        ProviderKind::Antigravity => ("/\\", "Antigravity", PILL_AGY),
    }
}

fn provider_cell(kind: ProviderKind, named: bool) -> Cell<'static> {
    let (symbol, name, color) = provider(kind);
    let mut line = Line::styled(symbol, Style::new().fg(color).add_modifier(Modifier::BOLD));
    if named {
        line.push_span(Span::styled(
            format!(" {name}"),
            Style::new().fg(TEXT_PRIMARY),
        ));
    }
    Cell::from(line)
}

fn readiness_badge_cell(readiness: &AccountReadiness) -> Cell<'static> {
    match readiness {
        AccountReadiness::Ready => {
            Cell::from("READY").style(Style::default().fg(READY).add_modifier(Modifier::BOLD))
        }
        AccountReadiness::Limited { .. } => {
            Cell::from("LIMITED").style(Style::default().fg(LIMITED).add_modifier(Modifier::BOLD))
        }
        AccountReadiness::Held { .. } => {
            Cell::from("HELD").style(Style::default().fg(WARN).add_modifier(Modifier::BOLD))
        }
        AccountReadiness::SignedOut => {
            Cell::from("SIGNED OUT").style(Style::default().fg(TEXT_MUTED))
        }
    }
}

// Follow AccountReading on Mac. A reset invalidates that meter alone.
fn meter_values(account: &AccountRecord, now: u64) -> [Option<BasisPoints>; 2] {
    let Some(usage) = observed_usage(account, now) else {
        return [None, None];
    };
    [usage.five_hour.as_ref(), usage.weekly.as_ref()].map(|window| {
        let row = window?;
        (row.used.0 <= 10_000 && row.resets_at_secs.is_none_or(|reset| reset > now))
            .then_some(row.used)
    })
}

fn remaining_text(used: Option<BasisPoints>) -> String {
    match used.map(|n| 10_000u16.saturating_sub(n.0)) {
        None => "n/a".into(),
        Some(1..=99) => "<1%".into(),
        Some(left) => format!("{}%", left / 100),
    }
}

// spec[impl ui.stats.compact]
// One terminal cell shows how much remains, even with color disabled.
// Reserve the baseline and full block for exactly empty and exactly full.
fn compact_quota(used: Option<BasisPoints>) -> String {
    let mut value = remaining_text(used);
    if let Some(used) = used {
        let left = 10_000_u16.saturating_sub(used.0);
        let level = if left == 0 { 0 } else { (left / 1250).max(1) };
        value.push(['·', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][usize::from(level)]);
    }
    value
}

fn quota_cell(used: Option<BasisPoints>, full: bool) -> Cell<'static> {
    let Some(bps) = used else {
        return Cell::from(" n/a").style(Style::default().fg(TEXT_MUTED));
    };
    let text = if full {
        format!(
            "{} {:>4}",
            unicode_bar(10_000 - bps.0, 8),
            remaining_text(used)
        )
    } else if bps.0 == 0 {
        // Four cells fit the full percentage alone.
        remaining_text(used)
    } else {
        format!("{:>4}", compact_quota(used))
    };
    Cell::from(text).style(Style::default().fg(bps_color(bps.0)))
}

fn unicode_bar(available_bps: u16, width: usize) -> String {
    let clamped = usize::from(available_bps.min(10_000));
    let filled = (clamped * width + 5_000) / 10_000;
    let filled = filled.min(width);
    let mut s = String::with_capacity(width * 3);
    for _ in 0..filled {
        s.push('█');
    }
    for _ in filled..width {
        s.push('░');
    }
    s
}

fn bps_color(used_bps: u16) -> Color {
    let [r, g, b] = usage_gradient_rgb(used_bps);
    Color::Rgb(r, g, b)
}

// Keep the header tied to the ready count. Providers and time windows
// have different limits, so averaging their percentages can mislead.
fn readiness(accounts: &[AccountRecord]) -> (usize, Option<u16>) {
    let count = accounts
        .iter()
        .filter(|a| a.readiness == AccountReadiness::Ready)
        .count();
    let share = (count * 10_000)
        .checked_div(accounts.len())
        .map(|n| n as u16);
    (count, share)
}

fn format_age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        3600..86_400 => format!("{}h{:02}m", secs / 3600, (secs / 60) % 60),
        _ if secs / 86_400 > 9999 => ">9999d".into(),
        _ => format!("{}d", secs / 86_400),
    }
}

#[cfg(test)]
mod native_page_links {
    use super::*;
    use vapor_proto::{PoolSnapshot, ViewNode, WorkspacePage};

    fn plugin_page() -> TuiState {
        let mut state = TuiState::new(
            PoolSnapshot::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Relay",
        );
        let page = WorkspacePage {
            id: "chart".into(),
            title: "Chart".into(),
            plugin_id: "example/data".into(),
        };
        let node = ViewNode::IsolatedWebSurface {
            plugin_id: "untrusted/label".into(),
            title: "View chart".into(),
            html: "<a href='https://untrusted.invalid'>x</a>".into(),
            height_pt: 64,
        };
        state.workspace = WorkspaceTab::Plugins;
        state.workspace_page = Some((page, node));
        state.terminal_links = true;
        state
    }

    #[test]
    fn monochrome_repaints_the_retired_link_with_native_modifiers() {
        use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend};
        let mut state = plugin_page();
        state.no_color = true;
        state.page_link = Some("vapor://workspace/page?id=chart".into());
        let mut bytes = Vec::new();
        let mut overlay = Overlay::default();
        let mut link = None;
        let mut term = Terminal::with_options(
            CrosstermBackend::new(&mut bytes),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 30, 20)),
            },
        )
        .unwrap();
        crate::render_synchronized_frame(&mut term, &mut state, &mut overlay, &mut link).unwrap();
        assert_eq!(link, Some((0, 17)));
        // The first cells in the new footer have identical glyphs. Even a
        // visually unchanged link must be repainted without OSC 8.
        state.status_message = Some(PAGE_LINK_LABEL.into());
        crate::render_synchronized_frame(&mut term, &mut state, &mut overlay, &mut link).unwrap();
        assert_eq!(link, None);
        drop(term);
        let output = String::from_utf8(bytes).unwrap();
        let (with_link, retired) = output.split_once(crate::graphics::SYNC_END).unwrap();
        assert!(with_link.contains("\x1b[4m\x1b]8;;vapor://"));
        assert!(retired.contains(PAGE_LINK_LABEL) && !retired.contains("\x1b]8;"));
        assert!(output.contains("\x1b[7m"));
        for forbidden in ["\x1b[38;", "\x1b[48;", "\x1b_G"] {
            assert!(!output.contains(forbidden));
        }
    }

    #[test]
    fn only_confirmed_page_owns_the_terminal_link() {
        let mut state = plugin_page();
        let area = Rect::new(0, 0, 64, 20);
        assert!(page_hyperlink(&state, area).is_none());
        let url = "vapor://workspace/page?id=chart&plugin_id=example%2Fdata&host_id=host-1";
        state.page_link = Some(url.into());
        assert_eq!(page_hyperlink(&state, area), Some((0, 18, url)));
        state.handle_key(crossterm::event::KeyCode::Char('?'));
        assert!(page_hyperlink(&state, area).is_none());
        state.handle_key(crossterm::event::KeyCode::Esc);
        assert_eq!(
            page_hyperlink(&state, Rect::new(0, 0, 30, 20)),
            Some((0, 17, url))
        );
        state.status_message = Some("Disconnected".into());
        assert!(page_hyperlink(&state, area).is_none());
        state.status_message = None;
        state.terminal_links = false;
        assert!(page_hyperlink(&state, area).is_none());
    }
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn pool_offers_open_models_only_on_a_personal_terminal() {
    use crate::OpenCodeLaunch;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    for width in [30u16, 120] {
        for pointer in [false, true] {
            let mut state =
                TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
            state.workspace = WorkspaceTab::Pool;
            let mut view = Terminal::new(TestBackend::new(width, 22)).unwrap();
            let mut draw = |state: &TuiState| {
                view.draw(|frame| draw_frame(frame, state)).unwrap();
                view.backend()
                    .buffer()
                    .content()
                    .chunks(width as usize)
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
            };
            assert!(!draw(&state).iter().any(|row| row.contains(OPEN_CODE)));
            state.handle_key(KeyCode::Char('o'));
            assert!(!state.should_quit);
            state.opencode = OpenCodeLaunch::Offered;
            let lines = draw(&state);
            let (y, x) = lines
                .iter()
                .enumerate()
                .find_map(|(i, row)| {
                    row.find(OPEN_CODE)
                        .map(|byte| (i, row[..byte].chars().count()))
                })
                .expect("OpenCode action on Pool");
            if pointer {
                state.handle_mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: x as u16,
                    row: y as u16,
                    modifiers: KeyModifiers::NONE,
                });
            } else {
                state.handle_key(KeyCode::Char('o'));
            }
            assert!(state.should_quit);
            assert_eq!(state.opencode, OpenCodeLaunch::Requested);
        }
    }
}
