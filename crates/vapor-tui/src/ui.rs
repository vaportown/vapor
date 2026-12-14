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
    app::{ActivePane, TuiState},
    graphics::{GraphicsMode, encode_kitty_png, render_capacity_gauge_pixmap, usage_gradient_rgb},
};

use vapor_proto::surface;

pub(crate) const fn color(token: surface::Swatch) -> Color {
    let [r, g, b] = token.rgb;
    Color::Rgb(r, g, b)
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

const KITTY_HEADER_GAUGE_ID: u32 = 1;
const KITTY_GAUGE_COLS: u16 = 20;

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
    if state.workflows.is_some() || state.apps.is_some() {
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
    Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Length(1 + tab_rows(state, area) + extra),
    ])
    .areas(area)
}

/// Renders a complete Ratatui frame for the current [`TuiState`].
pub fn draw_frame(frame: &mut Frame, state: &TuiState) {
    state.canvas.borrow_mut().clear_placement();
    state.frame.borrow_mut().clear();
    state.returning_to_prompt.set(false);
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

    let root = workspace_areas(state, area);
    draw_header(frame, root[0], state);
    let mut can_reset = false;
    if state.workspace == WorkspaceTab::Pool {
        let ranked = state.ranked_accounts();
        can_reset = state.active_pane == ActivePane::Pool
            && ranked.get(state.selected_account).is_some_and(|row| {
                row.usage
                    .as_ref()
                    .is_some_and(|usage| usage.earned_reset_available)
            });
        draw_main_split(frame, root[1], state, &ranked);
    } else {
        crate::workspace::draw(frame, root[1], state);
    }
    draw_footer(frame, root[2], state, can_reset);
}

/// Emits a positioned Kitty Graphics Protocol overlay (an anti-aliased `tiny-skia` pooled
/// capacity gauge in the header) when `state.graphics_mode == GraphicsMode::KittyGraphics`.
pub fn render_kitty_overlay(state: &TuiState, area: Rect) -> Option<String> {
    if state.reviewing_mission()
        || state.workflows.is_some()
        || state.apps.is_some()
        || state.chapters.is_some()
    {
        return None;
    }
    if state.graphics_mode != GraphicsMode::KittyGraphics || area.width < 48 || area.height < 6 {
        return None;
    }

    if state.workspace != WorkspaceTab::Pool {
        let mut out = state.canvas.borrow().overlay().unwrap_or_default();
        for (col, row, sha) in crate::workspace::visible_icons(state, area) {
            if let Some(encoded) = state.icons.get(sha) {
                use std::fmt::Write;
                let _ = write!(out, "\x1b[s\x1b[{row};{col}H{encoded}\x1b[u");
            }
        }
        return (!out.is_empty()).then_some(out);
    }
    let pooled_used_bps = compute_pooled_usage_bps(&state.snapshot.accounts);
    let pixmap = render_capacity_gauge_pixmap(220, 22, pooled_used_bps, [0xe8, 0x5d, 0x2a])?;
    let encoded = encode_kitty_png(KITTY_HEADER_GAUGE_ID, &pixmap, KITTY_GAUGE_COLS, 1).ok()?;

    // Place inside the right side of the 3-row header border (1-based ANSI cursor coordinates).
    let row = area.y.saturating_add(2);
    let col = area
        .x
        .saturating_add(area.width)
        .saturating_sub(KITTY_GAUGE_COLS + 1);

    Some(format!("\x1b[s\x1b[{row};{col}H{encoded}\x1b[u"))
}

fn draw_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    if state.workspace != WorkspaceTab::Pool {
        let mut text = format!(" VAPOR   {}", state.workspace.label());
        if state.workspace == WorkspaceTab::Forum {
            text.push_str(" · ");
            if state.forum_project().is_empty() {
                text.push_str("All projects");
            } else {
                text.push_str(&crate::forum_panel::clean(state.forum_project(), false));
            }
        }
        if state.workspace == WorkspaceTab::Sessions && !state.tasks.is_empty() {
            let total = state.tasks.len();
            let count = if state.sessions.query.is_empty() {
                format!(" ({total})")
            } else {
                format!(" ({} of {total})", state.sessions.total_matching)
            };
            if text.len() + count.len() <= usize::from(area.width) {
                text.push_str(&count);
            }
        }
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(TEXT_PRIMARY).bg(BG_PANEL))
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(ACCENT)),
                ),
            area,
        );
        return;
    }
    let total_accounts = state.snapshot.accounts.len();
    let ready_accounts = state
        .snapshot
        .accounts
        .iter()
        .filter(|a| a.readiness == AccountReadiness::Ready)
        .count();
    let active_sessions = state.snapshot.leases.len();
    let pooled_bps = compute_pooled_usage_bps(&state.snapshot.accounts);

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
        Span::styled(
            format!("{active_sessions} sess"),
            Style::default().fg(ACCENT),
        ),
    ];

    // Reserve space for the Kitty image. Ancillary diagnostics must fit as a group.
    let limit = usize::from(area.width.saturating_sub(2));
    let available = if state.graphics_mode == GraphicsMode::KittyGraphics && area.width >= 48 {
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
    if occupied(&spans) + occupied(&context) <= available {
        spans.extend(context);
    }
    if state.graphics_mode == GraphicsMode::UnicodeTruecolor {
        let pct = pooled_bps / 100;
        let gauge = Span::styled(
            format!(" · pool {} {pct:>3}%", unicode_bar(pooled_bps, 8)),
            Style::default().fg(bps_color(pooled_bps)),
        );
        if occupied(&spans) + gauge.width() <= available {
            spans.push(gauge);
        }
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(BG_PANEL));

    let header = Paragraph::new(Line::from(spans)).block(block);
    frame.render_widget(header, area);
}

