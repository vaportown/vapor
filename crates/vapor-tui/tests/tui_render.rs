// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod support;
use std::collections::BTreeMap;
use support::checkpoint;

use base64::Engine;
use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, HostId, Lease, LeaseToken, ModelTier,
    PoolSnapshot, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
};
use vapor_tui::{
    ActivePane, GraphicsMode, TuiAction, TuiState,
    graphics::{
        SYNC_BEGIN, SYNC_END, detect_graphics_mode_from, encode_kitty_delete_all, encode_kitty_png,
        encode_osc8_link, render_capacity_gauge_pixmap, render_pool_sparkline_pixmap,
    },
    ui::{draw_frame, render_kitty_overlay},
};

const NOW: u64 = 1_700_000_000;
const FIVE_H_SECS: u64 = 18_000;
const WEEK_SECS: u64 = 604_800;

fn sample_snapshot() -> PoolSnapshot {
    let claude_ready = AccountRecord {
        facets: Default::default(),
        id: AccountId("claude-alpha".into()),
        label: "claude-alpha".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: NOW,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::from_percent(25),
                resets_at_secs: Some(NOW + 9_000),
                window_secs: FIVE_H_SECS,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints::from_percent(30),
                resets_at_secs: Some(NOW + WEEK_SECS / 2),
                window_secs: WEEK_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        }),
        active_sessions: 1,
        active_frontier_sessions: 1,
        supports_images: true,
    };

    let codex_limited = AccountRecord {
        facets: Default::default(),
        id: AccountId("codex-beta".into()),
        label: "codex-beta".into(),
        provider: ProviderKind::Codex,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Limited {
            resets_at_secs: Some(NOW + 1_800),
            reason: "5h quota reached".into(),
        },
        usage: Some(UsageSnapshot {
            observed_at_secs: NOW,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::from_percent(95),
                resets_at_secs: Some(NOW + 1_800),
                window_secs: FIVE_H_SECS,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints::from_percent(60),
                resets_at_secs: Some(NOW + WEEK_SECS / 2),
                window_secs: WEEK_SECS,
            }),
            groups: vec![],
            earned_reset_available: true,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    };

    let lease = Lease {
        token: LeaseToken(7),
        session_id: SessionId("sess-01".into()),
        host_id: HostId("hra2".into()),
        account_id: AccountId("claude-alpha".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        acquired_at_secs: NOW - 120,
        expires_at_secs: NOW + 305,
    };

    let mut metadata = BTreeMap::new();
    metadata.insert(
        "reset_url:codex-beta".to_string(),
        "https://chatgpt.com/codex/reset-claim".to_string(),
    );

    PoolSnapshot {
        generated_at_secs: NOW,
        accounts: vec![codex_limited, claude_ready],
        leases: vec![lease],
        metadata,
    }
}

fn buffer_to_string(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

// spec[verify harness.identity.not-fungible]
#[test]
fn pool_shows_the_verified_login_and_keeps_the_enrollment_selected() {
    for width in [54, 130] {
        let mut snap = sample_snapshot();
        let selected = AccountId("claude-alpha".into());
        let account = snap
            .accounts
            .iter_mut()
            .find(|row| row.id == selected)
            .unwrap();
        account.facets.insert(
            vapor_proto::NATIVE_LOGIN.into(),
            serde_json::json!({"email":"a@b.test", "plan":"max_5x", "observed_at_secs":NOW}),
        );
        let mut state = TuiState::new(snap, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|frame| draw_frame(frame, &state)).unwrap();
        let text = buffer_to_string(&terminal);
        assert!(text.contains("a@b.test"), "{text}");
        assert!(text.contains("READY"));
        assert_eq!(state.selected_account_record().unwrap().id, selected);
        state.update_snapshot(sample_snapshot());
        terminal.draw(|frame| draw_frame(frame, &state)).unwrap();
        let text = buffer_to_string(&terminal);
        assert!(!text.contains("a@b.test"));
        assert!(text.contains("claude-alpha"));
        assert_eq!(state.selected_account_record().unwrap().id, selected);
    }
}

#[test]
fn pool_distinguishes_two_harnesses_with_the_same_email() {
    for width in [54, 130] {
        let mut snap = sample_snapshot();
        for (row, id) in snap.accounts.iter_mut().zip(["work", "home"]) {
            row.id = AccountId(format!("claude:{id}"));
            row.label = id.to_owned();
            row.provider = ProviderKind::Claude;
            row.facets.insert(
                vapor_proto::NATIVE_LOGIN.into(),
                serde_json::json!({"email":"ab@example.test","observed_at_secs":NOW}),
            );
        }
        let state = TuiState::new(snap, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|frame| draw_frame(frame, &state)).unwrap();
        let text = buffer_to_string(&terminal);
        for id in ["work", "home"] {
            assert!(
                text.lines().any(|l| l.contains(id) && l.contains("ab@")),
                "{text}"
            );
        }
    }
}

#[test]
fn headless_render_with_accounts_and_sessions() {
    let backend = TestBackend::new(130, 30);
    let mut terminal = Terminal::new(backend).expect("create test terminal");

    let state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::KittyGraphics,
        "rex: 2 hosts",
        "vapord",
    );

    terminal
        .draw(|frame| draw_frame(frame, &state))
        .expect("draw frame");

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("VAPOR"), "header should show VAPOR title");
    assert!(rendered.contains("rex: 2 hosts"));
    assert!(rendered.contains("vapord"));
    assert!(rendered.contains("KITTY-GFX"));
    assert!(rendered.contains("1/2 ready"));
    assert!(rendered.contains("1 session"));
    assert!(rendered.contains("claude-alpha"));
    assert!(rendered.contains("codex-beta"));
    assert!(rendered.contains("READY"));
    assert!(rendered.contains("LIMITED"));
    assert!(rendered.contains("RESET"));
    assert!(rendered.contains("sess-01"));
    assert!(rendered.contains("hra2"));
    assert!(rendered.contains("Frontier"));
    assert!(rendered.contains("2m00s"));
    assert!(rendered.contains("j/k nav"));

    // claude-alpha must rank above codex-beta (codex-beta has 95% 5h usage -> demoted).
    let pos_claude = rendered.find("claude-alpha").expect("claude-alpha present");
    let pos_codex = rendered.find("codex-beta").expect("codex-beta present");
    assert!(
        pos_claude < pos_codex,
        "ranked pool table should list claude-alpha before demoted codex-beta"
    );
}

#[test]
fn headless_render_empty_pool_and_unicode_mode() {
    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).expect("create test terminal");

    let state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex: offline",
        "local",
    );

    terminal
        .draw(|frame| draw_frame(frame, &state))
        .expect("draw frame");

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("UNICODE"));
    assert!(rendered.contains("0/0 ready"));
    assert!(rendered.contains("No harnesses in the pool."));
    assert!(rendered.contains("No active sessions."));
}

