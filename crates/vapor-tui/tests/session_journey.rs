// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Replays keypresses against the production reducer and Ratatui renderer.
use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend, style::Color};
use std::time::{Duration, Instant};
use vapor_proto::{PoolSnapshot, TaskRecord};
use vapor_tui::{GraphicsMode, TuiAction, TuiState, ui};

fn task(id: &str, title: &str, state: &str) -> TaskRecord {
    serde_json::from_value(serde_json::json!({
        "id": id, "title": title, "state": state, "provider":"codex", "project":"Terminal",
        "prompt":"Check the session browser on two screens.", "cwd":"/demo/terminal",
        "rex_session":"demo", "headline":"Read the search results", "created_at_secs":12, "updated_at_secs":20
    })).unwrap()
}

fn checkpoint(state: &TuiState, cols: u16, name: &str) -> String {
    use std::fmt::Write;
    let mut terminal = Terminal::new(TestBackend::new(cols, 22)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, state)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="396"><rect width="100%" height="100%" fill="#101010"/><g font-family="monospace" font-size="14">"##,
        cols * 9
    );
    let rgb = |c: Color, default: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::DarkGray => "#606060".into(),
        _ => default.to_owned(),
    };
    for y in 0..22 {
        for x in 0..cols {
            let cell = &buffer[(x, y)];
            text.push_str(cell.symbol());
            let glyph = cell
                .symbol()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let _ = write!(
                svg,
                r#"<rect x="{}" y="{}" width="9" height="18" fill="{}"/><text x="{}" y="{}" fill="{}">{glyph}</text>"#,
                x * 9,
                y * 18,
                rgb(cell.bg, "#101010"),
                x * 9,
                y * 18 + 14,
                rgb(cell.fg, "#f2f2f0")
            );
        }
        text.push('\n');
    }
    if let Some(dir) =
        std::env::var_os("VLINT_WALK_DIR").or_else(|| std::env::var_os("RA_WALK_DIR"))
    {
        svg.push_str("</g></svg>");
        std::fs::write(std::path::Path::new(&dir).join(name), svg).unwrap();
    }
    text
}

// spec[verify ui.chip.project-label]
#[test]
fn compact_project_chips_distinguish_siblings_and_full_names_remain_searchable() {
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    let mut north = task("a", "First", "working");
    north.project = "Plan-Client-North-Work".into();
    let mut south = task("b", "Second", "working");
    south.project = "Plan-Client-South-Work".into();
    state.update_tasks(vec![north, south]);
    state.handle_key(KeyCode::Char('1'));
    state.set_terminal_width(68);
    let compact = checkpoint(&state, 68, "compact-projects.svg");
    let rows = &state.sessions.sections[0].rows;
    assert_ne!(rows[0].project_label, rows[1].project_label);
    for row in rows {
        assert!(compact.contains(&row.project_label));
        assert_eq!(row.project_label, row.project_label.to_lowercase());
    }
    state.handle_key(KeyCode::Char('/'));
    for c in "client-south".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    state.set_terminal_width(120);
    assert_eq!(state.sessions.total_matching, 1);
    assert_eq!(
        state.selected_task().unwrap().project,
        "Plan-Client-South-Work"
    );
}

#[test]
fn large_draft_stays_editable_when_a_direct_launch_cannot_carry_it() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('n'));
    let prompt = "x".repeat(1 << 20);
    state.draft.clone_from(&prompt);
    assert!(state.handle_key(KeyCode::Enter).is_none());
    assert_eq!(state.draft, prompt);
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
    assert!(
        state
            .status_message
            .as_deref()
            .is_some_and(|s| s.contains("direct launch"))
    );
}

#[test]
fn composer_marks_headings_and_fenced_code_without_hiding_the_source() {
    use ratatui::style::Modifier;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("# Heading\n```\nsource body\n```");
    let mut terminal = Terminal::new(TestBackend::new(64, 22)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, &state)).unwrap();
    let buf = terminal.backend().buffer();
    let style_at = |needle: &str| {
        for y in 0..22 {
            let row: String = (0..64).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(pos) = row.find(needle) {
                let x = row[..pos].chars().count() as u16;
                return buf[(x, y)].modifier;
            }
        }
        panic!("expected visible text {needle}");
    };
    assert!(style_at("# Heading").contains(Modifier::DIM));
    assert!(style_at("Heading").contains(Modifier::BOLD));
    assert!(style_at("source body").contains(Modifier::DIM));
}

#[test]
// spec[verify compose.terminal.edit]
fn composer_keeps_markdown_edges_and_scrolls_with_the_caret() {
    use crossterm::event::KeyModifiers;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("    change");
    state.handle_modified_key(KeyCode::Enter, KeyModifiers::ALT);
    state.handle_modified_key(KeyCode::Char('j'), KeyModifiers::CONTROL);
    state.paste_draft("last");
    state.handle_key(KeyCode::Home);
    state.handle_modified_key(KeyCode::Enter, KeyModifiers::SHIFT);
    state.handle_modified_key(KeyCode::End, KeyModifiers::CONTROL);
    state.handle_modified_key(KeyCode::Enter, KeyModifiers::ALT);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch("    change\n\n\nlast\n".into()))
    );
    for i in 0..25 {
        state.paste_draft(&format!("row {i}\n"));
    }
    let tail = checkpoint(&state, 54, "composer-tail.svg");
    assert!(tail.contains("row 24"));
    assert!(!tail.contains("    change"));
    state.handle_modified_key(KeyCode::Home, KeyModifiers::CONTROL);
    let top = checkpoint(&state, 54, "composer-start.svg");
    assert!(top.contains("    change"));
    assert!(!top.contains("row 24"));
}