fn draw_main_split(frame: &mut Frame, area: Rect, state: &TuiState, ranked: &[&AccountRecord]) {
    let chunks = if area.width >= 155 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area)
    };

    draw_pool_table(frame, chunks[0], state, ranked);
    draw_sessions_table(frame, chunks[1], state);
}

fn draw_pool_table(frame: &mut Frame, area: Rect, state: &TuiState, ranked: &[&AccountRecord]) {
    let is_active = state.active_pane == ActivePane::Pool;
    let border_color = if is_active { ACCENT } else { BORDER_DIM };

    let block = Block::default()
        .title(Span::styled(
            " Harnesses and quota ",
            Style::default()
                .fg(if is_active { ACCENT } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(BG_PANEL));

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
    let block = block.title_bottom(format!(" Trail · {} ", account_runway(selected)));

    // Give the harness name and state space before adding meters and diagnostics.
    let full = area.width >= 83;
    let meters = area.width >= 43;
    let reset = area.width >= 31;
    let mut fields = Vec::with_capacity(8);
    if full {
        fields.extend([
            ("#", Constraint::Length(3)),
            ("Provider", Constraint::Length(9)),
        ]);
    }
    fields.extend([
        ("Harness", Constraint::Min(12)),
        ("Readiness", Constraint::Length(10)),
    ]);
    if meters {
        let size = Constraint::Length(if full { 14 } else { 5 });
        fields.extend([
            (if full { "5h usage" } else { "5h" }, size),
            (if full { "7d usage" } else { "7d" }, size),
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
    let rows = ranked.iter().enumerate().map(|(idx, acc)| {
        let mut row = Vec::with_capacity(fields.len());
        if full {
            row.push(Cell::from(format!("{:>2}", idx + 1)).style(Style::new().fg(TEXT_MUTED)));
            row.push(provider_pill_cell(acc.provider));
        }
        row.push(Cell::from(acc.label.as_str()).style(Style::new().fg(TEXT_PRIMARY)));
        row.push(readiness_badge_cell(&acc.readiness));
        if meters {
            let usage = acc.usage.as_ref();
            for window in [
                usage.and_then(|u| u.five_hour.as_ref()),
                usage.and_then(|u| u.weekly.as_ref()),
            ] {
                row.push(quota_cell(window.map(|w| w.used), full));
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
            row.push(
                if acc.usage.as_ref().is_some_and(|u| u.earned_reset_available) {
                    Cell::from("RESET").style(
                        Style::new()
                            .fg(BG_SURFACE)
                            .bg(WARN)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Cell::from("·").style(Style::new().fg(TEXT_MUTED))
                },
            );
        }
        Row::new(row)
    });

    let highlight_style = if is_active {
        Style::default()
            .bg(BG_SELECTED)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(BG_SELECTED)
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(highlight_style);

    let mut table_state = TableState::default();
    table_state.select(Some(state.selected_account.min(ranked.len() - 1)));
    frame.render_stateful_widget(table, area, &mut table_state);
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

fn draw_sessions_table(frame: &mut Frame, area: Rect, state: &TuiState) {
    let is_active = state.active_pane == ActivePane::Sessions;
    let border_color = if is_active { ACCENT } else { BORDER_DIM };

    let block = Block::default()
        .title(Span::styled(
            " Active sessions ",
            Style::default()
                .fg(if is_active { ACCENT } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(BG_PANEL));

    if state.snapshot.leases.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "No active sessions.",
            Style::default().fg(TEXT_MUTED),
        )))
        .alignment(Alignment::Center)
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let compact = area.width < 57;
    let header = if compact {
        table_header(["Session", "Harness", "TTL"])
    } else {
        table_header(["Session", "Host", "Provider", "Harness", "Tier", "TTL"])
    };

    let now = state.snapshot.generated_at_secs;
    let rows: Vec<Row> = state
        .snapshot
        .leases
        .iter()
        .map(|lease| {
            let ttl_secs = lease.expires_at_secs.saturating_sub(now);
            let ttl_text = format_ttl(ttl_secs);
            let ttl_color = if ttl_secs == 0 {
                LIMITED
            } else if ttl_secs < 60 {
                WARN
            } else {
                READY
            };

            let session =
                Cell::from(lease.session_id.0.as_str()).style(Style::new().fg(TEXT_PRIMARY));
            let harness =
                Cell::from(lease.account_id.0.as_str()).style(Style::new().fg(TEXT_PRIMARY));
            let ttl = Cell::from(ttl_text).style(Style::new().fg(ttl_color));
            if compact {
                return Row::new([session, harness, ttl]);
            }
            let tier_label = match lease.tier {
                ModelTier::Frontier => "Frontier",
                ModelTier::Standard => "Standard",
                ModelTier::Hydrogen => "Hydrogen",
            };
            Row::new([
                session,
                Cell::from(lease.host_id.0.as_str()).style(Style::new().fg(TEXT_MUTED)),
                provider_pill_cell(lease.provider),
                harness,
                Cell::from(tier_label).style(Style::new().fg(ACCENT)),
                ttl,
            ])
        })
        .collect();

    let widths: &[Constraint] = if compact {
        &[
            Constraint::Length(8),
            Constraint::Min(12),
            Constraint::Length(6),
        ]
    } else {
        &[
            Constraint::Min(8),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Min(12),
            Constraint::Length(8),
            Constraint::Length(6),
        ]
    };

    let highlight_style = if is_active {
        Style::default()
            .bg(BG_SELECTED)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(BG_SELECTED)
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(highlight_style);

    let mut table_state = TableState::default();
    table_state.select(Some(
        state.selected_session.min(state.snapshot.leases.len() - 1),
    ));
    frame.render_stateful_widget(table, area, &mut table_state);
}

const MANUAL_MISSION: &str = "Ctrl+N Mission";

fn draw_footer(frame: &mut Frame, area: Rect, state: &TuiState, can_reset: bool) {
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
            InputMode::Search if state.sessions.total_matching == 0 => {
                &["Esc clear", "Enter apply"]
            }
            InputMode::Search => &["Esc clear", "Enter apply", "↑↓ select"],
            InputMode::ContextMenu => &["Enter choose", "Esc close", "↑↓ select"],
            InputMode::Composer => match state.voice.phase {
                crate::voice::VoicePhase::Finishing => &[],
                crate::voice::VoicePhase::Arming => &["F2 cancel"],
                crate::voice::VoicePhase::Listening => &["Esc pause", "Enter send"],
                _ if state.draft.trim().is_empty() && state.voice.host.is_ok() => {
                    &["F2 dictate", "Esc close", "Ctrl+G edit"]
                }
                _ if state.draft.trim().is_empty() => &["Esc close", "Ctrl+G edit"],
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
            },
            InputMode::Normal => &[],
        };
        if let Some(message) = &state.status_message {
            frame.render_widget(
                Paragraph::new(crate::forum_panel::clean(message, false)),
                rows[0],
            );
        }
        if controls.contains(&MANUAL_MISSION) {
            let slots = if state.status_message.is_some() {
                rows[1]
            } else {
                area
            };
            let help =
                shortcut_rows_with_targets(slots.width, slots.height, controls, |i, mut rect| {
                    if controls[i] == MANUAL_MISSION {
                        rect.y += slots.y;
                        state.record(
                            rect,
                            crate::pointer::WidgetId::MissionKey(crossterm::event::KeyCode::Char(
                                'n',
                            )),
                        );
                    }
                });
            frame.render_widget(Paragraph::new(help), slots);
        } else {
            frame.render_widget(shortcuts(rows[1].width, controls), rows[1]);
        }
        return;
    }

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
        let actions = workspace_actions(state, can_reset, area.width);
        frame.render_widget(shortcuts(rows[0].width, &actions), rows[0]);
    }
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
        if !spans.is_empty() && action.width() + 3 > remaining {
            if rows.len() + 1 == max_rows {
                continue;
            }
            rows.push(Line::from(std::mem::take(&mut spans)));
            remaining = width;
        }
        remaining -= action.width();
        if !spans.is_empty() {
            remaining -= 3;
            spans.push(Span::styled(" · ", Style::new().fg(TEXT_MUTED)));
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

fn workspace_actions(state: &TuiState, can_reset: bool, width: u16) -> Vec<&'static str> {
    let mut keys = Vec::with_capacity(8);
    match state.workspace {
        WorkspaceTab::Sessions => {
            let compact = vapor_proto::ViewportClass::from_terminal_cols(width)
                == vapor_proto::ViewportClass::Compact;
            if state.detail_reader.scrolled() {
                keys.push("Esc top");
            } else if compact && state.detail_open {
                keys.push("Esc back");
            } else if state.sessions.selected_task_id.is_some() {
                if !state.sessions.query.is_empty() {
                    keys.push("Esc clear");
                }
                if compact {
                    keys.push("Enter detail");
                }
            }
            if !state.tasks.is_empty() {
                keys.push("/ search");
            }
            if state.sessions.selected_task_id.is_some() {
                keys.push(". actions");
            }
            if !state.tasks.is_empty() {
                keys.push("n New prompt");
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
                keys.push("n setup interview");
            }
            keys.push("r refresh");
        }
        WorkspaceTab::Pool => {
            if can_reset {
                keys.push("r reset");
            }
            if !state.snapshot.accounts.is_empty() || !state.snapshot.leases.is_empty() {
                keys.extend(["Tab pane", "j/k nav", "p probe"]);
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
                keys.extend([back, "j/k scroll", "PgUp/PgDn page"]);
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
        WorkspaceTab::Plugins if !state.workspace_pages.is_empty() => {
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
    let gap = if width >= tab_width(state) + if apps { 12 } else { 10 } {
        "   "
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
        let label = if !(compact || narrow_row) || selected {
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
        let label = "6 Apps";
        let target = WidgetId::Tab('6');
        let hit = Rect::new(area.x.saturating_add(offset), row, label.len() as u16, 1);
        state.record(hit.intersection(area), target.clone());
        let mut style = Style::new().fg(TEXT_PRIMARY);
        if state.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        spans.extend([Span::styled(label, style), Span::raw(gap)]);
    }
    spans.push(Span::styled("q Quit", Style::new().fg(TEXT_MUTED)));
    frame.render_widget(
        Line::from(spans),
        Rect::new(area.x, row, area.width, 1).intersection(area),
    );
}

fn provider_pill_cell(provider: ProviderKind) -> Cell<'static> {
    let (label, color) = match provider {
        ProviderKind::Claude => (" CLAUDE ", PILL_CLAUDE),
        ProviderKind::Codex => (" CODEX  ", PILL_CODEX),
        ProviderKind::Antigravity => ("  AGY   ", PILL_AGY),
    };
    Cell::from(label).style(
        Style::default()
            .fg(BG_SURFACE)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    )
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

fn quota_cell(used: Option<BasisPoints>, full: bool) -> Cell<'static> {
    let Some(bps) = used else {
        return Cell::from("  n/a").style(Style::default().fg(TEXT_MUTED));
    };
    let val = bps.0.min(10_000);
    let pct = val / 100;
    let text = if full {
        format!("{} {pct:>3}%", unicode_bar(val, 8))
    } else {
        format!("{pct:>3}%")
    };
    Cell::from(text).style(Style::default().fg(bps_color(val)))
}

fn unicode_bar(used_bps: u16, width: usize) -> String {
    let clamped = usize::from(used_bps.min(10_000));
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

fn compute_pooled_usage_bps(accounts: &[AccountRecord]) -> u16 {
    let mut sum: u32 = 0;
    let mut count: u32 = 0;
    for acc in accounts {
        if let Some(window) = acc
            .usage
            .as_ref()
            .and_then(|u| u.five_hour.as_ref().or(u.weekly.as_ref()))
        {
            sum += u32::from(window.used.0.min(10_000));
            count += 1;
        }
    }
    sum.checked_div(count).unwrap_or(0) as u16
}

fn format_ttl(secs: u64) -> String {
    if secs == 0 {
        "exp".to_string()
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

#[cfg(test)]
mod native_page_links {
    use super::*;
    use vapor_proto::{PoolSnapshot, ViewNode, WorkspacePage};

    #[test]
    fn only_confirmed_page_owns_the_terminal_link() {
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
        let area = Rect::new(0, 0, 64, 20);
        state.workspace = WorkspaceTab::Plugins;
        state.workspace_page = Some((page, node));
        state.terminal_links = true;
        assert!(page_hyperlink(&state, area).is_none());
        let url = "vapor://workspace/page?id=chart&plugin_id=example%2Fdata&host_id=host-1";
        state.page_link = Some(url.into());
        assert_eq!(page_hyperlink(&state, area), Some((0, 18, url)));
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
