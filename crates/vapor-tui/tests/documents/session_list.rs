// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Find a session in the list, then read its full text in detail.
use super::{bind_summary, compact_sessions, host_session, session_frame, support, task};
use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend};
use support::checkpoint;
use vapor_proto::{AttentionKind, PoolSnapshot, TaskAttention};
use vapor_tui::{GraphicsMode, TuiAction, TuiState, ui};

#[test]
fn find_session_then_recover_from_empty_search() {
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    let mut waiting = task("b", "Search receipts", "waiting");
    waiting.attention = Some(TaskAttention {
        kind: AttentionKind::Permission,
        message: "Approve the search".into(),
        since_secs: 19,
    });
    state.update_tasks(vec![task("a", "Review sidebar", "working"), waiting]);
    state.handle_key(KeyCode::Char('1'));
    let regular = checkpoint(&state, 110, "regular.svg");
    assert!(regular.contains("Session detail"));
    // A missing heading must fail. Restrict the search to the list so text
    // in the selected session's detail cannot satisfy the ordering check.
    let list_row = |label: &str| {
        regular
            .lines()
            .filter_map(|line| line.split('│').nth(1))
            .position(|row| row.contains(label))
            .unwrap_or_else(|| panic!("missing {label} in the session list"))
    };
    assert!(list_row("Needs you") < list_row("Search receipts"));
    assert!(list_row("Search receipts") < list_row("Working"));
    assert!(list_row("Working") < list_row("Review sidebar"));
    state.handle_key(KeyCode::Char('/'));
    for c in "terminal receipts".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    assert_eq!(state.selected_task().unwrap().id, "b");
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Enter);
    let compact = checkpoint(&state, 54, "compact.svg");
    assert!(
        compact.contains("Approval · Read the search results"),
        "{compact}"
    );
    assert!(!compact.contains("Approve the search"));
    assert!(compact.contains("Check the session browser on two screens."));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('z'));
    state.handle_key(KeyCode::Enter);
    assert!(checkpoint(&state, 54, "empty.svg").contains("No matching sessions"));
    state.handle_key(KeyCode::Esc);
    let recovered = checkpoint(&state, 54, "recovered.svg");
    assert!(recovered.contains("Review sidebar"));
    assert!(recovered.contains("Search receipts"));
    state.handle_key(KeyCode::Char('n'));
    for c in "Build".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch("Build".into()))
    );
    // A failed dispatch retains the editable prompt and never retries on a refresh.
    assert_eq!(state.draft, "Build");
    state.handle_key(KeyCode::Esc);
}

// spec[verify ui.terminal.responsive] spec[verify session.grid.activity]
#[test]
fn session_preview_marks_only_clipped_text_and_keeps_the_full_reader() {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    use ratatui::{
        layout::Rect,
        style::{Color, Modifier},
    };
    let mut work = host_session("studio");
    work.title = "Review checkout across devices".to_string();
    work.headline = "Reading files".into();
    bind_summary(&mut work);
    let mut state = compact_sessions(vec![task("a", "Check quantities", "working"), work]);
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    let rows = serde_json::from_value(serde_json::json!({
        "host_id":"studio", "sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":1,"title":"Latest comparison","summary":"Compare two browsers."},
            "latest_turn":{"turn":1,"exchange_id":"a","summary":"Testing one cart in two tabs."},
            "pending_from":2,
            "pending_turn":{"turn":2,"exchange_id":"b","request":"Compare totals.","response":"Checking whether both tabs agree."}
        }]
    })).unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows)));
    state.set_terminal_width(104);
    let grid = support::sized_surface(104, 24, "preview-grid.svg", |f| ui::draw_frame(f, &state));
    for label in [
        ">_ Review checkout across dev…",
        "✦ Testing one cart in two ta…",
        "Checking whether both tabs…",
        "Reading files      terminal",
    ] {
        assert!(grid.contains(label), "Missing {label} in {grid}");
    }
    let marks = ui::render_kitty_overlay(&state, Rect::new(0, 0, 104, 24)).unwrap();
    assert_eq!(marks.matches("c=2,r=1,").count(), 2);
    assert!(marks.contains("\x1b[6;2H") && marks.contains("\x1b[6;32H"));
    state.handle_key(KeyCode::Right);
    assert_eq!(state.selected_task().unwrap().id, "shared");
    state.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 60,
        row: 7,
        modifiers: KeyModifiers::NONE,
    });
    let mut view = Terminal::new(TestBackend::new(104, 24)).unwrap();
    view.draw(|f| ui::draw_frame(f, &state)).unwrap();
    let buffer = view.backend().buffer();
    let [r, g, b] = vapor_proto::surface::SELECTION.rgb;
    for y in [5, 7, 8] {
        let cell = &buffer[(60, y)];
        assert_eq!(cell.symbol(), "…");
        assert_eq!(cell.bg, Color::Rgb(r, g, b));
        assert!(cell.modifier.contains(Modifier::UNDERLINED));
    }
    assert!(buffer[(60, 5)].modifier.contains(Modifier::BOLD));
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 54, "preview-detail.svg");
    for text in [
        "Review checkout across devices",
        "Testing one cart in two tabs.",
        "Checking whether both tabs agree.",
    ] {
        assert!(detail.contains(text), "Missing {text} in {detail}");
    }
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.selected_task().unwrap().id, "shared");
    assert!(session_frame(&state).contains("Testing one cart in two tabs."));
}