#[test]
fn find_session_then_recover_from_empty_search() {
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.update_tasks(vec![
        task("a", "Review sidebar", "working"),
        task("b", "Search receipts", "waiting"),
    ]);
    state.handle_key(KeyCode::Char('1'));
    let regular = checkpoint(&state, 110, "regular.svg");
    assert!(regular.contains("Session detail"));
    assert!(regular.find("Needs you") < regular.find("Working"));
    state.handle_key(KeyCode::Char('/'));
    for c in "terminal receipts".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    assert_eq!(state.selected_task().unwrap().id, "b");
    state.handle_key(KeyCode::Enter);
    assert!(checkpoint(&state, 54, "compact.svg").contains("Read the search results"));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('z'));
    state.handle_key(KeyCode::Enter);
    assert!(checkpoint(&state, 54, "empty.svg").contains("No matching sessions"));
    state.handle_key(KeyCode::Esc);
    assert!(checkpoint(&state, 54, "recovered.svg").contains("Review sidebar"));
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

// spec[verify session.summary.generated+2] spec[verify summary.pending.original]
// spec[verify session.grid.activity]
#[test]
fn find_session_then_recover_the_current_chapter_after_a_wrapper_change() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut sample = task("a", "Check the preset", "working");
    sample.host_id = Some(vapor_proto::HostId("studio".into()));
    sample.session_id = Some(vapor_proto::SessionId("old".into()));
    sample.headline = "Reading files".into();
    state.update_tasks(vec![sample.clone()]);
    state.handle_key(KeyCode::Char('1'));
    let startup = checkpoint(&state, 54, "summary-working.svg");
    assert!(startup.contains("Check the preset"));
    assert!(startup.contains("Reading files"));
    let ids = vec!["a".into(), "a".into(), "other".into()];
    assert!(state.summary_query("neighbor", &ids).is_none());
    let read = state.summary_query("studio", &ids).unwrap();
    assert_eq!(read.query.tasks.len(), 1);
    assert_eq!(read.query.tasks[0].session_id.as_deref(), Some("old"));
    let mut rows: vapor_proto::chapters::SessionSummaries =
        serde_json::from_value(serde_json::json!({
            "host_id":"studio",
            "sessions":[{
                "task_id":"a", "session_id":"old", "source":"supplied_digests",
                "chapter":{"first_turn":1,"last_turn":2,"title":"Tablet preset","summary":"Check both screen sizes."},
                "latest_turn":{"turn":2,"exchange_id":"b","summary":"Width verified."},
                "pending_from":3,
                "pending_turn":{"turn":3,"exchange_id":"c","request":"Try portrait.","response":"Portrait preview fits."}
            }]
        })).unwrap();
    assert!(read.query.accepts(&rows));
    let mut stale = rows.clone();
    stale.sessions[0].session_id = None;
    assert!(!read.query.accepts(&stale));
    state.apply_session_summaries(&read, Some(rows.clone()));
    let pending = checkpoint(&state, 110, "summary-pending.svg");
    assert!(pending.contains("Try portrait."));
    assert!(pending.contains("Portrait preview fits."));
    assert!(pending.contains("Summarizing"));
    assert_eq!(pending.matches("Width verified.").count(), 2);
    assert!(pending.contains("Reading files"));
    assert!(pending.contains("Check both screen sizes."));
    assert!(pending.find("Check both screen sizes.") < pending.rfind("Width verified."));
    assert!(pending.rfind("Width verified.") < pending.find("Try portrait."));
    state.handle_key(KeyCode::Enter);
    let mut compact = Terminal::new(TestBackend::new(54, 13)).unwrap();
    compact.draw(|frame| ui::draw_frame(frame, &state)).unwrap();
    let short = compact
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(short.contains("Try portrait."));
    assert!(short.contains("Portrait preview fits."));
    state.handle_key(KeyCode::Esc);
    rows.sessions[0].pending_turn = None;
    rows.sessions[0].pending_from = None;
    state.apply_session_summaries(&read, Some(rows.clone()));
    let ready = checkpoint(&state, 110, "summary-ready.svg");
    assert!(ready.contains("Tablet preset"));
    assert!(ready.contains("Check both screen sizes."));
    assert_eq!(ready.matches("Width verified.").count(), 2);
    assert!(ready.find("Check both screen sizes.") < ready.rfind("Width verified."));
    let chapter_line = ready
        .lines()
        .position(|line| line.contains("Check both screen sizes."))
        .unwrap();
    assert!(
        ready
            .lines()
            .skip(chapter_line + 1)
            .take(3)
            .any(|line| line.contains("Width verified."))
    );
    assert!(ready.contains("Latest turn"));
    assert!(!ready.contains("Try portrait."));
    assert!(!ready.contains("Summarizing"));
    state.handle_key(KeyCode::Char('/'));
    for c in "tablet".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    assert_eq!(state.sessions.total_matching, 1);
    assert_eq!(state.selected_task().unwrap().title, "Check the preset");
    state.handle_key(KeyCode::Esc);
    sample.session_id = Some(vapor_proto::SessionId("new".into()));
    sample.headline = "Editing files".into();
    state.update_tasks(vec![sample]);
    state.apply_session_summaries(&read, Some(rows));
    let next = checkpoint(&state, 54, "summary-rebound.svg");
    assert!(next.contains("Check the preset"));
    assert!(next.contains("Editing files"));
    assert!(!next.contains("Reading files"));
    assert!(!next.contains("Tablet preset"));
    assert!(!next.contains("Width verified."));
}