#[test]
fn key_navigation_pane_switching_and_actions() {
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::KittyGraphics,
        "rex: mesh",
        "vapord",
    );

    assert_eq!(state.active_pane, ActivePane::Pool);
    assert_eq!(state.selected_account, 0);

    // Move down to demoted codex-beta (index 1 in ranked order).
    assert_eq!(state.handle_key(KeyCode::Char('j')), None);
    assert_eq!(state.selected_account, 1);

    // Press 'r' on codex-beta (which has earned_reset_available = true).
    assert_eq!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::OpenResetUrl(
            "https://chatgpt.com/codex/reset-claim".to_string()
        ))
    );

    // Move up back to claude-alpha (no earned reset).
    assert_eq!(state.handle_key(KeyCode::Char('k')), None);
    assert_eq!(state.selected_account, 0);
    assert_eq!(state.handle_key(KeyCode::Char('r')), None);

    // Switch pane with Tab.
    assert_eq!(state.handle_key(KeyCode::Tab), None);
    assert_eq!(state.active_pane, ActivePane::Sessions);
    assert_eq!(state.handle_key(KeyCode::Tab), None);
    assert_eq!(state.active_pane, ActivePane::Pool);

    // Probe action.
    assert_eq!(
        state.handle_key(KeyCode::Char('p')),
        Some(TuiAction::ProbeNow)
    );

    // Toggle graphics mode.
    assert_eq!(state.handle_key(KeyCode::Char('g')), None);
    assert_eq!(state.graphics_mode, GraphicsMode::UnicodeTruecolor);
    assert_eq!(state.handle_key(KeyCode::Char('g')), None);
    assert_eq!(state.graphics_mode, GraphicsMode::KittyGraphics);

    // Quit with 'q'.
    assert!(!state.should_quit);
    assert_eq!(state.handle_key(KeyCode::Char('q')), None);
    assert!(state.should_quit);
}

#[test]
fn opening_the_key_guide_hides_kitty_and_closing_restores_the_same_images() {
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::KittyGraphics,
        "Rex",
        "Local",
    );
    let area = Rect::new(0, 0, 110, 22);
    let mut view = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    view.draw(|f| draw_frame(f, &state)).unwrap();
    assert_eq!(view.backend().buffer()[(area.width - 1, 0)].symbol(), "╮");
    let overlay = render_kitty_overlay(&state, area).unwrap();
    state.handle_key(KeyCode::F(1));
    view.draw(|f| draw_frame(f, &state)).unwrap();
    assert_eq!(render_kitty_overlay(&state, area), None);
    for (w, h) in [(1, 1), (4, 2), (15, 4), (27, 5), (55, 19)] {
        let mut small = Terminal::new(TestBackend::new(w, h)).unwrap();
        small.draw(|f| draw_frame(f, &state)).unwrap();
        state.handle_key(KeyCode::End);
        small.draw(|f| draw_frame(f, &state)).unwrap();
    }
    state.handle_key(KeyCode::Esc);
    view.draw(|f| draw_frame(f, &state)).unwrap();
    assert_eq!(render_kitty_overlay(&state, area), Some(overlay));
}

#[test]
fn pool_keys_follow_the_visible_panes() {
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::End);
    assert_eq!(state.selected_account, 1);
    let mut wide = Terminal::new(TestBackend::new(160, 22)).unwrap();
    wide.draw(|f| draw_frame(f, &state)).unwrap();
    state.handle_key(KeyCode::Right);
    let page = support::checkpoint(&state, 160, "keys-pool.svg");
    assert_eq!(state.active_pane, ActivePane::Sessions);
    assert!(
        page.contains("←→ pane") && page.contains("sess-01"),
        "{page}"
    );
    state.handle_key(KeyCode::Left);
    assert_eq!(state.active_pane, ActivePane::Pool);
    assert_eq!(state.selected_account, 1);
    state.handle_key(KeyCode::Home);
    assert_eq!(state.selected_account, 0);
    let mut stacked = Terminal::new(TestBackend::new(54, 22)).unwrap();
    stacked.draw(|f| draw_frame(f, &state)).unwrap();
    state.handle_key(KeyCode::Right);
    assert_eq!(state.active_pane, ActivePane::Pool);
    state.handle_key(KeyCode::Tab);
    assert_eq!(state.active_pane, ActivePane::Sessions);
}

#[test]
fn reset_targets_only_the_focused_harness() {
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::Down);
    state.handle_key(KeyCode::Tab);
    assert_eq!(state.active_pane, ActivePane::Sessions);
    assert_eq!(state.handle_key(KeyCode::Char('r')), None);
    state.handle_key(KeyCode::Tab);
    assert!(matches!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::OpenResetUrl(_))
    ));
}

// spec[verify ui.action.gesture]
#[test]
fn a_pool_refresh_keeps_the_focused_harness_and_lease() {
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::Down);
    assert_eq!(state.selected_account_record().unwrap().label, "codex-beta");
    let mut refresh = sample_snapshot();
    for (row, used) in refresh.accounts.iter_mut().zip([10, 95]) {
        row.usage.as_mut().unwrap().five_hour.as_mut().unwrap().used =
            BasisPoints::from_percent(used);
    }
    let mut first = refresh.leases[0].clone();
    first.session_id = SessionId("sess-02".into());
    first.token = LeaseToken(8);
    refresh.leases.insert(0, first);
    state.update_snapshot(refresh);
    assert_eq!(state.selected_account, 0);
    assert_eq!(state.selected_account_record().unwrap().label, "codex-beta");
    assert_eq!(
        state.snapshot.leases[state.selected_session].session_id.0,
        "sess-01"
    );
    assert!(matches!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::OpenResetUrl(_))
    ));
}

// spec[verify ui.action.gesture]
#[test]
fn live_quota_and_lease_changes_keep_the_selected_rows() {
    use vapor_proto::PoolEvent;
    use vapor_tui::surface_feed::SurfaceProjection;

    let mut snapshot = sample_snapshot();
    for token in [8, 9] {
        let mut lease = snapshot.leases[0].clone();
        lease.token = LeaseToken(token);
        lease.session_id = SessionId(format!("sess-{token}"));
        snapshot.leases.push(lease);
    }
    let mut state = TuiState::new(snapshot, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.handle_key(KeyCode::Down);
    state.handle_key(KeyCode::Tab);
    state.handle_key(KeyCode::Down);
    let mut feed = SurfaceProjection::default();
    let mut deliver = |event: PoolEvent| {
        let frame = serde_json::json!({"kind":"event", "body":event});
        feed.receive(&mut state, &serde_json::to_vec(&frame).unwrap())
            .unwrap();
    };
    for (row, used) in sample_snapshot().accounts.into_iter().zip([10, 95]) {
        let mut usage = row.usage.unwrap();
        usage.five_hour.as_mut().unwrap().used = BasisPoints::from_percent(used);
        deliver(PoolEvent::UsageObserved {
            account_id: row.id,
            provider: row.provider,
            usage,
        });
    }
    deliver(PoolEvent::LeaseReleased {
        token: LeaseToken(7),
        session_id: SessionId("sess-01".into()),
    });
    assert_eq!(state.selected_account_record().unwrap().label, "codex-beta");
    assert_eq!(
        state.snapshot.leases[state.selected_session].token,
        LeaseToken(8)
    );
    state.handle_key(KeyCode::Tab);
    assert!(matches!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::OpenResetUrl(_))
    ));
}