// spec[verify session.activity.tools-summarized] spec[verify session.live.freshness]
#[test]
fn local_commands_stay_with_the_selected_working_turn() {
    let mut row = host_session("studio");
    row.title = "Check the release".into();
    row.headline = "Running commands".into();
    row.pid = Some(48);
    row.account_id = Some(vapor_proto::AccountId("codex:fixture".into()));
    row.facets.insert(vapor_proto::NATIVE_SESSION_FACET.into(), serde_json::json!({
        "provider":"codex","id":"11111111-2222-4333-8444-555555555555","account_id":"codex:fixture"
    }));
    let mut state = compact_sessions(vec![row.clone()]);
    // The task carries a host path. Its local profile needs a drive on Windows.
    let profile = std::path::absolute("fixture").unwrap();
    state.update_snapshot(serde_json::from_value(serde_json::json!({
        "generated_at_secs":21,"metadata":{},
        "accounts":[{"id":"codex:fixture","label":"Local","provider":"codex","config_dir":profile,
            "readiness":"ready","active_sessions":1,"active_frontier_sessions":1,"supports_images":true}],
        "leases":[{"account_id":"codex:fixture","host_id":"studio","provider":"codex","token":7,
            "session_id":"wrapper","tier":"frontier","acquired_at_secs":12,"expires_at_secs":45}]
    })).unwrap());
    state.set_terminal_width(110);
    let read = state.begin_tool_read("studio").unwrap();
    assert_eq!(read.profile, profile);
    state.finish_tool_read(&read, Some(2));
    let wide = checkpoint(&state, 110, "local-command-count.svg");
    assert_eq!(wide.matches("Running commands ×2").count(), 2, "{wide}");
    assert!(!wide.contains("fixture") && !wide.contains("11111111-"));
    state.set_terminal_width(30);
    state.handle_key(KeyCode::Enter);
    let narrow = state.begin_tool_read("studio").unwrap();
    state.finish_tool_read(&narrow, Some(2));
    let detail = checkpoint(&state, 30, "local-command-detail.svg");
    assert!(detail.contains("Running commands ×2"), "{detail}");
    let mut idle = row.clone();
    idle.state = vapor_proto::TaskState::Idle;
    state.update_tasks(vec![idle]);
    state.update_tasks(vec![row]);
    state.finish_tool_read(&narrow, Some(2));
    let resumed = checkpoint(&state, 30, "local-command-new-turn.svg");
    assert!(
        resumed.contains("Running commands") && !resumed.contains('×'),
        "{resumed}"
    );
}

// spec[verify session.timeline.chapter-reader]
#[test]
fn a_short_expanded_chapter_keeps_both_directions_and_the_current_turn() {
    use super::{
        chapter_response, chapter_session, click_label, scrolling::screen, start_chapters,
    };
    use KeyCode::{Enter, Left, Right};
    use serde_json::json;
    for middle in [false, true] {
        let (mut state, _) = chapter_session();
        state.set_terminal_width(30);
        let mut history = chapter_response();
        if middle {
            history["chapters"].as_array_mut().unwrap().push(json!({
                "first_turn":5,"last_turn":5,"title":"Full width","summary":"Verified all three sizes."
            }));
            history["latest_turn"] = json!({"turn":5,"exchange_id":"e","summary":"Complete."});
        }
        let query = start_chapters(&mut state);
        assert!(state.finish_chapters(&query, Some(history.clone())));
        if middle {
            state.handle_key(Left);
        }
        assert_eq!(state.handle_key(Enter), Some(TuiAction::ReadChapters));
        let request = state.pending_chapters().unwrap().clone();
        history["chapters"][1]["turns"] = json!([
            {"turn":3,"exchange_id":"e_000000000000000000000003","summary":"Compared the tablets."},
            {"turn":4,"exchange_id":"e_000000000000000000000004","summary":"The columns fit."}
        ]);
        if !middle {
            history["latest_turn"] = serde_json::Value::Null;
        }
        assert!(state.finish_chapters(&request, Some(history)));
        let name = if middle {
            "chapter-middle-short.svg"
        } else {
            "chapter-latest-short.svg"
        };
        let before = support::sized_surface(30, 8, name, |f| ui::draw_frame(f, &state));
        for text in ["Esc back", "x Original", "Tab turn", "Enter", "← earlier"] {
            assert!(before.contains(text), "{text} missing in {before}");
        }
        assert_eq!(before.contains("→ newer"), middle, "{before}");
        for (label, away, back) in [("← earlier", Left, Right), ("→ newer", Right, Left)] {
            if away == Right && !middle {
                continue;
            }
            let mut clicked = state.clone();
            let mut pressed = state.clone();
            click_label(&mut clicked, &before, label);
            // A queued click on the old fold action cannot open the new chapter.
            click_label(&mut clicked, &before, "Enter");
            pressed.handle_key(away);
            let after = screen(&clicked, 30, 8);
            assert_ne!(after, before.trim_end_matches('\n'));
            assert_eq!(after, screen(&pressed, 30, 8));
            clicked.handle_key(back);
            assert_eq!(screen(&clicked, 30, 8), before.trim_end_matches('\n'));
        }
        click_label(&mut state, &before, "Tab turn");
        let selected = screen(&state, 30, 8);
        let Some(TuiAction::ReadOriginal(turn)) =
            super::activate_label(&mut state, &selected, "x Original")
        else {
            panic!("{selected}");
        };
        assert_eq!(turn.turn, 4);
    }
}