// spec[verify session.grid.activity]
#[test]
fn find_session_then_recover_the_top_row_after_scrolling_past_a_live_session() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    state.update_tasks(
        (1..=12)
            .map(|n| {
                let mut row = task(&format!("p{n}"), &format!("Read part {n}"), "working");
                row.headline = "Reading files".into();
                row
            })
            .collect(),
    );
    state.handle_key(KeyCode::Char('1'));
    for _ in 0..10 {
        state.handle_key(KeyCode::Down);
    }
    let scrolled = checkpoint(&state, 54, "summary-scroll.svg");
    let first_title = scrolled.find("Read part").unwrap();
    let first_activity = scrolled.find("Reading files").unwrap();
    assert!(first_title < first_activity, "{scrolled}");
    assert!(scrolled.contains(&state.selected_task().unwrap().title));
}

#[test]
fn find_session_then_recover_unknown_working_headlines_do_not_become_activity() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut row = task("a", "Inspect the release", "working");
    row.headline = "Private tool argument".into();
    state.update_tasks(vec![row]);
    state.handle_key(KeyCode::Char('1'));
    let frame = checkpoint(&state, 110, "summary-legacy.svg");
    assert!(!frame.contains("Private tool argument"));
    assert!(frame.matches("Working").count() >= 3);
}

#[test]
fn find_session_then_recover_generated_title_search_after_a_withdrawal() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut tasks = Vec::new();
    let mut rows = vapor_proto::chapters::SessionSummaries {
        host_id: "studio".into(),
        sessions: Vec::new(),
    };
    for id in ["north", "south"] {
        let mut sample = task(id, "Original request", "idle");
        sample.host_id = Some(vapor_proto::HostId("studio".into()));
        sample.session_id = Some(vapor_proto::SessionId(id.into()));
        tasks.push(sample);
        rows.sessions.push(serde_json::from_value(serde_json::json!({
            "task_id":id,"session_id":id,"source":"supplied_digests",
            "chapter":{"first_turn":1,"last_turn":1,"title":format!("Tablet {id}"),"summary":"Review both sizes."},
            "latest_turn":{"turn":1,"exchange_id":id,"summary":"Checked layout."}
        })).unwrap());
    }
    state.update_tasks(tasks);
    let read = state
        .summary_query("studio", &["north".into(), "south".into()])
        .unwrap();
    state.apply_session_summaries(&read, Some(rows.clone()));
    state.handle_key(KeyCode::Char('/'));
    for c in "tablet".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    assert_eq!(state.editor, vapor_app_core::InputMode::Search);
    assert_eq!(state.sessions.total_matching, 2);
    let scope = state.session_refresh_ids(ratatui::layout::Rect::new(0, 0, 110, 22));
    let read = state.summary_query("studio", &scope).unwrap();
    rows.sessions.retain(|row| {
        read.query
            .tasks
            .iter()
            .any(|item| item.task_id == row.task_id)
    });
    state.apply_session_summaries(&read, Some(rows.clone()));
    assert_eq!(state.sessions.total_matching, 2);
    let matches = checkpoint(&state, 110, "search-titles.svg");
    assert!(matches.contains("Tablet north"));
    assert!(matches.contains("Tablet south"));
    state.handle_key(KeyCode::Char('x'));
    assert_eq!(state.sessions.total_matching, 0);
    let hidden = state.session_refresh_ids(ratatui::layout::Rect::new(0, 0, 110, 22));
    assert!(
        hidden.is_empty(),
        "hidden session IDs stay out of plugin slots"
    );
    let read = state
        .summary_query("studio", &hidden)
        .expect("recheck the prior local titles");
    assert_eq!(read.query.tasks.len(), 2);
    state.apply_session_summaries(&read, Some(rows.clone()));
    assert_eq!(state.sessions.total_matching, 0);
    state.handle_key(KeyCode::Backspace);
    assert_eq!(state.sessions.total_matching, 2);
    for c in " nor".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    assert_eq!(state.sessions.total_matching, 1);
    let narrowed = state.session_refresh_ids(ratatui::layout::Rect::new(0, 0, 110, 22));
    assert_eq!(narrowed, ["north"]);
    let read = state.summary_query("studio", &narrowed).unwrap();
    assert_eq!(read.query.tasks.len(), 2);
    state.apply_session_summaries(&read, Some(rows.clone()));
    for _ in " nor".chars() {
        state.handle_key(KeyCode::Backspace);
    }
    assert_eq!(state.sessions.total_matching, 2);
    let previous = rows.clone();
    rows.sessions.retain(|row| row.task_id == "south");
    state.apply_session_summaries(&read, Some(rows));
    state.apply_session_summaries(&read, Some(previous));
    assert_eq!(state.sessions.total_matching, 1);
    let remaining = checkpoint(&state, 110, "search-withdrawal.svg");
    assert!(!remaining.contains("Tablet north"));
    assert!(remaining.contains("Tablet south"));
    state.clear_session_summaries();
    assert_eq!(state.sessions.total_matching, 0);
}