// spec[verify ui.action.gesture]
#[test]
fn pool_matches_visible_controls_to_the_focused_pane() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    let ready = checkpoint(&state, 100, "pool-wide.svg");
    assert!(
        ready.contains("1/2 ready") && !ready.contains("r reset"),
        "{ready}"
    );
    state.status_message = Some("Probe complete".into());
    state.handle_key(KeyCode::Down);
    let pool = checkpoint(&state, 54, "pool-reset.svg");
    assert!(!pool.contains("Probe complete"));
    for label in [
        "claude-alpha",
        "codex-beta",
        "LIMITED",
        "RESET",
        "5%",
        "r reset",
        "sess-01",
        "2m00s",
        "q Quit",
    ] {
        assert!(pool.contains(label), "Missing {label} in {pool}");
    }
    state.handle_key(KeyCode::Tab);
    let leases = checkpoint(&state, 30, "pool-active.svg");
    for label in [
        "5h 5%▁ 7d 40%▃",
        "claude-alpha",
        "codex-beta",
        "LIMITED",
        "sess-01",
        "2m00s",
        "1 Sessions",
        "2 Pool",
        "3 Forum",
        "4 Plugins",
        "5 Missions",
        "q Quit",
    ] {
        assert!(leases.contains(label), "Missing {label} in {leases}");
    }
    assert!(!leases.contains("r reset"));
    let tabs = leases.lines().last().unwrap();
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tabs.find('5').unwrap() as u16,
        row: 21,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(state.handle_mouse(event), Some(TuiAction::LoadMissions));
}

#[test]
fn empty_pool_points_to_provider_discovery() {
    let state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    let empty = checkpoint(&state, 30, "pool-empty.svg");
    assert!(
        empty.contains("vapor harness import") && empty.contains("No active sessions."),
        "{empty}"
    );
    assert!(!empty.contains("r reset"));
}

#[test]
fn reviewed_sessions_do_not_offer_unavailable_commands() {
    use vapor_tui::sessions_view::{SessionsNavigation, SessionsPanel, SessionsTable};
    let layout = SessionsTable::shipped();
    let mut view = SessionsPanel::default();
    view.update(r#"{"kind":"offline"}"#);
    let offline = support::surface(30, "reviewed-offline.svg", |f| view.draw(f, &layout));
    assert!(!offline.contains("Status"), "{offline}");
    assert!(
        offline.contains("Reconnecting") && offline.contains("q Close"),
        "{offline}"
    );
    assert!(!offline.contains("Save") && !offline.contains("Reopen"));

    let page = serde_json::json!({"kind":"snapshot","cursor":"fixture","offset":0,"total":1,"reset":false,
        "rows":[{"id":"one","revision":"r1","name":"Review the docs","project":"Guide","status":"working","mode":"live"}]});
    view.update(&page.to_string());
    let ready = support::surface(54, "reviewed-sessions.svg", |f| view.draw(f, &layout));
    assert!(
        ready.contains("Review the docs")
            && ready.contains("Select")
            && !ready.contains("Reopen")
            && !ready.contains("Save"),
        "{ready}"
    );
    assert!(!view.key(KeyCode::Down, |_| panic!("select stays local")));
    assert!(!view.key(KeyCode::Char('s'), |_| panic!("save stays local")));
    let saved = support::surface(30, "reviewed-saved.svg", |f| view.draw(f, &layout));
    assert!(
        saved.contains("Row saved") && saved.contains("r Reopen") && saved.contains("q Close"),
        "{saved}"
    );
    assert!(!view.key(KeyCode::Char('r'), |request| {
        assert!(matches!(request, SessionsNavigation::Locate(target) if target.id == "one" && target.revision == "r1"));
        true
    }));
    let waiting = support::surface(30, "reviewed-loading.svg", |f| view.draw(f, &layout));
    assert!(
        !waiting.contains("Review the docs")
            && waiting.contains("Loading")
            && !waiting.contains("Reopen"),
        "{waiting}"
    );
    view.update(&page.to_string());
    let restored = support::surface(54, "reviewed-restored.svg", |f| view.draw(f, &layout));
    assert!(restored.contains("Saved row selected.") && restored.contains("Review the docs"));
    view.update(r#"{"kind":"unavailable"}"#);
    let withdrawn = support::surface(30, "reviewed-withdrawn.svg", |f| view.draw(f, &layout));
    assert!(
        !withdrawn.contains("Review the docs")
            && withdrawn.contains("unavailable")
            && withdrawn.contains("q Close")
    );
    view.update(&page.to_string());
    assert!(!view.key(KeyCode::Char('r'), |_| panic!(
        "a withdrawn reference cannot reopen"
    )));
    assert!(view.key(KeyCode::Char('q'), |_| false));
}

#[test]
fn reviewed_sessions_page_only_within_the_authorized_list() {
    use vapor_proto::session_views::PAGE_SIZE;
    use vapor_tui::sessions_view::{SessionsNavigation, SessionsPanel, SessionsTable};
    let layout = SessionsTable::shipped();
    let mut view = SessionsPanel::default();
    let page = |offset| {
        let rows = (offset..=PAGE_SIZE).take(PAGE_SIZE).map(|i| serde_json::json!({
            "id": format!("row-{i}"), "revision":"r1", "name":format!("Review {i}"), "status":"working","mode":"live"
        })).collect::<Vec<_>>();
        serde_json::json!({"kind":"snapshot","cursor":"fixture","offset":offset,"total":PAGE_SIZE+1,"reset":false,"rows":rows}).to_string()
    };
    view.update(&page(0));
    assert!(!view.key(KeyCode::PageUp, |_| panic!("before the first page")));
    let first = support::sized_surface(54, 12, "reviewed-first.svg", |f| view.draw(f, &layout));
    assert!(first.contains("Review 0"));
    view.key(KeyCode::PageDown, |_| {
        panic!("still reading the first batch")
    });
    let more = support::sized_surface(54, 12, "reviewed-next-screen.svg", |f| {
        view.draw(f, &layout)
    });
    assert!(
        !more.contains("Review 0") && more.contains("Review 7"),
        "{more}"
    );
    view.key(KeyCode::End, |_| panic!("End stays in this batch"));
    assert!(!view.key(KeyCode::PageDown, |request| {
        assert!(
            matches!(request, SessionsNavigation::Page(offset) if usize::from(offset) == PAGE_SIZE)
        );
        false
    }));
    let retry = support::sized_surface(54, 12, "reviewed-retry.svg", |f| view.draw(f, &layout));
    assert!(
        retry.contains("Try again")
            && retry.contains(&format!("Review {}", PAGE_SIZE - 1))
            && retry.contains("PgDn next"),
        "{retry}"
    );
    assert!(!view.key(KeyCode::PageDown, |request| {
        assert!(matches!(request, SessionsNavigation::Page(o) if usize::from(o) == PAGE_SIZE));
        true
    }));
    assert!(!view.key(KeyCode::PageDown, |_| panic!("duplicate request")));
    view.update(&page(PAGE_SIZE));
    let last = support::surface(54, "reviewed-last.svg", |f| view.draw(f, &layout));
    assert!(
        last.contains("PgUp previous") && !last.contains("PgDn next"),
        "{last}"
    );
    assert!(!view.key(KeyCode::PageDown, |_| panic!("after the last page")));
    assert!(!view.key(KeyCode::PageUp, |request| {
        assert!(matches!(request, SessionsNavigation::Page(0)));
        true
    }));
    // Reverse navigation restores the last authorized row. Another wheel
    // crosses the boundary once, and loading cannot queue a second request.
    view.update(&page(0));
    let wheel = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        row: 4,
        column: 3,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    assert!(view.mouse(
        wheel,
        |request| matches!(request,SessionsNavigation::Page(o) if usize::from(o)==PAGE_SIZE)
    ));
    assert!(!view.mouse(wheel, |_| panic!("repeated page request")));
    view.update(&page(PAGE_SIZE));
    assert!(view.mouse(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollUp,
            ..wheel
        },
        |request| {
            assert!(matches!(request, SessionsNavigation::Page(0)));
            true
        }
    ));

    // A single host page can be taller than a short terminal.
    let mut local: serde_json::Value = serde_json::from_str(&page(0)).unwrap();
    local["total"] = PAGE_SIZE.into();
    let mut local_view = SessionsPanel::default();
    local_view.update(&local.to_string());
    let mut term = Terminal::new(TestBackend::new(54, 12)).unwrap();
    term.draw(|f| local_view.draw(f, &layout)).unwrap();
    assert!(buffer_to_string(&term).contains("Review 0"));
    for _ in 0..2 {
        local_view.key(KeyCode::PageDown, |_| panic!("no next host page"));
    }
    term.draw(|f| local_view.draw(f, &layout)).unwrap();
    assert!(!buffer_to_string(&term).contains("Review 0"));
    for _ in 0..2 {
        local_view.key(KeyCode::PageUp, |_| panic!("no previous host page"));
    }
    term.draw(|f| local_view.draw(f, &layout)).unwrap();
    assert!(buffer_to_string(&term).contains("Review 0"));
}

#[test]
fn monochrome_respects_no_color_and_manual_graphics() {
    let mode = |flag, value: &str| {
        detect_graphics_mode_from(flag, |key| match key {
            "TERM" => Some("xterm-kitty".into()),
            "NO_COLOR" => Some(value.into()),
            _ => None,
        })
    };
    assert_eq!(mode(None, ""), GraphicsMode::KittyGraphics);
    for value in ["1", "0", " ", "false"] {
        assert_eq!(mode(None, value), GraphicsMode::UnicodeTruecolor);
        assert_eq!(mode(Some(false), value), GraphicsMode::UnicodeTruecolor);
        assert_eq!(mode(Some(true), value), GraphicsMode::KittyGraphics);
    }
}

// spec[verify ui.focus.navigation]
#[test]
fn monochrome_preserves_pool_selection_gauges_and_modal_scroll() {
    use ratatui::style::{Color, Modifier};
    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::UnicodeTruecolor,
        "Desk",
        "Local",
    );
    state.no_color = true;
    let capture = |state: &TuiState, width, height, name: &str| {
        support::sized_surface(width, height, name, |frame| {
            draw_frame(frame, state);
            let buffer = frame.buffer_mut();
            let cells = &buffer.content;
            assert!(
                cells
                    .iter()
                    .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
            );
            if name == "mono-pool.svg" {
                for (label, required) in [
                    ("claude-alpha", Modifier::REVERSED | Modifier::BOLD),
                    ("2 Pool", Modifier::REVERSED | Modifier::BOLD),
                    ("Harnesses", Modifier::UNDERLINED | Modifier::BOLD),
                ] {
                    assert!(
                        cells.windows(label.len()).any(|run| {
                            run.iter().all(|c| c.modifier.contains(required))
                                && run.iter().map(|c| c.symbol()).collect::<String>() == label
                        }),
                        "{label}"
                    );
                }
            } else {
                let (edge, opposite) = if name == "mono-guide.svg" {
                    (1, height - 2)
                } else {
                    (height - 2, 1)
                };
                let thumb = &buffer[(width - 1, edge)];
                assert_eq!(thumb.symbol(), "┃");
                assert!(thumb.modifier.contains(Modifier::REVERSED));
                assert_ne!(buffer[(width - 1, opposite)].symbol(), "┃");
            }
        })
    };
    let pool = capture(&state, 76, 17, "mono-pool.svg");
    assert!(
        pool.contains("████░░░░") && pool.contains("claude-alpha"),
        "{pool}"
    );
    assert!(render_kitty_overlay(&state, Rect::new(0, 0, 76, 17)).is_none());
    state.handle_key(KeyCode::Char('?'));
    let guide = capture(&state, 30, 12, "mono-guide.svg");
    assert!(
        guide.contains("Esc back") && guide.contains("PgUp/PgDn"),
        "{guide}"
    );
    state.handle_key(KeyCode::End);
    let end = capture(&state, 30, 12, "mono-guide-end.svg");
    assert!(end.contains("--no-graphics") && end != guide, "{end}");
    state.handle_key(KeyCode::Esc);
    // The dismissed guide owns buffered keys until the next painted frame.
    let mut term = Terminal::new(TestBackend::new(76, 17)).unwrap();
    term.draw(|f| draw_frame(f, &state)).unwrap();
    assert_eq!(buffer_to_string(&term), pool);
    state.handle_key(KeyCode::Char('g'));
    assert_eq!(state.graphics_mode, GraphicsMode::KittyGraphics);
    term.draw(|f| draw_frame(f, &state)).unwrap();
    assert!(buffer_to_string(&term).contains("KITTY-GFX"));
    assert!(
        term.backend()
            .buffer()
            .content
            .iter()
            .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
    );
    assert!(render_kitty_overlay(&state, Rect::new(0, 0, 76, 17)).is_some());
}