// spec[verify session.timeline.live-history] spec[verify session.live.freshness]
#[test]
fn chapter_activity_updates_without_moving_the_reader_or_showing_private_messages() {
    let (mut state, read, _) = super::earlier_chapter();
    state.set_terminal_width(30);
    let short = |state: &TuiState, name| {
        support::sized_surface(30, 8, name, |frame| ui::draw_frame(frame, state))
    };
    let mut current = state.selected_task().unwrap().clone();
    current.headline = "Reading files".into();
    state.update_tasks(vec![current.clone()]);
    let reading = short(&state, "chapter-live-reading.svg");
    assert!(reading.starts_with("Reading files · Codex"), "{reading}");
    assert!(reading.contains("→ newer"), "{reading}");
    assert!(reading.contains("Kept the controls"), "{reading}");

    current.state = vapor_proto::TaskState::Waiting;
    current.headline = "Private command".into();
    current.attention = Some(TaskAttention {
        kind: AttentionKind::Permission,
        message: "Private approval detail".into(),
        since_secs: 19,
    });
    state.update_tasks(vec![current.clone()]);
    let waiting = short(&state, "chapter-live-approval.svg");
    assert!(waiting.starts_with("Approval · Codex"), "{waiting}");
    assert!(!waiting.contains("Private"));
    assert_eq!(
        reading.split_once('\n').unwrap().1,
        waiting.split_once('\n').unwrap().1
    );

    let Some(TuiAction::ReadOriginal(query)) = state.handle_key(KeyCode::Char('x')) else {
        panic!("turn selection moved")
    };
    assert_eq!(query.turn, 2);
    let report = serde_json::from_value(serde_json::json!({
        "state":"ready","host_id":"desk","task_id":"a","session_id":"wrap",
        "trail_session_id":"codex:22635b11502532f4bbc60355","turn":2,
        "exchange_id":query.exchange_id, "source_revision":"b".repeat(64),
        "response":"Verified the second layout.","attachments":[]
    }))
    .unwrap();
    state.finish_original(&query, Some(report));
    current.attention.as_mut().unwrap().kind = AttentionKind::Question;
    state.update_tasks(vec![current.clone()]);
    state.set_terminal_width(128);
    let question = checkpoint(&state, 128, "chapter-live-question.svg");
    assert!(
        question.starts_with("Question · Codex") && !question.contains("Private"),
        "{question}"
    );
    assert!(
        question.contains("Turn 2 · Original") && question.contains("Verified the second layout."),
        "{question}"
    );

    state.handle_key(KeyCode::Esc);
    current.state = vapor_proto::TaskState::Working;
    current.attention = None;
    state.update_tasks(vec![current]);
    let resumed = checkpoint(&state, 128, "chapter-live-resumed.svg");
    assert!(
        resumed.starts_with("Working · Codex") && !resumed.contains("Private"),
        "{resumed}"
    );
    assert!(resumed.contains("Kept the controls") && resumed.contains("Chapter 1 of 2"));
    assert!(
        matches!(state.handle_key(KeyCode::Char('x')), Some(TuiAction::ReadOriginal(query)) if query.turn == 2)
    );

    state.clear_session_summaries();
    assert!(!state.apply_session_summaries(&read, Some(super::chapter_batch())));
    state.set_terminal_width(30);
    let withdrawn = checkpoint(&state, 30, "chapter-live-withdrawn.svg");
    for retired in [
        "Working · Codex",
        "Kept the controls",
        "Chapter 1 of 2",
        "Verified the second layout",
        "Original",
    ] {
        assert!(!withdrawn.contains(retired), "{retired}: {withdrawn}");
    }
}