#[test]
fn find_session_then_recover_after_a_native_conversation_changes_under_the_same_wrapper() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut task = task("owner", "Original request", "working");
    task.host_id = Some(vapor_proto::HostId("studio".into()));
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    task.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({"provider":"codex","id":"original","account_id":"codex:first"}),
    );
    let rows: vapor_proto::chapters::SessionSummaries =
        serde_json::from_value(serde_json::json!({
            "host_id":"studio",
            "sessions":[{
                "task_id":"owner","session_id":"wrapper","source":"supplied_digests",
                "chapter":{"first_turn":1,"last_turn":1,"title":"Old chapter","summary":"Private chapter."},
                "latest_turn":{"turn":1,"exchange_id":"a","summary":"Previous result."},
                "pending_from":2,
                "pending_turn":{"turn":2,"exchange_id":"b","request":"Private request.","response":"Private response."}
            }]
        })).unwrap();
    state.handle_key(KeyCode::Char('1'));
    for change in ["native", "withdraw", "provider", "account", "recreate"] {
        state.update_tasks(vec![task.clone()]);
        let selection = state
            .summary_query("studio", &["owner".to_owned()])
            .unwrap();
        assert!(selection.query.accepts(&rows));
        state.apply_session_summaries(&selection, Some(rows.clone()));
        let get_text = |state: &TuiState| {
            let mut view = Terminal::new(TestBackend::new(110, 22)).unwrap();
            view.draw(|f| ui::draw_frame(f, state)).unwrap();
            view.backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
        };
        assert!(get_text(&state).contains("Private request."));
        let mut replacement = task.clone();
        match change {
            "native" => {
                replacement
                    .facets
                    .get_mut(vapor_proto::NATIVE_SESSION_FACET)
                    .unwrap()["id"] = "replacement".into()
            }
            "withdraw" => replacement.facets.clear(),
            "provider" => replacement.provider = vapor_proto::ProviderKind::Claude,
            "account" => {
                replacement.account_id = Some(vapor_proto::AccountId("codex:second".into()))
            }
            _ => replacement.created_at_secs += 1,
        }
        state.update_tasks(vec![replacement]);
        assert!(!get_text(&state).contains("Old chapter"), "{change}");
        assert!(!get_text(&state).contains("Private response."), "{change}");
        state.update_tasks(vec![task.clone()]);
        let current = state
            .summary_query("studio", &["owner".to_owned()])
            .unwrap();
        assert!(current != selection, "{change}");
        state.apply_session_summaries(&selection, Some(rows.clone()));
        assert!(!get_text(&state).contains("Private request."), "{change}");
    }
}

// spec[verify session.title.automatic]
#[test]
fn find_session_then_recover_the_context_menu_without_a_title_editor() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    state.update_tasks(vec![task("a", "Guide repair", "working")]);
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Char('r'));
    assert_eq!(state.editor, vapor_app_core::presenter::InputMode::Normal);
    state.handle_key(KeyCode::Char('.'));
    assert!(!checkpoint(&state, 54, "automatic-title.svg").contains("Rename session"));
}

fn key(state: &mut TuiState, code: KeyCode, at: Instant) -> Option<TuiAction> {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use vapor_tui::voice::{VoiceOut, VoiceStep};
    match state.voice_key(KeyEvent::new(code, KeyModifiers::empty()), at, false) {
        VoiceStep::Took(outs) => outs.into_iter().find_map(|out| match out {
            VoiceOut::Action(action) => Some(*action),
            _ => None,
        }),
        VoiceStep::Pass => state.handle_key(code),
    }
}

#[test]
fn dictate_then_review() {
    use vapor_tui::SpeechEvent;
    let t0 = Instant::now();
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Char('n'));
    for c in "Please check".chars() {
        key(&mut state, KeyCode::Char(c), t0);
    }
    key(&mut state, KeyCode::F(2), t0);
    state.voice_event(SpeechEvent::Recording(String::new()), t0);
    state.voice_event(SpeechEvent::Preview("the buil".into()), t0);
    let preview = checkpoint(&state, 72, "voice-preview.svg");
    assert!(preview.contains("Please check the buil") && preview.contains("Listening 0:00"));
    assert_eq!(
        state.draft, "Please check",
        "live words are drawn, not typed"
    );
    let t1 = t0 + Duration::from_secs(4);
    key(&mut state, KeyCode::F(2), t1);
    assert!(
        state
            .voice_event(SpeechEvent::Final("the build".into()), t1)
            .is_empty()
    );
    let review = checkpoint(&state, 72, "voice-review.svg");
    assert!(review.contains("Resume F2 · Paused 0:04") && review.contains("2 words inserted"));
    let preserved = state.draft.clone();
    assert_eq!(preserved, "Please check the build");
    let t2 = t1 + Duration::from_secs(1);
    key(&mut state, KeyCode::F(2), t2);
    state.voice_event(
        SpeechEvent::Error("Microphone access is required for dictation.".into()),
        t2,
    );
    let recovery = checkpoint(&state, 72, "voice-recovery.svg");
    assert!(
        recovery.contains("Failed: Microphone access is off")
            && recovery.contains("Please check the build")
    );
    assert_eq!(
        key(&mut state, KeyCode::Enter, t2),
        Some(TuiAction::Dispatch(preserved))
    );
}