#[test]
fn kitty_detection_respects_the_terminal_that_receives_the_output() {
    let detect = |term: &str, key: &str, value: &str| {
        detect_graphics_mode_from(None, |k| match k {
            "TERM" => Some(term.into()),
            _ if k == key => Some(value.into()),
            _ => None,
        })
    };
    for term in ["xterm-kitty", "xterm-ghostty"] {
        assert_eq!(detect(term, "", ""), GraphicsMode::KittyGraphics);
    }
    for term in ["dumb", "screen-256color", "tmux-256color"] {
        assert_eq!(
            detect(term, "KITTY_WINDOW_ID", "5"),
            GraphicsMode::UnicodeTruecolor
        );
    }
    for name in ["TMUX", "STY"] {
        assert_eq!(
            detect("xterm-kitty", name, "active"),
            GraphicsMode::UnicodeTruecolor
        );
    }
}

#[test]
fn pool_pages_clamp_each_pane_and_the_wheel_in_the_header_picks_the_right_table() {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    let mut pool = sample_snapshot();
    pool.accounts = (0..42)
        .map(|i| {
            let mut row = pool.accounts[0].clone();
            row.id = AccountId(format!("demo-{i:02}"));
            row.label = format!("Row {i:02}");
            row
        })
        .collect();
    pool.leases = vec![pool.leases[0].clone(); 50];
    let mut state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "Desk", "Local");
    let mut terminal = Terminal::new(TestBackend::new(160, 22)).unwrap();
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    let rows = |term: &Terminal<TestBackend>| {
        term.backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    let first = rows(&terminal);
    assert!(first.contains("Row 00"));
    state.handle_key(KeyCode::PageDown);
    assert!(state.selected_account > 1 && state.selected_account < 20);
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    let page = rows(&terminal);
    assert!(!page.contains("Row 00"));
    assert!(page.contains(&format!("Row {:02}", state.selected_account)));
    state.handle_key(KeyCode::PageUp);
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    assert_eq!(rows(&terminal), first);
    let down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 7,
        row: 6,
        modifiers: KeyModifiers::NONE,
    };
    state.handle_mouse(down);
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    assert!(!rows(&terminal).contains("Row 00"));
    // Clicking the top row selects the row that actually scrolled into place.
    state.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 7,
        row: 5,
        ..down
    });
    assert_eq!(state.selected_account, 1);
    state.handle_key(KeyCode::End);
    assert_eq!(state.selected_account, 41);
    state.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 117,
        row: 4,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(state.selected_session, 1);
    state.handle_key(KeyCode::End);
    assert_eq!(state.selected_session, 49);
    state.handle_key(KeyCode::Home);
    assert_eq!(state.selected_session, 0);
    assert_eq!(state.selected_account, 41);
}

#[test]
fn graphics_mode_detection_respects_overrides_and_env() {
    let empty_env = |_: &str| None;
    assert_eq!(
        detect_graphics_mode_from(Some(true), empty_env),
        GraphicsMode::KittyGraphics
    );
    assert_eq!(
        detect_graphics_mode_from(Some(false), |_| Some("1".to_string())),
        GraphicsMode::UnicodeTruecolor
    );
    assert_eq!(
        detect_graphics_mode_from(None, empty_env),
        GraphicsMode::UnicodeTruecolor
    );

    for var in ["REX_SESSION", "REX_SERVER", "REX_BLOCK", "KITTY_WINDOW_ID"] {
        assert_eq!(
            detect_graphics_mode_from(None, |k| (k == var).then(|| "active".to_string())),
            GraphicsMode::KittyGraphics,
            "expected KittyGraphics when {var} is set"
        );
    }

    for term in ["ghostty", "WezTerm"] {
        assert_eq!(
            detect_graphics_mode_from(None, |k| {
                (k == "TERM_PROGRAM").then(|| term.to_string())
            }),
            GraphicsMode::KittyGraphics,
            "expected KittyGraphics for TERM_PROGRAM={term}"
        );
    }
}

#[test]
fn tiny_skia_pixmaps_and_kitty_chunking() {
    assert!(render_capacity_gauge_pixmap(0, 20, 5_000, [122, 162, 247]).is_none());
    assert!(render_pool_sparkline_pixmap(100, 0, &[1_000, 5_000]).is_none());

    // Large enough pixmap to guarantee multi-chunk (>4096 base64 bytes) Kitty PNG output.
    let gauge = render_capacity_gauge_pixmap(640, 64, 7_500, [122, 162, 247])
        .expect("gauge pixmap should render");
    assert!(gauge.data().iter().any(|&b| b != 0));

    let spark = render_pool_sparkline_pixmap(320, 64, &[1_500, 4_200, 7_800, 9_600])
        .expect("sparkline pixmap should render");
    assert!(spark.data().iter().any(|&b| b != 0));

    let seq = encode_kitty_png(42, &gauge, 20, 2).expect("encode kitty png");
    let chunks: Vec<&str> = seq.split("\x1b\\").filter(|s| !s.is_empty()).collect();
    assert!(!chunks.is_empty());

    // Verify first chunk header and base64 payload lengths.
    assert!(
        chunks[0].starts_with("\x1b_Ga=T,f=100,i=42,c=20,r=2,C=1,q=2,m="),
        "first chunk header mismatch: {}",
        &chunks[0][..chunks[0].len().min(60)]
    );

    let mut reassembled_b64 = String::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        let (header, payload) = chunk
            .split_once(';')
            .expect("chunk must have ';' separator");
        assert!(payload.len() <= 4096, "chunk payload exceeded 4096 bytes");
        let is_last = idx + 1 == chunks.len();
        if is_last {
            assert!(header.ends_with("m=0"), "last chunk must end with m=0");
        } else {
            assert!(header.ends_with("m=1"), "non-last chunk must end with m=1");
        }
        reassembled_b64.push_str(payload);
    }

    // Reassembled base64 must decode to a valid PNG signature.
    let decoded_png = base64::engine::general_purpose::STANDARD
        .decode(&reassembled_b64)
        .expect("valid base64");
    assert_eq!(&decoded_png[..8], b"\x89PNG\r\n\x1a\n");

    // Verify multi-chunk case explicitly with a noisy/rich sparkline or larger image if gauge compressed small.
    let big_spark = render_pool_sparkline_pixmap(
        900,
        140,
        &(0..40)
            .map(|i| ((i * 733) % 10_000) as u16)
            .collect::<Vec<_>>(),
    )
    .expect("large sparkline");
    let big_seq = encode_kitty_png(99, &big_spark, 40, 4).expect("encode large kitty png");
    let big_chunks: Vec<&str> = big_seq.split("\x1b\\").filter(|s| !s.is_empty()).collect();
    assert!(
        big_chunks.len() > 1,
        "expected multi-chunk Kitty Graphics output, got {} chunk(s)",
        big_chunks.len()
    );
    assert!(big_chunks[0].contains("m=1;"));
    assert!(big_chunks.last().unwrap().contains("m=0;"));

    assert_eq!(encode_kitty_delete_all(), "\x1b_Ga=d,d=A,q=2\x1b\\");
}

#[test]
fn dec_2026_osc8_and_kitty_overlay() {
    assert_eq!(SYNC_BEGIN, "\x1b[?2026h");
    assert_eq!(SYNC_END, "\x1b[?2026l");
    assert_eq!(
        encode_osc8_link("https://claude.ai/settings/usage", "Usage"),
        "\x1b]8;;https://claude.ai/settings/usage\x1b\\Usage\x1b]8;;\x1b\\"
    );

    let mut state = TuiState::new(
        sample_snapshot(),
        GraphicsMode::KittyGraphics,
        "rex: mesh",
        "vapord",
    );
    let area = Rect::new(0, 0, 120, 30);
    let overlay = render_kitty_overlay(&state, area).expect("overlay emitted in KittyGraphics");
    assert!(overlay.starts_with("\x1b[s\x1b["));
    assert!(overlay.contains(",c=20,r=1,C=1,q=2,m="));
    assert!(overlay.ends_with("\x1b[u"));

    state.graphics_mode = GraphicsMode::UnicodeTruecolor;
    assert!(render_kitty_overlay(&state, area).is_none());
}

#[test]
fn trail_runway_tracks_selected_account_meter_evidence() {
    let mut snapshot = sample_snapshot();
    let account = &mut snapshot.accounts[0];
    assert_eq!(vapor_tui::ui::account_runway(account), "runway unknown");
    account.facets.insert(
        "vapor-trail-runway".into(),
        serde_json::json!({"bucket":"weekly","hours":[1.5,3.7],"reset_first":false}),
    );
    assert_eq!(
        vapor_tui::ui::account_runway(account),
        "weekly meter · 1.5–3.7h at recent pace"
    );
    account.facets.get_mut("vapor-trail-runway").unwrap()["reset_first"] = true.into();
    assert_eq!(
        vapor_tui::ui::account_runway(account),
        "weekly meter resets before projected exhaustion"
    );
}

#[path = "documents/new_mission.rs"]
mod new_mission;

// spec[verify ui.stats.compact]
#[test]
fn compact_pool_gauges_compare_each_observed_window_without_color() {
    for (short, week, expected, weekly) in [
        (Some(0), Some(0), "100%█", "100%█"),
        (Some(10_000), Some(9_999), "0%·", "<1%▁"),
        (Some(2_500), Some(7_500), "75%▆", "25%▂"),
        (Some(9_999), None, "<1%▁", "n/a"),
        (None, None, "n/a", "n/a"),
    ] {
        let mut pool = sample_snapshot();
        pool.accounts.remove(0);
        pool.accounts[0].provider = ProviderKind::Antigravity;
        let usage = pool.accounts[0].usage.as_mut().unwrap();
        for (meter, reading) in [(&mut usage.five_hour, short), (&mut usage.weekly, week)] {
            let window = meter.as_mut().unwrap();
            if let Some(used) = reading {
                window.used = BasisPoints(used);
            } else {
                window.resets_at_secs = Some(NOW);
            }
        }
        let mut state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
        state.no_color = true;
        for width in [27, 28, 29, 30, 31, 40, 41, 51, 52, 54, 58, 66, 87] {
            state.set_terminal_width(width);
            let mut view = Terminal::new(TestBackend::new(width, 24)).unwrap();
            view.draw(|frame| draw_frame(frame, &state)).unwrap();
            let screen = buffer_to_string(&view);
            let row = screen
                .lines()
                .find(|r| {
                    if width < 52 {
                        r.contains("5h") && r.contains("7d")
                    } else {
                        r.contains("claude-alpha")
                    }
                })
                .unwrap_or_else(|| panic!("{width}\n{screen}"));
            if width < 41 {
                assert!(row.contains("Antigravity"), "{row}");
            }
            let mut readings = row;
            for gauge in [expected, weekly] {
                let value = if width >= 52 && gauge == "100%█" {
                    "100%"
                } else {
                    gauge
                };
                readings = readings
                    .split_once(value)
                    .unwrap_or_else(|| panic!("{width} {value}\n{screen}"))
                    .1;
            }
            assert!(!row.contains("n/a·") && !row.contains("n/a▁"));
        }
    }
}