/// Every voice state at a wide, a 60-column, and a 30-column terminal.
#[test]
fn voice_states() {
    use vapor_tui::SpeechEvent;
    let t0 = Instant::now();
    let on = || {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Local",
        );
        state.handle_key(KeyCode::Char('1'));
        state.handle_key(KeyCode::Char('n'));
        for c in "/voice".chars() {
            key(&mut state, KeyCode::Char(c), t0);
        }
        assert_eq!(key(&mut state, KeyCode::Enter, t0), None);
        state
    };
    let listening = || {
        let mut state = on();
        for c in "Review".chars() {
            key(&mut state, KeyCode::Char(c), t0);
        }
        key(&mut state, KeyCode::F(2), t0);
        state.voice_event(SpeechEvent::Recording(String::new()), t0);
        state.voice_event(SpeechEvent::Preview("the failing test".into()), t0);
        state.voice_tick(t0 + Duration::from_secs(42));
        state
    };
    let warmup = {
        // A press, the first-repeat delay, and two steady repeats: not yet a hold.
        let mut state = on();
        for at in [0, 400, 430, 460] {
            key(
                &mut state,
                KeyCode::Char(' '),
                t0 + Duration::from_millis(at),
            );
        }
        state
    };
    let arming = {
        let mut state = on();
        key(&mut state, KeyCode::F(2), t0);
        state
    };
    let finishing = {
        let mut state = listening();
        key(&mut state, KeyCode::F(2), t0 + Duration::from_secs(42));
        state
    };
    let paused = {
        let mut state = finishing.clone();
        state.voice_event(
            SpeechEvent::Final("the failing test".into()),
            t0 + Duration::from_secs(43),
        );
        state
    };
    let failed = {
        let mut state = on();
        key(&mut state, KeyCode::F(2), t0);
        state.voice_event(
            SpeechEvent::Error("Microphone access is required for dictation.".into()),
            t0,
        );
        state
    };
    let states = [
        (
            "idle",
            on(),
            [
                "hold Space to talk · F2 dictate · Enter send",
                "Space or F2 to talk",
                "F2 talk",
            ],
        ),
        ("warmup", warmup, ["keep holding…", "keep holding…", "…"]),
        ("arming", arming, ["Starting…  F2 cancel", "Starting…", "…"]),
        (
            "listening",
            listening(),
            [
                "● Listening 0:42  F2 or Esc to pause",
                "● 0:42  F2 pause",
                "● 0:42",
            ],
        ),
        ("finishing", finishing, ["Finishing…", "Finishing…", "…"]),
        (
            "paused",
            paused,
            [
                "▶ Resume F2 · Paused 0:42 · Enter send",
                "▶ Resume F2 · 0:42",
                "▶ F2",
            ],
        ),
        (
            "failed",
            failed,
            [
                "Failed: Microphone access is off",
                "Failed: Microphone access is off",
                "Failed",
            ],
        ),
    ];
    for (name, state, rows) in states {
        for (cols, row) in [(80, rows[0]), (60, rows[1]), (30, rows[2])] {
            let frame = checkpoint(&state, cols, &format!("voice-{name}-{cols}.svg"));
            let bottom = frame
                .lines()
                .find(|line| line.contains('└'))
                .unwrap_or_default();
            assert!(
                bottom.contains(row),
                "{name} at {cols}: {bottom:?}\n{frame}"
            );
        }
    }
}

#[test]
fn review_a_scoped_session_lens() {
    use vapor_proto::{UiSlotId as S, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.update_tasks(vec![task("a", "Review", "working")]);
    state.handle_key(KeyCode::Char('1'));
    let badge = ViewNode::BadgePill {
        label: "Build passed".into(),
        accent_hex: "#ff9900".into(),
    };
    let action = ViewNode::ActionButton {
        id: "session.open".into(),
        label: "Inspect result".into(),
        shortcut: None,
        accent_hex: None,
    };
    state.slots.insert(
        "a".into(),
        [
            (S::SESSION_ROW_BADGES.into(), badge),
            (S::SESSION_ROW_CONTEXT_MENU.into(), action),
        ]
        .into_iter()
        .collect(),
    );
    assert!(checkpoint(&state, 72, "lens-row.svg").contains("Build passed"));
    state.handle_key(KeyCode::Char('.'));
    assert!(checkpoint(&state, 72, "lens-menu.svg").contains("Inspect result"));
    state.handle_key(KeyCode::Enter);
    assert!(checkpoint(&state, 72, "lens-detail.svg").contains("Session detail"));
    state.handle_key(KeyCode::Esc);
    state.slots.clear();
    let fallback = checkpoint(&state, 72, "lens-default.svg");
    assert!(fallback.contains("Review") && !fallback.contains("Build passed"));
}

#[test]
fn approved_transform_requires_a_keypress_and_keeps_the_draft_editable() {
    use vapor_app_core::InputMode;
    use vapor_proto::{UiSlotId, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::Char('n'));
    state.draft = "one\ntwo".into();
    state.handle_key(KeyCode::F(4));
    assert_eq!(state.draft, "one\ntwo");
    let action = ViewNode::ActionButton {
        id: "composer.quote".into(),
        label: "Quote lines".into(),
        shortcut: None,
        accent_hex: None,
    };
    state
        .slots
        .entry(String::new())
        .or_default()
        .insert(UiSlotId::COMPOSER_TEXT_TRANSFORMS.into(), action);
    assert!(checkpoint(&state, 72, "draft-transform.svg").contains("F4 Quote lines"));
    assert!(state.handle_key(KeyCode::F(4)).is_none());
    assert_eq!(state.draft, "> one\n> two");
    assert_eq!(state.editor, InputMode::Composer);
    state.handle_key(KeyCode::Char('!'));
    assert_eq!(state.draft, "> one\n> two!");
    assert!(checkpoint(&state, 72, "draft-edited.svg").contains("> two!"));
    state.slots.clear();
    state.handle_key(KeyCode::F(4));
    assert_eq!(state.draft, "> one\n> two!");
}

#[test]
fn plugin_canvas_raster_is_visible_and_cleared_when_leaving_detail() {
    use vapor_proto::{DrawCmd, UiSlotId, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::KittyGraphics,
        "Rex",
        "Local",
    );
    state.update_tasks(vec![task("a", "Weather chart", "working")]);
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Enter);
    state.slots.entry("a".into()).or_default().insert(
        UiSlotId::SESSION_DETAIL_BODY_CARDS.into(),
        ViewNode::Canvas2D {
            width: 120,
            height: 48,
            commands: vec![
                DrawCmd::Clear {
                    color_hex: "#1c1c1c".into(),
                },
                DrawCmd::FillRect {
                    x: 8.0,
                    y: 29.0,
                    w: 20.0,
                    h: 15.0,
                    radius: 1.0,
                    color_hex: "#38bdf8".into(),
                },
                DrawCmd::FillRect {
                    x: 36.0,
                    y: 20.0,
                    w: 20.0,
                    h: 24.0,
                    radius: 1.0,
                    color_hex: "#38bdf8".into(),
                },
                DrawCmd::FillRect {
                    x: 64.0,
                    y: 11.0,
                    w: 20.0,
                    h: 33.0,
                    radius: 1.0,
                    color_hex: "#38bdf8".into(),
                },
                DrawCmd::FillRect {
                    x: 92.0,
                    y: 6.0,
                    w: 20.0,
                    h: 38.0,
                    radius: 1.0,
                    color_hex: "#38bdf8".into(),
                },
            ],
        },
    );
    assert!(checkpoint(&state, 72, "lens-chart.svg").contains('▀'));
    let screen = ratatui::layout::Rect::new(0, 0, 72, 22);
    assert!(
        ui::render_kitty_overlay(&state, screen)
            .unwrap()
            .contains("f=100,i=2")
    );
    state.handle_key(KeyCode::Esc);
    assert!(!checkpoint(&state, 72, "lens-chart-back.svg").contains('▀'));
    assert!(ui::render_kitty_overlay(&state, screen).is_none());
}