#[test]
fn the_pool_shows_what_is_left_without_counting_expired_or_missing_windows() {
    let mut snapshot = sample_snapshot();
    let state = TuiState::new(
        snapshot.clone(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    for (width, height) in [(30, 21), (54, 24), (132, 30)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw_frame(f, &state)).unwrap();
        let screen = buffer_to_string(&terminal);
        for label in ["left", "75%", "70%"] {
            assert!(screen.contains(label), "{label} at {width}: {screen}");
        }
        assert!(!screen.contains("95%"));
    }
    let observed = snapshot.generated_at_secs;
    let usage = snapshot.accounts[0].usage.as_mut().unwrap();
    usage.five_hour.as_mut().unwrap().used = BasisPoints(9999);
    usage.weekly.as_mut().unwrap().resets_at_secs = Some(observed);
    snapshot.accounts[1]
        .usage
        .as_mut()
        .unwrap()
        .observed_at_secs = observed + 1;
    let state = TuiState::new(snapshot, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    let mut terminal = Terminal::new(TestBackend::new(54, 30)).unwrap();
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    let screen = buffer_to_string(&terminal);
    let expired = screen.lines().find(|s| s.contains("codex-beta")).unwrap();
    assert!(
        expired.contains("<1%") && expired.contains("n/a"),
        "{expired}"
    );
    let future = screen.lines().find(|s| s.contains("claude-alpha")).unwrap();
    assert_eq!(future.matches("n/a").count(), 2, "{future}");
    assert!(!future.contains('%'), "{future}");
}

// spec[verify harness.provider.grouping-everywhere]
#[test]
fn pool_draws_the_provider_in_the_same_two_cells_as_its_text_fallback() {
    let mut snapshot = sample_snapshot();
    let mut third = snapshot.accounts[1].clone();
    third.id = AccountId("third".into());
    third.label = "Lab".into();
    third.provider = ProviderKind::Antigravity;
    snapshot.accounts.push(third);
    let mut state = TuiState::new(snapshot, GraphicsMode::KittyGraphics, "Rex", "Local");
    for width in [30, 52, 54, 58, 65, 66, 80, 132, 162] {
        let area = Rect::new(0, 0, width, 30);
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|f| draw_frame(f, &state)).unwrap();
        let overlay = render_kitty_overlay(&state, area).expect("visible provider artwork");
        let cells = terminal.backend().buffer();
        let mut marks = 0;
        for y in 0..area.height {
            for x in 0..width - 1 {
                let pair = (cells[(x, y)].symbol(), cells[(x + 1, y)].symbol());
                if matches!(pair, ("*", " ") | (">", "_") | ("/", "\\")) {
                    let cursor = format!("\x1b[{};{}H\x1b_G", y + 1, x + 1);
                    assert!(
                        overlay.contains(&cursor),
                        "icon at {x},{y} in {width} columns"
                    );
                    marks += 1;
                }
            }
        }
        assert_eq!(marks, 4, "three harnesses and one active session");
        assert_eq!(overlay.matches("c=2,r=1,").count(), marks);
    }
    state.update_snapshot(PoolSnapshot::default());
    let mut terminal = Terminal::new(TestBackend::new(30, 20)).unwrap();
    terminal.draw(|f| draw_frame(f, &state)).unwrap();
    assert!(render_kitty_overlay(&state, Rect::new(0, 0, 30, 20)).is_none());
}

// spec[verify harness.provider.grouping-everywhere]
#[test]
fn side_panel_identifies_clients_at_every_width_without_a_special_font() {
    let mut pool = sample_snapshot();
    let mut agy = pool.accounts[1].clone();
    agy.provider = ProviderKind::Antigravity;
    agy.id = AccountId("third".into());
    agy.label = "Lab".into();
    pool.accounts[0].label = "Office".into();
    pool.accounts[1].label = "Home".into();
    pool.accounts.push(agy);
    let state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    let compact = support::sized_surface(54, 30, "side-pool.svg", |f| draw_frame(f, &state));
    for width in [54, 30, 44, 56, 90, 130, 162] {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|f| draw_frame(f, &state)).unwrap();
        let screen = buffer_to_string(&terminal);
        if width == 54 {
            assert_eq!(screen, compact);
        }
        for (label, icon, name) in [
            ("Home", "*", "Claude Code"),
            ("Office", ">_", "Codex"),
            ("Lab", "/\\", "Antigravity"),
        ] {
            let line = screen.lines().find(|line| line.contains(label)).unwrap();
            assert!(line.contains(icon), "Missing {icon} in {screen}");
            if width >= 54 {
                assert!(line.contains(name), "Missing {name} in {screen}");
            }
        }
        assert!(
            screen.contains("LIMITED") && screen.contains("q Quit"),
            "{screen}"
        );
    }
}

// spec[verify ui.action.gesture] spec[verify harness.provider.grouping-everywhere]
#[test]
fn side_panel_keeps_harnesses_grouped_and_pool_clicks_local_to_the_painted_table() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mut pool = sample_snapshot();
    let mut second = pool.accounts[0].clone();
    second.id = AccountId("other".into());
    second.label = "Other".into();
    second.provider = ProviderKind::Claude;
    second.readiness = AccountReadiness::SignedOut;
    pool.accounts.push(second);
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    let ranked = state.ranked_accounts();
    assert_eq!(
        ranked
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        ["claude-alpha", "Other", "codex-beta"]
    );
    let mut terminal = Terminal::new(TestBackend::new(54, 30)).unwrap();
    terminal.draw(|frame| draw_frame(frame, &state)).unwrap();
    let pane = buffer_to_string(&terminal);
    let click = |name: &str| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        row: pane.lines().position(|line| line.contains(name)).unwrap() as u16,
        column: 5,
        modifiers: KeyModifiers::NONE,
    };
    let selected = click("codex-beta");
    assert_eq!(
        state.handle_mouse(MouseEvent {
            modifiers: KeyModifiers::ALT,
            ..selected
        }),
        None
    );
    assert_eq!(state.selected_account, 0);
    assert_eq!(state.handle_mouse(selected), None);
    assert_eq!(state.selected_account_record().unwrap().label, "codex-beta");
    assert_eq!(
        state.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..selected
        }),
        None
    );
    assert_eq!(state.selected_account_record().unwrap().label, "Other");
    assert_eq!(state.handle_mouse(click("sess-01")), None);
    assert_eq!(state.active_pane, ActivePane::Sessions);
    assert_eq!(state.handle_key(KeyCode::Char('r')), None);
    pool.accounts.remove(0);
    state.update_snapshot(pool);
    assert_eq!(state.handle_mouse(selected), None);
    assert_eq!(state.active_pane, ActivePane::Sessions);
}

// spec[verify harness.provider.grouping-everywhere]
#[test]
fn side_panel_keeps_personal_and_work_harnesses_distinct_at_52_columns() {
    let mut pool = sample_snapshot();
    pool.accounts[1].label = "Claude personal".into();
    pool.accounts[1].id = AccountId("claude-personal".into());
    pool.leases[0].account_id = pool.accounts[1].id.clone();
    let mut work = pool.accounts[1].clone();
    work.label = "Claude work".into();
    work.id = AccountId("claude-work".into());
    pool.accounts.push(work);
    let mut state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    for width in [52, 54, 58, 62] {
        state.set_terminal_width(width);
        let mut view = Terminal::new(TestBackend::new(width, 24)).unwrap();
        view.draw(|frame| draw_frame(frame, &state)).unwrap();
        let text = buffer_to_string(&view);
        for name in [
            "Claude personal",
            "Claude work",
            "claude-personal",
            "LIMITED",
            "5h",
            "7d",
        ] {
            assert!(
                text.contains(name),
                "Missing {name} at {width} columns in {text}"
            );
        }
    }
}

// spec[verify harness.provider.grouping-everywhere]
#[test]
fn pool_keeps_names_and_columns_when_another_login_signs_out() {
    let mut pool = sample_snapshot();
    pool.accounts[1].label = "Claude personal".into();
    pool.accounts[1].id = AccountId("claude-personal".into());
    pool.leases[0].account_id = pool.accounts[1].id.clone();
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    for width in [
        29, 30, 33, 34, 35, 39, 40, 41, 44, 45, 46, 47, 52, 54, 58, 63, 65, 66, 72, 88, 155, 157,
        162,
    ] {
        state.set_terminal_width(width);
        let mut view = Terminal::new(TestBackend::new(width, 24)).unwrap();
        let mut first = None;
        for signed_out in [false, true, false] {
            let mut update = pool.clone();
            if signed_out {
                update.accounts[0].readiness = AccountReadiness::SignedOut;
            }
            state.update_snapshot(update);
            view.draw(|frame| draw_frame(frame, &state)).unwrap();
            let text = buffer_to_string(&view);
            let row = text
                .lines()
                .find(|s| s.contains("Claude personal"))
                .unwrap_or_else(|| panic!("Harness name clipped at {width} columns\n{text}"));
            assert!(text.contains("claude-personal"), "{width} columns\n{text}");
            assert!(text.contains("2m00s"), "{width} columns\n{text}");
            if signed_out {
                let unavailable = text.lines().find(|s| s.contains("codex-beta")).unwrap();
                assert!(
                    unavailable.contains("SIGNED OUT"),
                    "{width} columns\n{text}"
                );
                if width >= 52 {
                    assert_eq!(unavailable.matches("n/a").count(), 2, "{unavailable}");
                }
            }
            let positions = (
                row.find("Claude personal"),
                row.find("READY"),
                row.find("75%"),
            );
            assert_eq!(
                *first.get_or_insert(positions),
                positions,
                "{width} columns\n{text}"
            );
        }
    }
}

// spec[verify ui.action.gesture]
#[test]
fn pool_withholds_reset_hints_and_shortcuts_for_an_unavailable_reading() {
    let pool = sample_snapshot();
    for width in [30, 52, 58, 100] {
        for (readiness, observed) in [
            (AccountReadiness::SignedOut, NOW),
            (pool.accounts[0].readiness.clone(), 0),
            (pool.accounts[0].readiness.clone(), NOW + 1),
        ] {
            let mut state =
                TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
            state.set_terminal_width(width);
            state.handle_key(KeyCode::Down);
            let mut view = Terminal::new(TestBackend::new(width, 26)).unwrap();
            view.draw(|f| draw_frame(f, &state)).unwrap();
            let mut newer = pool.clone();
            newer.accounts[0].readiness = readiness;
            newer.accounts[0].usage.as_mut().unwrap().observed_at_secs = observed;
            state.update_snapshot(newer);
            assert_eq!(state.selected_account_record().unwrap().label, "codex-beta");
            assert_eq!(state.handle_key(KeyCode::Char('r')), None);
            assert!(state.status_message.is_none());
            let text = if width == 58 && observed == NOW {
                let capture = checkpoint(&state, width, "pool-signed-out.svg");
                assert!(
                    capture.contains("SIGNED OUT") && capture.matches("n/a").count() == 2,
                    "{capture}"
                );
                capture
            } else {
                view.draw(|f| draw_frame(f, &state)).unwrap();
                buffer_to_string(&view)
            };
            assert!(
                !text.contains("RESET") && !text.contains("r reset"),
                "{text}"
            );
            state.update_snapshot(pool.clone());
            view.draw(|f| draw_frame(f, &state)).unwrap();
            assert!(matches!(
                state.handle_key(KeyCode::Char('r')),
                Some(TuiAction::OpenResetUrl(_))
            ));
        }
    }
}

// spec[verify ui.action.gesture]
#[test]
fn compact_pool_follows_the_selected_session_across_a_resize_and_expiry() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mut pool = sample_snapshot();
    let mut second = pool.leases[0].clone();
    second.session_id = SessionId("sess-02".into());
    second.token = LeaseToken(8);
    second.acquired_at_secs = NOW - 47;
    second.expires_at_secs = NOW + 47;
    pool.leases.push(second);
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    let render = |state: &mut TuiState, width| {
        state.set_terminal_width(width);
        let mut view = Terminal::new(TestBackend::new(width, 24)).unwrap();
        view.draw(|f| draw_frame(f, state)).unwrap();
        buffer_to_string(&view)
    };
    let click = |screen: &str, name, column| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        row: screen.lines().position(|line| line.contains(name)).unwrap() as u16,
        column,
        modifiers: KeyModifiers::NONE,
    };
    let narrow = render(&mut state, 30);
    assert!(narrow.contains("Age 2m00s"), "{narrow}");
    state.handle_mouse(click(&narrow, "sess-02", 0));
    assert_eq!(state.active_pane, ActivePane::Sessions);
    let focused = render(&mut state, 30);
    assert!(
        focused.contains("Age 47s") && !focused.contains("2m00s"),
        "{focused}"
    );
    let wide = render(&mut state, 66);
    assert!(
        wide.lines()
            .any(|s| s.contains("sess-02") && s.contains("47s")),
        "{wide}"
    );
    state.handle_mouse(click(&wide, "codex-beta", 0));
    assert_eq!(state.active_pane, ActivePane::Sessions);
    state.handle_mouse(click(&wide, "codex-beta", 1));
    assert_eq!(state.active_pane, ActivePane::Pool);
    pool.generated_at_secs += 48;
    state.update_snapshot(pool.clone());
    let expired = render(&mut state, 33);
    assert!(expired.contains("Age n/a"), "{expired}");
    pool.leases.clear();
    state.update_snapshot(pool);
    let empty = render(&mut state, 30);
    assert!(
        empty.contains("No active sessions.") && !empty.contains("Age"),
        "{empty}"
    );
}