#[test]
fn discover_workspace_page_and_recover_after_removal() {
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.workspace_pages = vec![vapor_proto::WorkspacePage {
        id: "review".into(),
        title: "State-space explorer".into(),
        plugin_id: "example/review".into(),
    }];
    assert!(matches!(
        state.handle_key(KeyCode::Char('4')),
        Some(TuiAction::LoadPlugins)
    ));
    assert!(checkpoint(&state, 64, "pages.svg").contains("State-space explorer"));
    let Some(TuiAction::OpenWorkspacePage(selected)) = state.handle_key(KeyCode::Enter) else {
        panic!("selectable page");
    };
    state.workspace_page = Some((
        selected,
        serde_json::from_value(serde_json::json!({
            "kind":"key_value_card", "title":"Review", "rows":[["Status","Ready"]]
        }))
        .unwrap(),
    ));
    let page = checkpoint(&state, 64, "page.svg");
    assert!(page.contains("Status Ready"));
    assert!(page.contains("‹ Pages State-space explorer"), "{page}");
    let (selected, node) = state.workspace_page.as_mut().unwrap();
    *node = vapor_proto::ViewNode::IsolatedWebSurface {
        plugin_id: selected.plugin_id.clone(),
        title: "Release chart".into(),
        html: "<p>Private HTML fixture</p>".into(),
        height_pt: 96,
    };
    state.terminal_links = true;
    state.page_link =
        Some("vapor://workspace/page?id=review&plugin_id=example%2Freview&host_id=fixture".into());
    let web = checkpoint(&state, 64, "web-page.svg");
    assert!(web.contains("Release chart") && web.contains("Open in Vapor"));
    assert!(!web.contains("Private HTML fixture"));
    state.terminal_links = false;
    let plain = checkpoint(&state, 48, "plain-web-page.svg");
    assert!(plain.contains("Release chart") && !plain.contains("Open in Vapor"));
    assert!(matches!(
        state.handle_key(KeyCode::Esc),
        Some(TuiAction::LoadPlugins)
    ));
    state.workspace_pages.clear();
    assert!(checkpoint(&state, 48, "page-removed.svg").contains("No workspace pages available"));
    assert!(state.handle_key(KeyCode::Enter).is_none());
}

#[test]
fn choose_with_pointer_and_recover_in_a_compact_terminal() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as M};
    use vapor_app_core::InputMode;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.update_tasks(vec![
        task("a", "First fixture", "working"),
        task("b", "Second fixture", "waiting"),
    ]);
    state.handle_key(KeyCode::Char('1'));
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let screen = checkpoint(&state, 54, "pointer-list.svg");
    let row = |snapshot: &str, find: &str| {
        snapshot
            .lines()
            .position(|line| line.contains(find))
            .unwrap() as u16
    };
    let first = row(&screen, "First fixture");
    let second = row(&screen, "Second fixture");
    state.handle_key(KeyCode::Up);
    let starting_id = state.selected_task().unwrap().id.clone();
    state.handle_mouse(mouse(M::ScrollDown, 5, second));
    assert_ne!(state.selected_task().unwrap().id, starting_id);
    state.handle_mouse(mouse(M::Down(MouseButton::Left), 5, second));
    assert_eq!(state.selected_task().unwrap().id, "b");
    assert!(state.detail_open);
    let detail = checkpoint(&state, 54, "pointer-detail.svg");
    assert!(detail.contains("‹ Sessions Session detail"), "{detail}");
    state.handle_mouse(mouse(
        M::Down(MouseButton::Left),
        3,
        row(&detail, "‹ Sessions"),
    ));
    assert!(!state.detail_open);
    checkpoint(&state, 54, "pointer-back.svg");
    state.handle_mouse(mouse(M::Down(MouseButton::Right), 5, first));
    assert_eq!(state.selected_task().unwrap().id, "a");
    assert_eq!(state.editor, InputMode::ContextMenu);
    let menu = checkpoint(&state, 54, "pointer-menu.svg");
    state.handle_mouse(mouse(
        M::Down(MouseButton::Left),
        5,
        row(&menu, "Open session"),
    ));
    assert!(state.detail_open);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("Build\r\nReview \x1bchanges");
    assert_eq!(state.draft, "Build\nReview changes");
    assert!(checkpoint(&state, 54, "pointer-draft.svg").contains("Review changes"));
    state.handle_key(KeyCode::Esc);
    state.workspace_pages = vec![vapor_proto::WorkspacePage {
        id: "notes".into(),
        title: "Release notes".into(),
        plugin_id: "example/notes".into(),
    }];
    checkpoint(&state, 54, "pointer-session-return.svg");
    assert_eq!(
        state.handle_mouse(mouse(M::Down(MouseButton::Left), 35, 21)),
        Some(TuiAction::LoadPlugins)
    );
    let pages = checkpoint(&state, 54, "pointer-pages.svg");
    let action = state.handle_mouse(mouse(
        M::Down(MouseButton::Left),
        5,
        row(&pages, "Release notes"),
    ));
    let Some(TuiAction::OpenWorkspacePage(page)) = action else {
        panic!("expected page")
    };
    state.workspace_page = Some((
        page,
        vapor_proto::ViewNode::StatusBanner {
            message: (1..50).map(|n| format!("Line {n}\n")).collect(),
            tone: "info".into(),
        },
    ));
    let page = checkpoint(&state, 54, "pointer-open.svg");
    state.handle_mouse(mouse(M::ScrollDown, 5, 7));
    assert_eq!(state.page_scroll.get(), 1);
    assert_eq!(
        state.handle_mouse(mouse(M::Down(MouseButton::Left), 3, row(&page, "‹ Pages"))),
        Some(TuiAction::LoadPlugins)
    );
    assert!(state.workspace_page.is_none());
}