// spec[verify ui.action.gesture]
#[test]
fn pool_distinguishes_neighboring_vapor_sessions_and_keeps_the_selected_id() {
    let mut pool = sample_snapshot();
    pool.leases[0].session_id = SessionId("vapor-31415-1700000000".into());
    for (token, id) in [(8, "vapor-31416-1700000000"), (9, "vapor-qa")] {
        let mut lease = pool.leases[0].clone();
        lease.session_id = SessionId(id.into());
        lease.token = LeaseToken(token);
        pool.leases.push(lease);
    }
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.handle_key(KeyCode::Tab);
    state.handle_key(KeyCode::Down);
    for width in [29, 30, 34, 46, 54, 66, 100, 160] {
        state.set_terminal_width(width);
        pool.leases.rotate_left(1);
        state.update_snapshot(pool.clone());
        let text = if width == 30 {
            checkpoint(&state, width, "pool-session-ids.svg")
        } else {
            let mut view = Terminal::new(TestBackend::new(width, 24)).unwrap();
            view.draw(|frame| draw_frame(frame, &state)).unwrap();
            buffer_to_string(&view)
        };
        let sessions = text.split_once("Active sessions").unwrap().1;
        for id in ["31415", "31416", "vapor-qa"] {
            assert!(
                sessions
                    .lines()
                    .any(|row| row.contains(id) && row.contains("claude-alpha")),
                "{text}"
            );
        }
        assert!(
            sessions.contains("vapor-31416-1700000000") && sessions.contains("2m00s"),
            "{text}"
        );
    }
}

// spec[verify ui.action.gesture]
#[test]
fn inactive_pool_details_use_the_text_color_in_both_panes() {
    let mut pool = sample_snapshot();
    pool.leases[0].session_id = SessionId("vapor-31415-1700000000".into());
    let mut state = TuiState::new(pool, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.set_terminal_width(30);
    let mut view = Terminal::new(TestBackend::new(30, 24)).unwrap();
    let [r, g, b] = vapor_proto::surface::MUTED.rgb;
    for details in [&["Age", "vapor-31415"][..], &["5h 75%"]] {
        view.draw(|frame| draw_frame(frame, &state)).unwrap();
        let text = buffer_to_string(&view);
        for &detail in details {
            let (x, y) = text
                .lines()
                .enumerate()
                .find_map(|(y, row)| {
                    let (before, _) = row.split_once(detail)?;
                    Some((before.chars().count() as u16, y as u16))
                })
                .unwrap();
            assert_eq!(
                view.backend().buffer()[(x, y)].fg,
                ratatui::style::Color::Rgb(r, g, b),
                "{detail}"
            );
        }
        state.handle_key(KeyCode::Tab);
    }
}

// spec[verify ui.action.gesture]
#[test]
fn live_pool_ages_from_the_host_snapshot_while_the_feed_stays_connected() {
    use std::time::{Duration, Instant};
    use vapor_proto::PoolEvent;
    use vapor_tui::surface_feed::{SurfaceProjection, SurfaceUpdate};

    let start = Instant::now();
    let mut feed = SurfaceProjection::default();
    let pool = sample_snapshot();
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.handle_key(KeyCode::Down);
    let mut view = Terminal::new(TestBackend::new(54, 24)).unwrap();
    let mut paint = |state: &mut TuiState, elapsed| {
        state.advance_pool_clock(start + Duration::from_secs(elapsed));
        view.draw(|f| draw_frame(f, state)).unwrap();
        buffer_to_string(&view)
    };
    let mut push = |state: &mut TuiState, sequence, event: PoolEvent| {
        let frame = serde_json::json!({"kind":"event", "sequence": sequence, "body":event});
        assert_eq!(
            feed.receive(state, &serde_json::to_vec(&frame).unwrap())
                .unwrap(),
            SurfaceUpdate::Applied
        );
    };
    assert!(paint(&mut state, 0).contains("2m00s"));
    let mut account = pool.accounts[0].clone();
    let mut usage = account.usage.clone().unwrap();
    usage.observed_at_secs = NOW + 1;
    usage.five_hour.as_mut().unwrap().used = BasisPoints::from_percent(29);
    usage.weekly.as_mut().unwrap().resets_at_secs = Some(NOW + 3);
    push(
        &mut state,
        1,
        PoolEvent::UsageObserved {
            account_id: account.id.clone(),
            provider: account.provider,
            usage: usage.clone(),
        },
    );
    let live = paint(&mut state, 1);
    assert!(
        live.contains("71%") && live.contains("2m01s") && live.contains("r reset"),
        "{live}"
    );
    assert!(matches!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::OpenResetUrl(_))
    ));
    let expired = paint(&mut state, 3);
    let row = expired.lines().find(|s| s.contains("codex-beta")).unwrap();
    assert!(row.contains("71%") && row.contains("n/a"), "{expired}");

    usage.observed_at_secs = NOW + 3600;
    account.usage = Some(usage);
    push(&mut state, 2, PoolEvent::AccountUpdated(account));
    let future = paint(&mut state, 4);
    assert!(
        !future.contains("r reset") && !future.contains("71%") && future.contains("2m04s"),
        "{future}"
    );
    assert_eq!(state.handle_key(KeyCode::Char('r')), None);
    assert_eq!(state.snapshot.generated_at_secs, NOW);

    let mut fresh = pool;
    fresh.generated_at_secs = NOW + 5;
    push(&mut state, 3, PoolEvent::Snapshot(fresh));
    let resumed = paint(&mut state, 5);
    assert!(
        resumed.contains("2m05s") && resumed.contains("r reset"),
        "{resumed}"
    );
    assert!(paint(&mut state, 6).contains("2m06s"));
    assert!(paint(&mut state, 5).contains("2m06s"));

    let mut undated = state.snapshot.clone();
    undated.generated_at_secs = 0;
    state.update_snapshot(undated);
    paint(&mut state, 7);
    assert!(!paint(&mut state, NOW + 10).contains("r reset"));
    assert_eq!(state.handle_key(KeyCode::Char('r')), None);
}

// spec[verify ui.action.gesture]
#[test]
fn connected_pool_does_not_call_a_silent_renewal_expired() {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let mut pool = sample_snapshot();
    pool.leases[0].acquired_at_secs = NOW;
    pool.leases[0].expires_at_secs = NOW + 300;
    let mut state = TuiState::new(pool.clone(), GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.handle_key(KeyCode::Tab);
    let paint = |state: &mut TuiState, width, elapsed| {
        state.advance_pool_clock(start + Duration::from_secs(elapsed));
        state.set_terminal_width(width);
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        term.draw(|f| draw_frame(f, state)).unwrap();
        buffer_to_string(&term)
    };

    paint(&mut state, 30, 0);
    // A working wrapper renews several times without a feed event.
    let crossed = paint(&mut state, 30, 301);
    assert!(
        !crossed.contains("exp") && crossed.contains("Age 5m01s"),
        "{crossed}"
    );
    pool.generated_at_secs = NOW + 302;
    pool.leases[0].expires_at_secs = NOW + 600;
    state.update_snapshot(pool.clone());
    let renewed = paint(&mut state, 70, 302);
    assert!(
        renewed
            .lines()
            .any(|s| s.contains("sess-01") && s.contains("5m02s")),
        "{renewed}"
    );
    for (acquired, expected) in [
        (0, "n/a"),
        (NOW + 310, "n/a"),
        (NOW + 302, "0s"),
        (NOW + 299, "3s"),
        (NOW - 3298, "1h00m"),
        (NOW - 86_100, "1d"),
        (1, ">9999d"),
    ] {
        pool.leases[0].acquired_at_secs = acquired;
        state.update_snapshot(pool.clone());
        let text = paint(&mut state, 30, 302);
        assert!(text.contains(&format!("Age {expected}")), "{text}");
    }
}