#[test]
fn steer_mission_and_recover_on_a_compact_terminal() {
    use vapor_proto::missions::{Mission, MissionAction, MissionStatus};
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('5')),
        Some(TuiAction::LoadMissions)
    );
    state.missions.push(serde_json::from_value::<Mission>(serde_json::json!({
        "id":"guides", "host":"studio", "revision":7,"status":"active",
        "brief":{"title":"Care for the guides","instructions":"Keep installation steps current.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"question","question_id":"q-release"}},
        "balance_microfuel":-1000000,"goals":[{"title":"Try the installer","done":false}],
        "last_result":"Tested the package.","active_run_id":null,"pending_wake":false
    })).unwrap());
    state.mission_notice = None;
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 60, "mission-detail.svg");
    for label in [
        "Care for the guides",
        "Forum question q-release",
        "Try the installer",
        "-1.00 available",
    ] {
        assert!(detail.contains(label), "{label} missing from {detail}");
    }
    let workflow = &vapor_app_core::workflow_preview::catalog()[0];
    state.missions[0].brief.instructions = workflow.link(1).unwrap();
    assert_eq!(state.handle_key(KeyCode::Char('W')), None);
    let overlay = checkpoint(&state, 54, "workflow-mission.svg");
    assert!(overlay.contains(&workflow.title));
    assert_eq!(state.handle_key(KeyCode::Char('w')), None);
    state.missions[0].brief.instructions.clear();
    state.recheck_mission_workflows();
    let detail = checkpoint(&state, 54, "workflow-withdrawn.svg");
    assert!(detail.contains("Care for the guides"));

    state.missions[0].pending_wake = true;
    let waiting = checkpoint(&state, 60, "mission-fuel-wait.svg");
    assert!(waiting.contains("waiting for fuel"));
    assert!(waiting.contains("Forum question q-release"));
    state.handle_key(KeyCode::Esc);
    assert_eq!(
        state.handle_key(KeyCode::Char('p')),
        Some(TuiAction::MissionControl {
            id: "guides".into(),
            host: "studio".into(),
            revision: 7,
            action: MissionAction::Pause
        })
    );
    state.missions[0].status = MissionStatus::Paused;
    assert!(checkpoint(&state, 60, "mission-paused.svg").contains("paused"));
    state.missions.clear();
    state.mission_notice = Some("Studio is offline".into());
    assert!(checkpoint(&state, 60, "mission-offline.svg").contains("Studio is offline"));
    assert_eq!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::LoadMissions)
    );
    state.mission_notice = None;
    assert!(checkpoint(&state, 60, "mission-recovery.svg").contains("No Missions on this host"));
}

#[test]
fn forum_cards_switch_to_the_original_post_and_scroll_at_narrow_widths() {
    use vapor_proto::{ThreadPostNode, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('3')),
        Some(TuiAction::LoadForum)
    );
    let json = r#"{"kind":"key_value_card","title":"Build","rows":[["Target","iPhone"],["Result","Passed"]]}"#;
    let body = format!("```vapor-view-v1\n{json}\n```");
    let page = |id: &str, body: &str| ViewNode::ThreadView {
        start: None,
        next: None,
        thread_id: id.into(),
        title: "Build report".into(),
        status: "open".into(),
        posts: vec![ThreadPostNode {
            id: "post".into(),
            author: "Agent".into(),
            body: body.into(),
            created_at_secs: 1,
            badge: None,
        }],
    };
    state.set_forum_page(Some(page("t", &body)));
    let screen = |state: &TuiState, width, height| {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| ui::draw_frame(f, state)).unwrap();
        term.backend()
            .buffer()
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let rendered = checkpoint(&state, 72, "forum-native-panel");
    assert!(
        rendered.contains("Target: iPhone") && rendered.contains("Result: Passed"),
        "{rendered}"
    );
    assert!(!rendered.contains("key_value_card"));
    assert!(rendered.contains("Tab show source") && !rendered.contains("select thread"));
    state.handle_key(KeyCode::Tab);
    assert!(screen(&state, 72, 20).contains("vapor-view-v1"));
    for _ in 0..40 {
        state.handle_key(KeyCode::Down);
    }
    let bottom = screen(&state, 23, 12);
    assert!(bottom.contains("```"), "{bottom}");
    state.handle_key(KeyCode::Tab);
    assert!(screen(&state, 72, 20).contains("Result: Passed"));
    state.set_forum_page(Some(page("other", "New text\u{1b}\u{202e}")));
    let changed = screen(&state, 72, 20);
    assert!(changed.contains("New text") && !changed.contains("Passed"));
    state.set_forum_page(None);
    assert!(!screen(&state, 72, 20).contains("New text"));
}

#[test]
fn forum_scroll_reaches_the_last_post_after_seventy_thousand_lines() {
    use vapor_proto::{ThreadPostNode, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('3'));
    let post = |id: &str, body: String| ThreadPostNode {
        id: id.into(),
        author: "Agent".into(),
        body,
        created_at_secs: 1,
        badge: None,
    };
    let card = "```vapor-view-v1\n{\"kind\":\"key_value_card\",\"title\":\"Receipt\",\"rows\":[[\"Final\",\"Reached\"]]}\n```";
    state.set_forum_page(Some(ViewNode::ThreadView {
        start: None,
        next: None,
        thread_id: "long".into(),
        title: "Long thread".into(),
        status: "open".into(),
        posts: vec![
            post("first", "row\n".repeat(70_000)),
            post("last", card.into()),
        ],
    }));
    for _ in 0..70_100 {
        state.handle_key(KeyCode::Down);
    }
    let screen = checkpoint(&state, 72, "forum-large-thread-last-post");
    assert!(screen.contains("Final: Reached"), "{screen}");
}

#[test]
fn inspect_two_workflow_links_in_a_forum_post_and_return_after_withdrawal() {
    use vapor_proto::{ThreadPostNode, ViewNode};
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('3')),
        Some(TuiAction::LoadForum)
    );
    let package = &vapor_app_core::workflow_preview::catalog()[1];
    let real = package.link(3).unwrap();
    let stale = real.replace(&package.revision, &"0".repeat(64));
    let thread = |body: String| ViewNode::ThreadView {
        start: None,
        next: None,
        thread_id: "demo".into(),
        title: "Handoff".into(),
        status: "open".into(),
        posts: vec![ThreadPostNode {
            id: "post".into(),
            author: "Contributor".into(),
            body,
            created_at_secs: 1,
            badge: None,
        }],
    };
    state.set_forum_page(Some(thread(format!("[Summary]({real}) {stale}"))));
    assert_eq!(state.handle_key(KeyCode::Char('W')), None);
    assert!(checkpoint(&state, 48, "workflow-links.svg").contains("Workflow links"));
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    let selected = checkpoint(&state, 70, "workflow-join.svg");
    assert!(selected.contains("Summarize") && selected.contains("Start after all"));
    assert_eq!(state.handle_key(KeyCode::Esc), None);
    assert_eq!(state.handle_key(KeyCode::Down), None);
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    assert!(
        checkpoint(&state, 72, "workflow-stale.svg")
            .contains("This workflow revision or step is unavailable.")
    );
    state.set_forum_page(Some(thread("Withdrawn references".into())));
    assert!(checkpoint(&state, 42, "workflow-return.svg").contains("Withdrawn references"));
}

// spec[verify forum.view.documents]
#[test]
fn forum_navigation_restarts_the_view_and_keeps_post_fragments_literal() {
    use serde_json::json;
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    assert_eq!(
        state.handle_key(KeyCode::Char('3')),
        Some(TuiAction::LoadForum)
    );
    state.forum_thread = Some("thread".into());
    let cursor = json!({"post":"large","offset":700});
    let first = json!({"kind":"thread_view","title":"Reading","thread_id":"thread","status":"open",
        "posts":[{"id":"large","author":"A","created_at_secs":1,"body":"line\n".repeat(140)}],"next":cursor});
    state.set_forum_page(Some(serde_json::from_value(first).unwrap()));
    for _ in 0..130 {
        state.handle_key(KeyCode::Down);
    }
    assert!(checkpoint(&state, 52, "forum-first-page").contains("] next"));
    assert_eq!(state.handle_key(KeyCode::Char('[')), None);
    assert_eq!(
        state.handle_key(KeyCode::Char(']')),
        Some(TuiAction::LoadForum)
    );
    let partial = "```vapor-view-v1\n{\"kind\":\"key_value_card\",\"title\":\"False card\",\"rows\":[[\"Result\",\"Passed\"]]}\n```";
    let second = json!({"kind":"thread_view","title":"Reading","thread_id":"thread","status":"open",
        "posts":[{"id":"large","author":"A","created_at_secs":1,"body":partial},
                 {"id":"last","author":"B","created_at_secs":2,"body":"line\n".repeat(55)}],"start":cursor});
    state.set_forum_page(Some(serde_json::from_value(second).unwrap()));
    let rendered = checkpoint(&state, 52, "forum-next-page");
    assert!(
        rendered.contains("vapor-view-v1") && rendered.contains("[ previous"),
        "{rendered}"
    );
    assert_eq!(state.handle_key(KeyCode::Char(']')), None);
    assert_eq!(
        state.handle_key(KeyCode::Char('[')),
        Some(TuiAction::LoadForum)
    );
    assert_eq!(state.handle_key(KeyCode::Esc), Some(TuiAction::LoadForum));
    assert_eq!(state.forum_thread, None);
}
