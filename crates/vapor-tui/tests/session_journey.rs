// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Replays keypresses against the production reducer and Ratatui renderer.
use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend};
#[path = "documents/app_proposal.rs"]
mod app_proposal;
#[path = "documents/combined_list.rs"]
mod combined_list;
#[path = "documents/directory.rs"]
mod directory;
#[path = "documents/forum_full.rs"]
mod forum_full;
#[path = "documents/generated_summary.rs"]
mod generated_summary;
#[path = "documents/kept_mission.rs"]
mod kept_mission;
#[path = "documents/keyboard.rs"]
mod keyboard;
#[path = "documents/link_edit.rs"]
mod link_edit;
#[path = "documents/meeting_transcript.rs"]
mod meeting_transcript;
#[path = "documents/mission_edit.rs"]
mod mission_edit;
#[path = "documents/mission_overview.rs"]
mod mission_overview;
#[path = "documents/mission_sessions.rs"]
mod mission_sessions;
#[path = "documents/music_takes.rs"]
mod music_takes;
#[path = "documents/note_details.rs"]
mod note_details;
#[path = "documents/reading_chips.rs"]
mod reading_chips;
#[path = "documents/scrolling.rs"]
mod scrolling;
#[path = "documents/session_list.rs"]
mod session_list;
#[path = "documents/session_windows.rs"]
mod session_windows;
mod support;
#[path = "documents/tab_titles.rs"]
mod tab_titles;
use std::time::{Duration, Instant};
use support::checkpoint;
use vapor_proto::{AttentionKind, PoolSnapshot, TaskAttention, TaskRecord};
use vapor_tui::{GraphicsMode, TuiAction, TuiState, ui};

// spec[verify onboarding.first-run.cli]
// spec[verify onboarding.harness.first]
// spec[verify onboarding.harness.several]
// spec[verify harness.provider.grouping]
// spec[verify routing.config.visible]
#[test]
fn first_run_needs_consent_for_service_and_import_and_can_recover() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use vapor_proto::ProviderKind;
    use vapor_tui::onboarding::{Action, Panel, Step, SummarySetup};

    let mut panel = Panel::new(Step::Install).with_opencode(true);
    let first = support::surface(100, "first-run-service.svg", |f| panel.draw(f));
    for hint in [
        "i Install",
        "o OpenCode · local or paid",
        "Esc Skip",
        "q Quit",
    ] {
        assert!(first.contains(hint), "{first}");
    }
    assert_eq!(panel.key(KeyCode::Enter), None);
    assert_eq!(panel.key(KeyCode::Char('i')), Some(Action::Install));
    let busy = support::surface(30, "first-run-wait.svg", |f| panel.draw(f));
    assert!(
        busy.contains("Installing") && busy.contains("q Quit"),
        "{busy}"
    );
    assert_eq!(panel.key(KeyCode::Char('i')), None);
    panel.update(Step::AddHarnesses);
    let add = support::surface(30, "first-run-add.svg", |f| panel.draw(f));
    for phrase in [
        "Add harnesses",
        "Claude Code",
        "Codex",
        "Antigravity",
        "f Find and import",
        "o OpenCode · local or paid",
        "Esc Skip",
    ] {
        assert!(add.contains(phrase), "{add}");
    }
    let (row, line) = add
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("f Find and import"))
        .unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: line.find("f Find and import").unwrap() as u16,
        row: row as u16,
        modifiers: KeyModifiers::empty(),
    };
    assert_eq!(
        panel.mouse(MouseEvent {
            modifiers: KeyModifiers::ALT,
            ..click
        }),
        None
    );
    assert_eq!(panel.mouse(click), Some(Action::Import));
    assert_eq!(panel.mouse(click), None);
    panel.update(Step::SignIn);
    let empty = support::surface(30, "first-run-empty.svg", |f| panel.draw(f));
    assert!(
        empty.contains("Sign in") && empty.contains("f Find and import"),
        "{empty}"
    );
    assert!(empty.contains("second terminal"), "{empty}");
    assert_eq!(panel.key(KeyCode::Char('f')), Some(Action::Import));
    panel.update(Step::Routing {
        ready: vec![ProviderKind::Codex; 2],
        unavailable: 0,
        preferences: Some(Default::default()),
    });
    let routing = support::surface(30, "first-run-routing.svg", |f| panel.draw(f));
    for phrase in [
        "Set up routing",
        "Codex",
        "2 harnesses",
        "vapor codex",
        "Enter Summaries",
        "d Details",
    ] {
        assert!(routing.contains(phrase), "{routing}");
    }
    assert!(!routing.contains("Mission") && !routing.contains("Fable"));
    assert_eq!(panel.key(KeyCode::Char('d')), None);
    let details = support::surface(100, "first-run-details.svg", |f| panel.draw(f));
    for phrase in ["Fable", "Astra", "Routine", "Esc Back"] {
        assert!(details.contains(phrase), "{details}");
    }
    assert_eq!(panel.key(KeyCode::Esc), None);
    assert_eq!(panel.key(KeyCode::Esc), None);
    assert_eq!(panel.key(KeyCode::Char('f')), Some(Action::Import));
    panel.update(Step::Retry("The service stopped during import."));
    let retry = support::surface(30, "first-run-retry.svg", |f| panel.draw(f));
    assert!(
        retry.contains("r Retry") && retry.contains("Esc Skip"),
        "{retry}"
    );
    assert_eq!(panel.key(KeyCode::Char('f')), None);
    assert_eq!(panel.key(KeyCode::Char('r')), Some(Action::Retry));

    // spec[verify summary.turn.automatic] spec[verify helper.vendor-setting]
    panel.update(Step::Routing {
        ready: vec![ProviderKind::Claude, ProviderKind::Codex],
        unavailable: 0,
        preferences: Some(Default::default()),
    });
    assert_eq!(panel.key(KeyCode::Enter), Some(Action::SummaryStatus));
    panel.update(Step::Summaries(SummarySetup::new(
        "studio".into(),
        vec![
            ("sonnet".into(), vec!["low".into(), "medium".into()]),
            (
                "claude-sonnet-4-6".into(),
                vec!["low".into(), "high".into()],
            ),
        ],
    )));
    let options = support::surface(100, "first-run-summaries.svg", |f| panel.draw(f));
    for hint in [
        "Recommended",
        "Claude Code only",
        "s Review summaries",
        "o Original replies",
        "m Model",
        "e Effort",
    ] {
        assert!(options.contains(hint), "{options}");
    }
    for key in ['a', 'm', 'e', 's'] {
        assert_eq!(panel.key(KeyCode::Char(key)), None);
    }
    let review = support::surface(80, "first-run-consent.svg", |f| panel.draw(f));
    for phrase in [
        "Codex",
        "Antigravity",
        "claude-sonnet-4-6",
        "high reasoning effort",
        "2 fuel per turn",
        "y Send to Claude Sonnet",
    ] {
        assert!(review.contains(phrase), "{review}");
    }
    assert_eq!(panel.key(KeyCode::Esc), None);
    let originals = support::surface(30, "first-run-originals.svg", |f| panel.draw(f));
    assert!(originals.contains("o Original replies"), "{originals}");
    assert_eq!(panel.key(KeyCode::Char('y')), None);
    assert_eq!(
        panel.key(KeyCode::Char('o')),
        Some(Action::Originals("studio".into()))
    );
    assert_eq!(panel.key(KeyCode::Char('o')), None);
}

fn task(id: &str, title: &str, state: &str) -> TaskRecord {
    serde_json::from_value(serde_json::json!({
        "id": id, "title": title, "state": state, "provider":"codex", "project":"Terminal",
        "prompt":"Check the session browser on two screens.", "cwd":"/demo/terminal",
        "rex_session":"demo", "headline":"Read the search results", "created_at_secs":12, "updated_at_secs":20
    })).unwrap()
}

fn bind_summary(task: &mut TaskRecord) {
    task.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({"provider":"codex","id":"11111111-1111-1111-1111-111111111111"}),
    );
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

// spec[verify session.summary.generated+2] spec[verify summary.pending.original]
// spec[verify session.grid.activity] spec[verify session.live.freshness]
// spec[verify session.timeline.live-history] spec[verify session.activity.thinking-first]
#[test]
fn find_session_then_recover_the_current_chapter_after_a_wrapper_change() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut sample = task("a", "Check the preset", "working");
    bind_summary(&mut sample);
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
                "trail_session_id":"codex:22635b11502532f4bbc60355",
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
    let mut feed = vapor_tui::surface_feed::SurfaceProjection::default();
    let mut update = |state: &mut TuiState, sequence: u64, task: &TaskRecord| {
        let event = serde_json::json!({
            "kind":"event", "sequence":sequence,
            "body":vapor_proto::PoolEvent::TaskUpdated(task.clone())
        });
        feed.receive(state, &serde_json::to_vec(&event).unwrap())
            .unwrap();
    };
    sample.headline = "Thinking".into();
    update(&mut state, 1, &sample);
    let pending = checkpoint(&state, 110, "summary-pending.svg");
    assert!(pending.contains("Try portrait."));
    assert!(pending.contains("Portrait preview fits."));
    assert!(pending.contains("Summarizing"));
    assert_eq!(pending.matches("Width verified.").count(), 2);
    assert!(pending.contains("Thinking"));
    assert!(!pending.contains("Reading files"));
    assert!(pending.contains("Check both screen sizes."));
    assert!(pending.find("Check both screen sizes.") < pending.rfind("Width verified."));
    assert!(pending.rfind("Width verified.") < pending.find("Try portrait."));
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Enter);
    assert!(state.detail_open);
    let mut compact = Terminal::new(TestBackend::new(54, 13)).unwrap();
    compact.draw(|frame| ui::draw_frame(frame, &state)).unwrap();
    let short = compact
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(
        short.contains("Thinking") && !short.contains("Reading files"),
        "{short}"
    );
    assert!(short.contains("Try portrait."));
    assert!(short.contains("Portrait preview fits."));
    state.handle_key(KeyCode::Esc);
    rows.sessions[0].pending_turn = None;
    rows.sessions[0].pending_from = None;
    state.apply_session_summaries(&read, Some(rows.clone()));
    state.set_terminal_width(110);
    let mut working = sample.clone();
    working.headline.clear();
    update(&mut state, 2, &working);
    let fallback = checkpoint(&state, 110, "summary-no-label.svg");
    assert!(
        fallback.contains("Working") && !fallback.contains("Thinking"),
        "{fallback}"
    );
    assert_eq!(fallback.matches("Width verified.").count(), 2);
    let mut waiting = sample.clone();
    waiting.state = vapor_proto::TaskState::Waiting;
    update(&mut state, 3, &waiting);
    let ready = checkpoint(&state, 110, "summary-ready.svg");
    assert_eq!(ready.matches("Waiting").count(), 2);
    assert!(!ready.contains("Thinking"));
    // The current chapter remains searchable without changing either heading.
    assert_eq!(ready.matches("Check the preset").count(), 2, "{ready}");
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
    assert!(!next.contains("Waiting"));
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
        bind_summary(&mut sample);
        sample.host_id = Some(vapor_proto::HostId("studio".into()));
        sample.session_id = Some(vapor_proto::SessionId(id.into()));
        tasks.push(sample);
        rows.sessions.push(serde_json::from_value(serde_json::json!({
            "task_id":id,"session_id":id,"source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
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
    let scope = state
        .visible_sessions(ratatui::layout::Rect::new(0, 0, 110, 22))
        .ids_for(Some("studio"));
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
    assert!(matches.contains("Original request"));
    assert!(matches.contains("Chapter · Tablet north"));
    assert!(matches.contains("Tablet south"));
    state.handle_key(KeyCode::Char('x'));
    assert_eq!(state.sessions.total_matching, 0);
    let hidden = state
        .visible_sessions(ratatui::layout::Rect::new(0, 0, 110, 22))
        .ids_for(Some("studio"));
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
    let narrowed = state
        .visible_sessions(ratatui::layout::Rect::new(0, 0, 110, 22))
        .ids_for(Some("studio"));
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
        serde_json::json!({"provider":"codex","id":"11111111-1111-1111-1111-111111111111","account_id":"codex:first"}),
    );
    let rows: vapor_proto::chapters::SessionSummaries =
        serde_json::from_value(serde_json::json!({
            "host_id":"studio",
            "sessions":[{
                "task_id":"owner","session_id":"wrapper","source":"supplied_digests",
                "trail_session_id":"codex:22635b11502532f4bbc60355",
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
            if name == "idle" {
                assert!(
                    frame.contains("quit."),
                    "First-use note cut off at {cols}:\n{frame}"
                );
            }
            if name == "failed" {
                assert!(
                    frame.contains("again."),
                    "Retry instruction cut off at {cols}:\n{frame}"
                );
            }
            if name == "finishing" {
                assert!(!frame.contains("Esc pause"));
            }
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
    let mut slots = std::collections::BTreeMap::new();
    slots.insert(
        "a".into(),
        [
            (S::SESSION_ROW_BADGES.into(), badge),
            (S::SESSION_ROW_CONTEXT_MENU.into(), action),
        ]
        .into_iter()
        .collect(),
    );
    state.set_session_slots(None, &["a".into()], slots);
    state.set_terminal_width(72);
    assert!(checkpoint(&state, 72, "lens-row.svg").contains("Build passed"));
    state.handle_key(KeyCode::Char('.'));
    assert!(checkpoint(&state, 72, "lens-menu.svg").contains("Inspect result"));
    state.handle_key(KeyCode::Enter);
    assert!(checkpoint(&state, 72, "lens-detail.svg").contains("Session detail"));
    state.handle_key(KeyCode::Esc);
    state.set_session_slots(None, &[], Default::default());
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
    state.set_session_slots(
        None,
        &[],
        [(
            String::new(),
            [(UiSlotId::COMPOSER_TEXT_TRANSFORMS.into(), action)].into(),
        )]
        .into(),
    );
    assert!(checkpoint(&state, 72, "draft-transform.svg").contains("F4 Quote lines"));
    assert!(state.handle_key(KeyCode::F(4)).is_none());
    assert_eq!(state.draft, "> one\n> two");
    assert_eq!(state.editor, InputMode::Composer);
    state.handle_key(KeyCode::Char('!'));
    assert_eq!(state.draft, "> one\n> two!");
    assert!(checkpoint(&state, 72, "draft-edited.svg").contains("> two!"));
    state.set_session_slots(None, &[], Default::default());
    state.handle_key(KeyCode::F(4));
    assert_eq!(state.draft, "> one\n> two!");
}

fn chart_state(mode: GraphicsMode) -> TuiState {
    use vapor_proto::{DrawCmd, UiSlotId, ViewNode};
    let mut state = TuiState::new(Default::default(), mode, "Rex", "Local");
    state.update_tasks(vec![task("a", "Weather chart", "working")]);
    state.set_terminal_width(72);
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Enter);
    let mut slot = std::collections::BTreeMap::new();
    slot.insert(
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
    state.set_session_slots(None, &["a".into()], [("a".into(), slot)].into());
    state
}

// spec[verify summary.media.render]
#[test]
fn monochrome_canvas_keeps_the_chart_and_typed_blocks_distinct() {
    let mut state = chart_state(GraphicsMode::UnicodeTruecolor);
    state.no_color = true;
    let chart = checkpoint(&state, 72, "mono-chart.svg");
    assert!(chart.contains("Weather chart") && chart.contains("120×48"));
    // Sample the middle of each bar. Both half-cell edges and four distinct
    // heights should survive the conversion to monochrome.
    let heights = [5, 13, 22, 31].map(|x| {
        chart
            .lines()
            .filter(|row| row.chars().nth(x) == Some('▓'))
            .count()
    });
    assert_eq!(heights, [2, 3, 4, 5], "{chart}");
    assert!(chart.contains('▀') && chart.contains('▄'), "{chart}");
    assert!(ui::render_kitty_overlay(&state, ratatui::layout::Rect::new(0, 0, 72, 22)).is_none());
    state.handle_key(KeyCode::Esc);
    state.set_terminal_width(30);
    state.handle_key(KeyCode::Char('/'));
    let text = "A▀▄█░┃界";
    for key in text.chars() {
        state.handle_key(KeyCode::Char(key));
    }
    let search = support::sized_surface(30, 12, "mono-search.svg", |f| ui::draw_frame(f, &state));
    assert!(
        search.contains(text) && search.contains("Search sessions"),
        "{search}"
    );
    let mut terminal = Terminal::new(TestBackend::new(30, 12)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, &state)).unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(
        cursor.x,
        3 + unicode_width::UnicodeWidthStr::width(text) as u16
    );
    assert_eq!(
        terminal.backend().buffer()[(cursor.x - 2, cursor.y)].symbol(),
        "界"
    );
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.selected_task().unwrap().id, "a");
}

#[test]
fn plugin_canvas_raster_is_visible_and_cleared_when_leaving_detail() {
    let mut state = chart_state(GraphicsMode::KittyGraphics);
    assert!(checkpoint(&state, 72, "lens-chart.svg").contains('▀'));
    let screen = ratatui::layout::Rect::new(0, 0, 72, 22);
    assert!(
        ui::render_kitty_overlay(&state, screen)
            .unwrap()
            .contains("f=100,i=")
    );
    state.handle_key(KeyCode::Esc);
    assert!(!checkpoint(&state, 72, "lens-chart-back.svg").contains('▀'));
    // Returning to the compact list removes the canvas; the provider mark remains.
    let overlay = ui::render_kitty_overlay(&state, screen).unwrap();
    assert_eq!(overlay.matches("a=T,").count(), 1);
    assert!(overlay.contains("c=2,r=1,C=1,"));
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
    assert!(
        web.contains("Release chart") && web.contains("Open in Vapor") && web.contains("Esc pages"),
        "{web}"
    );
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
    state.set_terminal_width(54);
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
    state.set_terminal_width(30);
    let tabs = checkpoint(&state, 30, "pointer-session-return.svg");
    assert!(tabs.contains("1 Sessions") && tabs.contains("5 Missions") && tabs.contains("q Quit"));
    let plugins = tabs.lines().last().unwrap().find("4 Plugins").unwrap() as u16;
    assert_eq!(
        state.handle_mouse(mouse(M::Down(MouseButton::Left), plugins, 21)),
        Some(TuiAction::LoadPlugins)
    );
    state.set_terminal_width(54);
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

fn click_label(state: &mut TuiState, frame: &str, label: &str) {
    assert_eq!(activate_label(state, frame, label), None);
}

fn activate_label(state: &mut TuiState, frame: &str, label: &str) -> Option<TuiAction> {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (row, line) = frame
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(label))
        .unwrap();
    let before = line.split_once(label).unwrap().0;
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: unicode_width::UnicodeWidthStr::width(before) as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    state.handle_mouse(event)
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn empty_sessions_always_offer_a_next_action() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Char('1'));
    for key in [KeyCode::Enter, KeyCode::Tab] {
        assert_eq!(state.handle_key(key), None);
        assert!(!state.detail_open);
    }
    let empty = checkpoint(&state, 54, "sessions-start.svg");
    assert!(
        empty.contains("No tracked sessions") && empty.contains("n New prompt"),
        "{empty}"
    );
    assert!(!empty.contains("Enter detail") && !empty.contains("Esc back"));
    click_label(&mut state, &empty, "n New prompt");
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('n'));
    let editor = checkpoint(&state, 54, "sessions-compose.svg");
    assert!(
        editor.contains("F2 dictate")
            && !editor.contains("q Quit")
            && !editor.contains("Enter send"),
        "{editor}"
    );
    assert!(
        editor.contains("Describe the work") && !editor.contains("No tracked sessions"),
        "{editor}"
    );
    assert!(state.draft.is_empty());
    state.handle_key(KeyCode::Char('q'));
    state.handle_key(KeyCode::Char('1'));
    assert_eq!(state.draft, "q1");
    let draft = checkpoint(&state, 30, "sessions-draft.svg");
    assert!(
        draft.contains("Enter send") && draft.contains("Esc close"),
        "{draft}"
    );
    state.handle_key(KeyCode::Esc);
    assert!(!state.should_quit);
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn compact_detail_survives_search_and_host_loss() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.set_terminal_width(54);
    state.update_tasks(vec![task("a", "Review sidebar", "working")]);
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Enter);
    assert!(state.detail_open);
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('z'));
    assert!(!state.detail_open);
    let search = checkpoint(&state, 54, "sessions-filter.svg");
    assert!(
        search.contains("No matching sessions") && search.contains("Esc clear"),
        "{search}"
    );
    assert!(!search.contains("q Quit") && !search.contains("↑↓ select"));
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Enter);
    assert!(!state.detail_open);
    let stalled = checkpoint(&state, 54, "sessions-no-matches.svg");
    click_label(&mut state, &stalled, "Esc clear search");
    assert_eq!(state.sessions.total_matching, 1);
    state.handle_key(KeyCode::Enter);
    state.update_tasks(vec![]);
    assert!(!state.detail_open);
    state.set_terminal_width(110);
    let lost = checkpoint(&state, 110, "sessions-disconnected.svg");
    assert!(lost.contains("No tracked sessions") && lost.contains("n New prompt"));
    assert!(!lost.contains("Session detail") && !lost.contains("Review sidebar"));
}

fn compact_sessions(rows: Vec<TaskRecord>) -> TuiState {
    let mut snapshot = vapor_proto::PoolSnapshot::default();
    snapshot.metadata.insert("rex-panel".into(), "1".into());
    let mut state = TuiState::new(snapshot, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Char('1'));
    state.update_tasks(rows);
    state
}

fn host_session(host: &str) -> TaskRecord {
    let mut row = task("shared", host, "working");
    row.host_id = Some(vapor_proto::HostId(host.into()));
    row.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    row
}

fn session_frame(state: &TuiState) -> String {
    let mut view = Terminal::new(TestBackend::new(54, 22)).unwrap();
    view.draw(|f| ui::draw_frame(f, state)).unwrap();
    view.backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn install_studio_lens(state: &mut TuiState) {
    use vapor_proto::{UiSlotId as S, ViewNode};
    let badge = |s: &str| ViewNode::BadgePill {
        label: s.into(),
        accent_hex: "#ff9900".into(),
    };
    let action = |id: &str, label: &str| ViewNode::ActionButton {
        id: id.into(),
        label: label.into(),
        shortcut: None,
        accent_hex: None,
    };
    let mut slots = std::collections::BTreeMap::new();
    slots.insert(
        "shared".into(),
        [
            (S::SESSION_ROW_BADGES.into(), badge("Badge one")),
            (S::SESSION_DETAIL_BODY_CARDS.into(), badge("Body one")),
            (
                S::SESSION_ROW_CONTEXT_MENU.into(),
                action("composer.open", "Draft one"),
            ),
        ]
        .into_iter()
        .collect(),
    );
    slots.insert(
        String::new(),
        [(
            S::COMPOSER_TEXT_TRANSFORMS.into(),
            action("composer.quote", "Quote lines"),
        )]
        .into(),
    );
    state.set_session_slots(Some("studio"), &["shared".into()], slots);
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn host_visuals_do_not_follow_an_id_to_another_host_or_wrapper() {
    let row = host_session("studio");
    let mut rebound = row.clone();
    rebound.session_id = Some(vapor_proto::SessionId("other".into()));
    let mut switched = row.clone();
    switched.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({"provider":"codex","id":"other","account_id":"codex:second"}),
    );
    for next in [host_session("laptop"), rebound, switched] {
        let mut state = compact_sessions(vec![row.clone()]);
        install_studio_lens(&mut state);
        assert!(session_frame(&state).contains("Badge one"));
        state.handle_key(KeyCode::Enter);
        assert!(session_frame(&state).contains("Body one"));
        state.handle_key(KeyCode::Esc);
        state.update_tasks(vec![next]);
        assert!(!session_frame(&state).contains("Badge one"));
        state.handle_key(KeyCode::Char('.'));
        assert!(!session_frame(&state).contains("Draft one"));
        state.handle_key(KeyCode::Enter);
        assert!(state.detail_open);
        assert!(!session_frame(&state).contains("Body one"));
        state.update_tasks(vec![row.clone()]);
        assert!(!session_frame(&state).contains("Body one"));
        assert!(!session_frame(&state).contains("Badge one"));
        state.handle_key(KeyCode::Char('n'));
        state.draft = "review".into();
        state.handle_key(KeyCode::F(4));
        assert_eq!(state.draft, "> review");
    }
}

#[test]
fn host_visuals_only_decorate_one_row_when_hosts_reuse_an_id() {
    let mut local = host_session("studio");
    local.updated_at_secs += 1;
    let mut state = compact_sessions(vec![local, host_session("laptop")]);
    let area = ratatui::layout::Rect::new(0, 0, 54, 22);
    let list = state.visible_sessions(area);
    assert_eq!(list.first_host(), Some("studio"));
    assert_eq!(list.ids_for(Some("studio")), ["shared"]);
    assert_eq!(list.ids_for(Some("laptop")), ["shared"]);
    assert!(list.ids_for(None).is_empty());
    install_studio_lens(&mut state);
    assert_eq!(session_frame(&state).matches("Badge one").count(), 1);
    state.handle_key(KeyCode::Enter);
    assert!(session_frame(&state).contains("Body one"));
    state.handle_key(KeyCode::Char('j'));
    assert_eq!(state.selected_task().unwrap().title, "laptop");
    let detail = state.visible_sessions(area);
    assert_eq!(detail.first_host(), Some("laptop"));
    assert!(detail.ids_for(Some("studio")).is_empty());
    assert_eq!(detail.ids_for(Some("laptop")), ["shared"]);
    assert!(!session_frame(&state).contains("Body one"));
    state.handle_key(KeyCode::Char('.'));
    assert!(!session_frame(&state).contains("Draft one"));
}

#[test]
fn host_visuals_close_the_menu_if_a_refresh_replaces_its_actions() {
    let mut state = compact_sessions(vec![host_session("studio")]);
    install_studio_lens(&mut state);
    state.handle_key(KeyCode::Char('.'));
    assert!(session_frame(&state).contains("Draft one"));
    install_studio_lens(&mut state);
    assert_eq!(state.editor, vapor_app_core::InputMode::ContextMenu);
    state.set_session_slots(Some("studio"), &["shared".into()], Default::default());
    assert_eq!(state.editor, vapor_app_core::InputMode::Normal);
    assert!(!state.detail_open);
}

// spec[verify summary.pending.original]
#[test]
fn host_visuals_skip_hidden_local_originals_and_late_replies() {
    let mut local = host_session("studio");
    bind_summary(&mut local);
    local.updated_at_secs += 1;
    let mut neighbor = host_session("studio");
    bind_summary(&mut neighbor);
    neighbor.id = "neighbor".into();
    neighbor.title = "Neighbor".into();
    let rows: vapor_proto::chapters::SessionSummaries = serde_json::from_value(serde_json::json!({
        "host_id":"studio", "sessions":[{
            "task_id":"shared", "session_id":"wrapper", "source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":1,"title":"Local chapter","summary":"Local text."},
            "latest_turn":{"turn":1,"exchange_id":"a","summary":"Local result."},
            "pending_from":2,
            "pending_turn":{"turn":2,"exchange_id":"b","request":"Private request.","response":"Private response."}
        }]
    })).unwrap();
    for other in [host_session("laptop"), neighbor] {
        let mut state = compact_sessions(vec![local.clone(), other.clone()]);
        let area = ratatui::layout::Rect::new(0, 0, 54, 22);
        state.handle_key(KeyCode::Enter);
        let read = state
            .summary_query(
                "studio",
                &state.visible_sessions(area).ids_for(Some("studio")),
            )
            .unwrap();
        assert!(read.query.accepts(&rows));
        assert!(state.apply_session_summaries(&read, Some(rows.clone())));
        assert!(session_frame(&state).contains("Private request."));
        state.handle_key(KeyCode::Char('j'));
        assert_eq!(state.selected_task().unwrap().title, other.title);
        assert!(!state.has_pending_turns());
        assert!(!state.apply_session_summaries(&read, Some(rows.clone())));
        assert!(!session_frame(&state).contains("Private request."));
        let next = state.summary_query(
            "studio",
            &state.visible_sessions(area).ids_for(Some("studio")),
        );
        if other.id == "neighbor" {
            let next = next.unwrap();
            assert_eq!(next.query.tasks.len(), 1);
            assert_eq!(next.query.tasks[0].task_id, "neighbor");
        } else {
            assert!(next.is_none());
        }
        state.handle_key(KeyCode::Char('k'));
        assert!(!session_frame(&state).contains("Private request."));
    }
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn navigation_refresh_does_not_open_another_match_when_a_title_changes() {
    let mut first = task("a", "Check tablet", "working");
    let other = task("b", "Repair tablet", "working");
    let mut state = compact_sessions(vec![first.clone(), other.clone()]);
    for key in "/tablet".chars() {
        state.handle_key(KeyCode::Char(key));
    }
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Enter);
    assert!(state.detail_open);
    assert_eq!(state.selected_task().unwrap().id, "a");
    first.title = "Check keyboard".into();
    state.update_tasks(vec![first, other]);
    assert_eq!(state.selected_task().unwrap().id, "b");
    assert!(!state.detail_open);
}

#[test]
fn navigation_refresh_closes_a_menu_before_another_session_takes_its_place() {
    for rows in [vec![], vec![task("b", "Other", "working")]] {
        let mut state = compact_sessions(vec![task("a", "Original", "working")]);
        state.handle_key(KeyCode::Char('.'));
        assert_eq!(state.editor, vapor_app_core::InputMode::ContextMenu);
        state.update_tasks(rows);
        assert_eq!(state.editor, vapor_app_core::InputMode::Normal);
        assert!(!state.detail_open);
    }
}

#[test]
fn navigation_refresh_keeps_a_host_local_id_bound_to_the_chosen_row() {
    let mut first = task("same", "First", "working");
    let mut other = task("same", "Other", "working");
    first.host_id = Some(vapor_proto::HostId("one".into()));
    other.host_id = Some(vapor_proto::HostId("two".into()));
    first.updated_at_secs += 1;
    for live in [true, false] {
        let mut state = compact_sessions(vec![other.clone(), first.clone()]);
        state.handle_key(KeyCode::Enter);
        assert!(state.detail_open);
        assert_eq!(state.selected_task().unwrap().title, "First");
        state.handle_key(KeyCode::Char('j'));
        assert_eq!(state.selected_task().unwrap().title, "Other");
        assert!(state.detail_open);
        if live {
            let mut feed = vapor_tui::surface_feed::SurfaceProjection::default();
            let frame = serde_json::json!({"kind":"event","body":{"type":"task_removed","task_id":"same","host_id":"two"}});
            feed.receive(&mut state, &serde_json::to_vec(&frame).unwrap())
                .unwrap();
        } else {
            state.update_tasks(vec![first.clone()]);
        }
        assert!(!state.detail_open);
        assert_eq!(state.selected_task().unwrap().title, "First");
    }
}

// spec[verify session.title.automatic]
#[test]
fn navigation_refresh_does_not_load_private_views_behind_the_composer() {
    let mut row = task("one", "Review", "working");
    bind_summary(&mut row);
    row.host_id = Some(vapor_proto::HostId("studio".into()));
    row.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    let mut state = compact_sessions(vec![row]);
    let area = ratatui::layout::Rect::new(0, 0, 54, 22);
    let ids = state.visible_sessions(area).ids_for(Some("studio"));
    assert!(state.summary_query("studio", &ids).is_some());
    state.handle_key(KeyCode::Char('n'));
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
    assert!(!state.showing_sessions());
    assert!(
        state
            .visible_sessions(area)
            .ids_for(Some("studio"))
            .is_empty()
    );
    assert!(state.summary_query("studio", &ids).is_none());
    state.handle_key(KeyCode::Esc);
    assert!(state.summary_query("studio", &ids).is_some());
}

#[test]
fn navigation_refresh_reaches_the_end_beyond_a_terminal_coordinate() {
    let mut row = task("one", "Long prompt", "working");
    row.prompt = format!(
        "start{}{}tail-marker",
        "\n".repeat(65_510),
        "x\n".repeat(32)
    );
    let mut state = compact_sessions(vec![row]);
    let mut screen = Terminal::new(TestBackend::new(54, 22)).unwrap();
    state.handle_key(KeyCode::Enter);
    screen.draw(|f| ui::draw_frame(f, &state)).unwrap();
    state.handle_key(KeyCode::End);
    screen.draw(|f| ui::draw_frame(f, &state)).unwrap();
    let text: String = screen
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("tail-marker"));
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn a_live_removal_closes_only_the_missing_detail() {
    use vapor_tui::surface_feed::SurfaceProjection;
    let mut feed = SurfaceProjection::default();
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Char('1'));
    state.update_tasks(
        ["a", "b", "c"]
            .into_iter()
            .map(|id| {
                let mut row = task(id, id, "working");
                row.host_id = Some(vapor_proto::HostId("studio".into()));
                row
            })
            .collect(),
    );
    let mut remove = |state: &mut TuiState, id: &str| {
        let frame = serde_json::json!({
            "kind": "event",
            "body": {"type":"task_removed","task_id":id,"host_id":"studio"}
        });
        feed.receive(state, &serde_json::to_vec(&frame).unwrap())
            .unwrap();
    };
    state.handle_key(KeyCode::Enter);
    assert!(state.detail_open);
    remove(&mut state, "c");
    assert!(state.detail_open);
    remove(&mut state, "a");
    assert!(!state.detail_open);
    assert_eq!(state.selected_task().unwrap().id, "b");
    state.handle_key(KeyCode::Enter);
    remove(&mut state, "b");
    assert!(!state.detail_open);
    assert!(state.selected_task().is_none());
}

// spec[verify ui.navigation.compact-detail]
#[test]
fn read_a_long_session_without_changing_selection() {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    for width in [30, 54] {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Local",
        );
        state.set_terminal_width(width);
        state.handle_key(KeyCode::Char('1'));
        let mut first = task("a", "Deployment review", "working");
        first.prompt = format!("{}Final note", "Review the staging run. ".repeat(60));
        let other = task("b", "Second session", "working");
        state.update_tasks(vec![first.clone(), other.clone()]);
        state.handle_key(KeyCode::Enter);
        let top = checkpoint(&state, width, &format!("detail-first-{width}.svg"));
        assert!(top.contains("Sessions (2)"), "{top}");
        assert!(
            top.contains("PgDn more") && !top.contains("Final note"),
            "{top}"
        );
        if width == 30 {
            click_label(&mut state, &top, "PgDn more");
        } else {
            state.handle_key(KeyCode::PageDown);
        }
        assert_eq!(state.selected_task().unwrap().id, "a");
        for _ in 0..12 {
            state.handle_key(KeyCode::PageDown);
        }
        let tail = checkpoint(&state, width, &format!("detail-last-{width}.svg"));
        assert!(
            tail.contains("Final note") && tail.contains("PgUp") && tail.contains("Esc top"),
            "{tail}"
        );
        assert!(!tail.contains("PgDn more"));
        state.handle_key(KeyCode::Esc);
        assert!(state.detail_open);
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 6,
            row: 9,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(state.handle_mouse(mouse), None);
        assert_eq!(state.selected_task().unwrap().id, "a");
        state.handle_key(KeyCode::Esc);
        assert!(
            state.detail_open,
            "The wheel scrolls the detail without moving the selection"
        );
        state.handle_key(KeyCode::End);
        click_label(&mut state, &tail, "‹ Sessions");
        assert!(!state.detail_open);
        assert_eq!(state.selected_task().unwrap().id, "a");
        state.handle_key(KeyCode::Enter);
        let mut terminal = Terminal::new(TestBackend::new(width, 22)).unwrap();
        terminal
            .draw(|frame| ui::draw_frame(frame, &state))
            .unwrap();
        state.handle_key(KeyCode::End);
        first.prompt = "Shorter after refresh".into();
        state.update_tasks(vec![first, other]);
        terminal
            .draw(|frame| ui::draw_frame(frame, &state))
            .unwrap();
        let cells = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(cells.contains("Shorter after refresh") && !cells.contains("PgUp"));
        assert_eq!(state.selected_task().unwrap().id, "a");
        state.handle_key(KeyCode::Esc);
        assert!(!state.detail_open);
    }
}

#[test]
fn escape_at_a_workspace_root_never_quits() {
    for tab in '1'..='5' {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Local",
        );
        state.handle_key(KeyCode::Char(tab));
        assert_eq!(state.handle_key(KeyCode::Esc), None);
        assert!(!state.should_quit, "Esc quit workspace {tab}");
        state.handle_key(KeyCode::Char('q'));
        assert!(state.should_quit);
    }
}

#[test]
fn wide_session_detail_cannot_consume_the_back_gesture_for_search() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.set_terminal_width(110);
    state.update_tasks(vec![task("a", "Review guide", "working")]);
    for key in [
        KeyCode::Char('1'),
        KeyCode::Char('/'),
        KeyCode::Char('g'),
        KeyCode::Enter,
    ] {
        state.handle_key(key);
    }
    let split = checkpoint(&state, 110, "sessions-split.svg");
    assert!(
        split.contains("Session detail") && split.contains("Esc clear"),
        "{split}"
    );
    assert!(!split.contains("Enter detail") && !split.contains("Esc back"));
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Esc);
    assert!(state.sessions.query.is_empty() && !state.should_quit);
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
    let list = checkpoint(&state, 60, "mission-list.svg");
    assert!(
        list.contains("Enter detail") && list.contains("p pause") && list.contains("w wake"),
        "{list}"
    );
    assert!(!list.contains("resume") && !list.contains("pages"));
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 60, "mission-detail.svg");
    assert!(!detail.contains("W Workflows"));
    for _ in 0..80 {
        state.handle_key(KeyCode::Down);
    }
    let end = checkpoint(&state, 30, "mission-end.svg");
    assert!(
        end.contains("Tested the package.") && end.contains("Esc back"),
        "{end}"
    );
    for label in [
        "Care for the guides",
        "Forum question q-release",
        "Try the installer",
        "1.00 owed",
    ] {
        assert!(detail.contains(label), "{label} missing from {detail}");
    }
    let workflow = &vapor_app_core::workflow_preview::catalog()[0];
    state.missions[0].brief.instructions = workflow.link(1).unwrap();
    assert!(checkpoint(&state, 54, "mission-linked.svg").contains("W Workflows"));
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
    let paused = checkpoint(&state, 60, "mission-paused.svg");
    assert!(
        paused.contains("paused") && paused.contains("p resume"),
        "{paused}"
    );
    assert!(!paused.contains("p pause") && !paused.contains("w wake"));
    assert_eq!(state.handle_key(KeyCode::Char('w')), None);
    state.missions[0].status = MissionStatus::Ended;
    let ended = checkpoint(&state, 60, "mission-ended.svg");
    assert!(
        ended.contains("ended")
            && !ended.contains("p pause")
            && !ended.contains("p resume")
            && !ended.contains("w wake"),
        "{ended}"
    );
    assert_eq!(state.handle_key(KeyCode::Char('p')), None);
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
fn forum_refresh_keeps_the_thread_identity_and_reveals_an_empty_list() {
    use serde_json::json;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    state.handle_key(KeyCode::Char('3'));
    let list = |titles: &[&str]| {
        let items = titles
            .iter()
            .map(|title| json!({"id":title, "title":title}))
            .collect::<Vec<_>>();
        serde_json::from_value(json!({"kind":"section_list","sections":[{"id":"threads","title":"Threads","items":items}]})).unwrap()
    };
    state.set_forum_page(Some(list(&["Release notes", "Review guide"])));
    state.handle_key(KeyCode::Down);
    state.set_forum_page(Some(list(&["Review guide", "Release notes"])));
    assert_eq!(state.forum_selection, 0);
    let refreshed = checkpoint(&state, 54, "forum-threads.svg");
    assert!(refreshed.contains("Review guide") && refreshed.contains("Enter open"));
    let mut behind = state.clone();
    behind.set_forum_page(Some(list(&["New thread", "Release notes"])));
    assert_eq!(behind.handle_key(KeyCode::Enter), None);
    assert!(behind.forum_thread.is_none());
    assert!(checkpoint(&behind, 54, "forum-replacement.svg").contains("New thread"));
    assert_eq!(
        behind.handle_key(KeyCode::Enter),
        Some(TuiAction::LoadForum)
    );
    assert_eq!(behind.forum_thread.as_deref(), Some("New thread"));

    let mut resized = state.clone();
    let title = "The last question about Cafe\u{301} hours\nFinal choice";
    resized.set_forum_page(Some(list(&["Release notes", title])));
    resized.handle_key(KeyCode::Down);
    let wide = checkpoint(&resized, 54, "forum-wide-thread.svg");
    assert!(
        wide.contains("about Cafe\u{301} hours") && wide.contains("Final choice"),
        "{wide}"
    );
    let narrow = checkpoint(&resized, 30, "forum-wrapped-thread.svg");
    assert!(
        narrow.contains("Cafe\u{301} hours") && narrow.contains("Final choice"),
        "{narrow}"
    );
    assert_eq!(
        resized.handle_key(KeyCode::Enter),
        Some(TuiAction::LoadForum)
    );
    assert_eq!(resized.forum_thread.as_deref(), Some(title));
    assert!(
        !refreshed.contains("PgUp") && refreshed.contains("r refresh"),
        "{refreshed}"
    );
    state.handle_key(KeyCode::PageDown);
    assert_eq!(state.handle_key(KeyCode::Enter), Some(TuiAction::LoadForum));
    assert_eq!(state.forum_thread.as_deref(), Some("Review guide"));
    assert_eq!(state.handle_key(KeyCode::Esc), Some(TuiAction::LoadForum));
    state.set_forum_page(Some(list(&[])));
    let empty = checkpoint(&state, 30, "forum-empty.svg");
    assert!(
        empty.contains("No threads")
            && !empty.contains("Enter open")
            && empty.contains("r refresh"),
        "{empty}"
    );
    assert_eq!(state.handle_key(KeyCode::Enter), None);
}

// spec[verify forum.view.documents]
#[test]
fn forum_switching_projects_with_a_thread_open_drops_its_page_and_cursor() {
    use serde_json::json;
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    let session = |project: &str| {
        let mut row = task("session", "Review", "working");
        row.project = project.into();
        row
    };
    state.update_tasks(vec![session("Garden")]);
    let enter = |state: &mut TuiState| {
        assert_eq!(
            state.handle_key(KeyCode::Char('3')),
            Some(TuiAction::LoadForum)
        );
    };
    enter(&mut state);
    let page = json!({"kind":"thread_view","title":"Plans","thread_id":"private","status":"open",
        "posts":[{"id":"note","author":"Alex","created_at_secs":1,"body":"Keep the map here"}],
        "next":{"post":"note","offset":5}});
    state.set_forum_page(Some(serde_json::from_value(page).unwrap()));
    assert_eq!(
        state.handle_key(KeyCode::Char(']')),
        Some(TuiAction::LoadForum)
    );
    state.handle_key(KeyCode::Char('1'));
    enter(&mut state);
    assert_eq!(state.forum_thread.as_deref(), Some("private"));
    assert!(state.forum_cursor().is_some());
    state.handle_key(KeyCode::Char('1'));
    state.update_tasks(vec![session("Kitchen")]);
    enter(&mut state);
    assert!(state.forum_thread.is_none() && state.forum_cursor().is_none());
    assert!(state.forum_page().is_none());
    let page = json!({"kind":"section_list","sections":[{"id":"threads","title":"Threads",
        "items":[{"id":"a","title":"Supplies"},{"id":"b","title":"Repair"}]}]});
    state.set_forum_page(Some(serde_json::from_value(page).unwrap()));
    state.handle_key(KeyCode::Down);
    let scoped = checkpoint(&state, 54, "forum-project.svg");
    assert!(
        scoped.contains("Forum · Kitchen") && !scoped.contains("Keep the map"),
        "{scoped}"
    );
    // A background session refresh must not change the destination of Enter.
    state.update_tasks(vec![]);
    assert_eq!(state.forum_project(), "Kitchen");
    assert_eq!(state.handle_key(KeyCode::Enter), Some(TuiAction::LoadForum));
    assert_eq!(state.forum_thread.as_deref(), Some("b"));
    enter(&mut state);
    assert_eq!(state.forum_project(), "Kitchen");
    assert_eq!(state.forum_thread.as_deref(), Some("b"));
    state.handle_key(KeyCode::Char('1'));
    enter(&mut state);
    assert!(state.forum_thread.is_none());
    assert_eq!(state.forum_selection, 0);
    assert!(state.forum_page().is_none());
    state.set_forum_page(None);
    state.status_message = Some("Host offline".into());
    let error = checkpoint(&state, 30, "forum-project-offline.svg");
    assert!(
        error.contains("Host offline") && error.contains("Forum · All projects"),
        "{error}"
    );
    assert!(!error.contains("No threads") && !error.contains("Supplies"));
    assert_eq!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::LoadForum)
    );
}

#[test]
fn forum_shows_only_populated_sections_and_teaches_where_discussions_appear() {
    use serde_json::json;
    let core = vapor_app_core::AppCoreStore::new_in_memory("test").unwrap();
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    state.handle_key(KeyCode::Char('3'));
    state.set_forum_page(Some(core.evaluate_page("forum", &json!({})).unwrap()));
    let empty = checkpoint(&state, 30, "forum-first-visit.svg");
    assert!(
        empty.contains("Forum · All projects") && empty.contains("Field"),
        "{empty}"
    );
    assert!(
        !empty.contains("PgUp") && !empty.contains("Decisions") && !empty.contains("Questions")
    );
    state.handle_key(KeyCode::PageDown);
    let question = json!({"questions":[{"id":"a","question":"Can we open the gate? Please confirm who has the key.","author":"Alex"}]});
    state.set_forum_page(Some(core.evaluate_page("forum", &question).unwrap()));
    let content = checkpoint(&state, 54, "forum-questions.svg");
    assert!(
        content.contains("Can we open the gate?")
            && content.contains("key.")
            && content.contains("by Alex"),
        "{content}"
    );
    assert!(
        !content.contains("No threads")
            && !content.contains("Decisions")
            && !content.contains("Claims")
    );
    assert!(!content.contains("Enter open") && !content.contains("Esc threads"));
    assert!(
        !content.contains("PgUp") && content.contains("r refresh"),
        "{content}"
    );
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
    let rendered = checkpoint(&state, 72, "forum-native-panel.svg");
    assert!(
        rendered.contains("Target: iPhone") && rendered.contains("Result: Passed"),
        "{rendered}"
    );
    assert!(!rendered.contains("key_value_card"));
    assert!(rendered.contains("Tab show source") && !rendered.contains("select thread"));
    state.handle_key(KeyCode::Tab);
    let source = checkpoint(&state, 72, "forum-source.svg");
    assert!(source.contains("vapor-view-v1") && source.contains("Tab show panels"));
    for _ in 0..40 {
        state.handle_key(KeyCode::Down);
    }
    let bottom = screen(&state, 23, 12);
    assert!(bottom.contains("```"), "{bottom}");
    state.handle_key(KeyCode::Tab);
    assert!(screen(&state, 72, 20).contains("Result: Passed"));
    state.set_forum_page(Some(page("illustration", forum_full::SKETCH)));
    let picture = support::sized_surface(110, 38, "forum-sketch.svg", |frame| {
        ui::draw_frame(frame, &state)
    });
    assert!(
        picture.contains("Draft") && picture.contains("Notes") && picture.contains("→"),
        "{picture}"
    );
    let compact = checkpoint(&state, 44, "forum-sketch-compact.svg");
    assert!(
        compact.contains("Review the draft") && !compact.contains("items"),
        "{compact}"
    );
    state.handle_key(KeyCode::Tab);
    let code = checkpoint(&state, 62, "forum-sketch-code.svg");
    assert!(
        code.contains("vapor-sketch") && code.contains("layout"),
        "{code}"
    );
    state.handle_key(KeyCode::Tab);
    state.set_forum_page(Some(page("other", "New text\u{1b}\u{202e}")));
    let changed = screen(&state, 72, 20);
    assert!(changed.contains("New text") && !changed.contains("Passed"));
    state.set_forum_page(None);
    state.status_message = Some("Studio is offline".into());
    let offline = checkpoint(&state, 42, "forum-offline.svg");
    assert!(
        !offline.contains("New text")
            && offline.contains("Studio is offline")
            && offline.contains("r refresh"),
        "{offline}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('r')),
        Some(TuiAction::LoadForum)
    );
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
    let screen = checkpoint(&state, 72, "forum-large-thread-last-post.svg");
    assert!(screen.contains("Final: Reached"), "{screen}");
}

#[test]
fn forum_claims_show_the_holder_fence_and_deadline_at_two_terminal_widths() {
    use vapor_proto::ViewNode;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('3'));
    let page: ViewNode = serde_json::from_value(serde_json::json!({
        "kind": "section_list", "sections": [{
            "id": "fenced_tasks", "title": "Active Fenced Claims", "items": [{
                "id": "claim.fixture", "title": "Check the guide",
                "subtitle": "pass-one · fence 7 · due 2026-12-11 10:11:12 UTC"
            }]
        }, {
            "id": "expired_claims", "title": "Expired claims", "items": [{
                "id": "claim.past", "title": "Review release notes",
                "subtitle": "pass-two · fence 9 · due 2026-12-11 08:00:00 UTC"
            }]
        }]
    }))
    .unwrap();
    state.set_forum_page(Some(page));
    for (width, name) in [
        (40, "forum-claim-deadline-compact.svg"),
        (96, "forum-claim-deadline.svg"),
    ] {
        let screen = checkpoint(&state, width, name);
        for text in [
            "Check the guide",
            "pass-one",
            "fence 7",
            "2026-12-11 10:11:12 UTC",
            "Expired claims",
            "pass-two",
            "fence 9",
            "2026-12-11 08:00:00 UTC",
        ] {
            assert!(screen.contains(text), "{width} columns, missing {text}");
        }
    }
}

#[test]
fn page_through_all_forum_claim_details_then_return_to_the_selected_thread() {
    use vapor_proto::ViewNode;
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        String::new(),
        String::new(),
    );
    state.handle_key(KeyCode::Char('3'));
    let claims: Vec<_> = (0..8)
        .map(|i| {
            serde_json::json!({
                "id":format!("claim-{i}"), "title":format!("Check guide {i}"),
                "subtitle":format!("owner-{i} · fence 7 · due 2026-12-11 10:11:12 UTC")
            })
        })
        .collect();
    let page: ViewNode = serde_json::from_value(serde_json::json!({"kind":"section_list","sections":[
        {"id":"fenced_tasks","title":"Active Fenced Claims","items":claims},
        {"id":"reported_claims","title":"Waiting for host confirmation","items":[
            {"id":"reported-1","title":"From another host",
             "subtitle":"unconfirmed-holder-with-a-long-unique-ending · fence 3 · due 2026-12-11 18:20:21 UTC"}]},
        {"id":"threads","title":"Threads","items":[{"id":"t0","title":"Thread zero"},{"id":"t1","title":"Thread one","subtitle":"by Sam"}]}
    ]})).unwrap();
    state.set_forum_page(Some(page.clone()));
    state.handle_key(KeyCode::Down);
    let selected = checkpoint(&state, 40, "forum-claim-selected.svg");
    assert!(selected.contains("Thread one") && selected.contains("PgUp/PgDn read"));
    assert!(selected.contains("by Sam"), "{selected}");
    state.handle_key(KeyCode::Home);
    let reading = checkpoint(&state, 40, "forum-claim-read.svg");
    assert!(
        reading.contains("owner-0"),
        "The first holder is not reachable"
    );
    assert!(reading.contains("Esc threads") && !reading.contains("Enter open"));

    // The terminal drains buffered keys before drawing the refreshed page.
    // Reading a claim cannot implicitly select or open a replacement thread.
    use crossterm::event::KeyModifiers;
    let mut pending = state.clone();
    assert_eq!(
        pending.handle_key(KeyCode::Char('r')),
        Some(TuiAction::LoadForum)
    );
    let mut replacement = page.clone();
    if let ViewNode::SectionList { sections } = &mut replacement {
        sections.last_mut().unwrap().items[1].id = "replacement".into();
    }
    pending.set_forum_page(Some(replacement));
    assert!(
        state
            .clone()
            .handle_modified_key(KeyCode::Enter, KeyModifiers::SHIFT)
            .is_none()
    );
    assert!(pending.clone().handle_key(KeyCode::Enter).is_none());
    for mut current in [state.clone(), pending] {
        for modifier in [
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
        ] {
            assert!(
                current
                    .handle_modified_key(KeyCode::Enter, modifier)
                    .is_none()
            );
            current.handle_modified_key(KeyCode::Up, modifier);
            assert_eq!(current.forum_selection, 1);
            assert!(current.forum_thread.is_none());
        }
        current.handle_key(KeyCode::Esc);
        assert!(!current.should_quit);
        let mut screen = Terminal::new(TestBackend::new(40, 22)).unwrap();
        screen
            .draw(|frame| ui::draw_frame(frame, &current))
            .unwrap();
        assert_eq!(
            current.handle_key(KeyCode::Enter),
            Some(TuiAction::LoadForum)
        );
    }
    let mut pages = String::new();
    for _ in 0..8 {
        pages.push_str(&checkpoint(&state, 40, "forum-claim-pages.svg"));
        state.handle_key(KeyCode::PageDown);
    }
    for i in 0..8 {
        assert!(pages.contains(&format!("owner-{i}")));
    }
    assert!(pages.contains("ending"));
    assert!(pages.contains("18:20:21 UTC"));
    assert!(
        state.handle_key(KeyCode::Enter).is_none(),
        "Reading a claim must not open an unrelated thread"
    );
    state.handle_key(KeyCode::Esc);
    assert!(!state.should_quit);
    assert!(matches!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::LoadForum)
    ));
    assert_eq!(state.forum_thread.as_deref(), Some("t1"));
    assert!(matches!(
        state.handle_key(KeyCode::Esc),
        Some(TuiAction::LoadForum)
    ));
    assert!(state.forum_thread.is_none());
    state.set_forum_page(Some(page));
    let restored = checkpoint(&state, 40, "forum-claim-return.svg");
    assert!(restored.contains("Thread one") && restored.contains("Enter open"));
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
    let stale = checkpoint(&state, 72, "workflow-stale.svg");
    assert!(stale.contains("This workflow revision or step is unavailable."));
    assert!(
        stale.contains("Esc back") && !stale.contains("Enter"),
        "{stale}"
    );
    state.set_forum_page(Some(thread("Withdrawn references".into())));
    assert!(checkpoint(&state, 42, "workflow-return.svg").contains("Withdrawn references"));
}

#[test]
fn standalone_workflow_keeps_its_controls_reachable() {
    use vapor_tui::workflow_view::{WorkflowPanel, catalog};
    let workflow = catalog()
        .iter()
        .find(|w| w.slug == "review-a-change")
        .unwrap();
    let mut panel = WorkflowPanel::from_link(&workflow.link(3).unwrap()).unwrap();
    let plain = support::surface(64, "workflow-step.svg", |f| panel.draw(f));
    assert!(
        plain.contains("Tab example") && plain.contains("q Close") && !plain.contains("scrub"),
        "{plain}"
    );
    for key in [KeyCode::Tab, KeyCode::Tab, KeyCode::Right, KeyCode::Right] {
        assert!(!panel.key(key));
    }
    let compact = support::surface(30, "workflow-example.svg", |f| panel.draw(f));
    for label in ["Summarize", "skipped", "←→ scrub", "q Close"] {
        assert!(compact.contains(label), "Missing {label} in {compact}");
    }
    assert_eq!(compact.matches(&workflow.title).count(), 1, "{compact}");
    assert!(compact.contains("step completion"), "{compact}");
    assert!(!panel.key(KeyCode::Up));
    assert!(!panel.key(KeyCode::Esc));
    assert!(panel.key(KeyCode::Char('q')));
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
    assert!(checkpoint(&state, 52, "forum-first-page.svg").contains("] next"));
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
    let rendered = checkpoint(&state, 52, "forum-next-page.svg");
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

// spec[verify markdown.rich.shared]
// spec[verify markdown.table.narrow]
#[test]
fn read_complete_documents_and_recover_their_source() {
    use vapor_proto::{ThreadPostNode, ViewNode, missions::Mission};
    let mut state = TuiState::new(
        PoolSnapshot::default(),
        GraphicsMode::UnicodeTruecolor,
        "Desk",
        "Local",
    );
    let brief = "## Install\n\n1. Run `cargo test`.\n2. Review **every** result.";
    state.handle_key(KeyCode::Char('5'));
    state.missions.push(serde_json::from_value::<Mission>(serde_json::json!({
        "id":"guides", "host":"studio", "revision":7,"status":"active",
        "brief":{"title":"Care for the guides","instructions":brief,"project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":20000000,"goals":[],
        "last_result":"Tested the **package**.","active_run_id":null,"pending_wake":false
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    let view = checkpoint(&state, 68, "mission-reading.svg");
    assert!(view.contains("Tab show source"), "{view}");
    assert!(view.contains("1. Run cargo test."), "{view}");
    assert!(view.contains("Tested the package."), "{view}");
    assert!(view.find("Status").unwrap() < view.find("Install").unwrap());
    assert!(!view.contains("**") && !view.contains("##"));
    state.missions[0].brief.instructions = String::from("Run **again**.");
    let updated = checkpoint(&state, 68, "mission-revised.svg");
    assert!(updated.contains("Run again.") && !updated.contains("cargo test"));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('3'));
    let body = "## Steps\n\n- **Check** `code`.\n\n| Project | Result |\n| --- | --- |\n| Café | Passed |\n\n[Details](https://guide.invalid)\n";
    state.set_forum_page(Some(ViewNode::ThreadView {
        start: None,
        next: None,
        thread_id: "report".into(),
        title: "Report".into(),
        status: "open".into(),
        posts: vec![ThreadPostNode {
            id: "proof".into(),
            author: "Agent".into(),
            body: body.into(),
            created_at_secs: 1,
            badge: None,
        }],
    }));
    let post = checkpoint(&state, 42, "forum-reading.svg");
    assert!(post.contains("Tab show source"), "{post}");
    for expected in ["Check code.", "Café", "Passed", "guide.invalid"] {
        assert!(post.contains(expected), "{expected}: {post}");
    }
    assert!(!post.contains("##") && !post.contains("**"));
    state.handle_key(KeyCode::Tab);
    let raw = checkpoint(&state, 70, "forum-markdown-source.svg");
    assert!(raw.contains("Tab show text"), "{raw}");
    assert!(
        raw.contains("## Steps") && raw.contains("**Check** `code`"),
        "{raw}"
    );
    state.handle_key(KeyCode::Tab);
    let stacked = checkpoint(&state, 17, "forum-read-again.svg");
    assert!(
        stacked.contains("Project  Café") && stacked.contains("Result  Passed"),
        "{stacked}"
    );
}

mod documents;

// spec[verify app.share.definition]
// spec[verify app.install.binding]
// spec[verify app.panel.custom]
#[test]
fn native_apps_share_a_design_between_devices() {
    use KeyCode::{Char, Enter, Right, Tab};

    let folder = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let terminal = |name| {
        TuiState::new(
            PoolSnapshot::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Local",
        )
        .with_local_apps(folder.path().join(name))
    };
    let type_line = |state: &mut TuiState, text: &str| {
        for key in text.chars().map(Char).chain([Enter]) {
            assert!(state.handle_key(key).is_none());
        }
        state.wait_for_apps();
    };
    let mut sender = terminal("sender");
    sender.handle_key(Char('1'));
    sender.set_terminal_width(30);
    assert!(sender.handle_key(Char('6')).is_none());
    sender.wait_for_apps();
    let empty = checkpoint(&sender, 30, "apps-empty.svg");
    assert!(
        empty.contains("n New app") && empty.contains("o Open app") && empty.contains("Esc Back"),
        "{empty}"
    );
    sender.handle_key(Char('n'));
    type_line(&mut sender, "Books");
    sender.handle_key(Char('n'));
    type_line(&mut sender, "Private title");
    let item = checkpoint(&sender, 30, "apps-item.svg");
    assert!(
        item.contains("Private title") && item.contains("a Edit app") && item.contains("s Share"),
        "{item}"
    );

    sender.handle_key(Char('a'));
    sender.handle_key(Tab);
    sender.handle_key(Right);
    let design = checkpoint(&sender, 30, "apps-design.svg");
    assert!(
        design.contains("Cards") && design.contains("Enter Save design"),
        "{design}"
    );
    sender.handle_key(Enter);
    sender.wait_for_apps();
    sender.handle_key(Char('s'));
    sender.wait_for_apps();
    let share = checkpoint(&sender, 80, "apps-share.svg");
    assert!(
        share.contains("Cards")
            && share.contains("Anyone can reuse")
            && share.contains("Your items stay here"),
        "{share}"
    );
    assert!(!share.contains("Private title"));
    sender.handle_key(Enter);
    let path = folder.path().join("books.vapor-app.json");
    type_line(&mut sender, path.to_str().unwrap());
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.contains(r#""layout":"cards""#) && !file.contains("Private title"));

    let mut recipient = terminal("recipient");
    recipient.handle_key(Char('6'));
    recipient.wait_for_apps();
    recipient.handle_key(Char('o'));
    type_line(&mut recipient, path.to_str().unwrap());
    let review = checkpoint(&recipient, 30, "apps-review.svg");
    assert!(
        review.contains("Books") && review.contains("Cards") && review.contains("a Add app"),
        "{review}"
    );
    assert!(!review.contains("Private title"));
    recipient.handle_key(Char('a'));
    recipient.wait_for_apps();
    let received = checkpoint(&recipient, 30, "apps-received.svg");
    assert!(
        received.contains("Books")
            && received.contains("first item")
            && received.contains("n Add item"),
        "{received}"
    );
    assert!(!received.contains("Private title"));

    use vapor_app_core::local_apps::{AppsCommand, AppsRequest, execute};
    use vapor_proto::panel::{App, Panel};
    use vapor_tui::app::panel::{Answer, Request};
    let directory = folder.path().join("sender");
    let library = execute(
        &directory,
        AppsRequest {
            revision: None,
            command: AppsCommand::List,
        },
    )
    .unwrap();
    let mut conversation =
        compact_sessions(vec![host_session("studio")]).with_local_apps(directory.clone());
    conversation.set_terminal_width(30);
    conversation.handle_key(Enter);
    let now = Instant::now();
    let query = conversation.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*query else {
        panic!()
    };
    conversation.finish_panel(&query, Some(Answer::Panel(Panel::initial(subject.clone()))));
    conversation.handle_key(Char('+'));
    conversation.handle_key(KeyCode::End);
    let apps = checkpoint(&conversation, 30, "apps-choose.svg");
    assert!(apps.contains("Custom apps"), "{apps}");
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    let choices = checkpoint(&conversation, 30, "apps-installed.svg");
    assert!(
        choices.contains("Books")
            && choices.contains("Enter pin")
            && !choices.contains("Private title"),
        "{choices}"
    );
    execute(
        &directory,
        AppsRequest {
            revision: Some(library.revision),
            command: AppsCommand::Create {
                name: "Sketches".into(),
            },
        },
    )
    .unwrap();
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    let stale = checkpoint(&conversation, 30, "apps-changed.svg");
    assert!(
        stale.contains("Apps changed")
            && stale.contains("r Reload")
            && !stale.contains("Enter pin")
            && !stale.contains("Sketches"),
        "{stale}"
    );
    conversation.handle_key(Char('r'));
    conversation.wait_for_apps();
    conversation.handle_key(KeyCode::Down);
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    let again = checkpoint(&conversation, 30, "apps-reloaded.svg");
    assert!(
        again.contains("Sketches") && again.contains("Books"),
        "{again}"
    );
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    let write = conversation.panel_request(now, true).unwrap();
    let Request::Set(next) = &*write else {
        panic!("{write:?}")
    };
    let tab = next.tabs.last().unwrap();
    assert_eq!(next.subject, *subject);
    assert_eq!(next.tabs.len(), 2);
    assert_eq!(next.focus.as_ref(), Some(&tab.id));
    assert_eq!(tab.app, App::Custom);
    assert_eq!(tab.title, "Custom app");
    assert!(tab.pinned);
    assert_eq!(tab.target.as_ref(), Some(&library.apps[0].id));
    let mut saved = next.clone();
    saved.revision += 1;
    conversation.finish_panel(&write, Some(Answer::Panel(saved)));
    assert!(conversation.panel_request(now, true).is_none());
    conversation.set_terminal_width(54);
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    let pinned = checkpoint(&conversation, 54, "apps-pinned.svg");
    assert!(
        pinned.contains("Books") && pinned.contains("Private title"),
        "{pinned}"
    );

    // spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
    conversation.handle_key(Char('n'));
    type_line(
        &mut conversation,
        "Field notes on shorebirds and nesting sites along the north shore during the autumn migration, survey 19",
    );
    conversation.handle_key(Char('d'));
    let removal = support::sized_surface(30, 5, "apps-remove.svg", |frame| {
        ui::draw_frame(frame, &conversation)
    });
    assert!(
        removal.contains("Field notes") && !removal.contains("19") && removal.contains("Scroll"),
        "{removal}"
    );
    conversation.handle_key(Enter);
    conversation.wait_for_apps();
    conversation.handle_key(KeyCode::End);
    let last = support::sized_surface(30, 5, "apps-remove-end.svg", |frame| {
        ui::draw_frame(frame, &conversation)
    });
    assert!(
        last.contains("19") && last.contains("y Remove item") && last.contains("Esc Back"),
        "{last}"
    );
    conversation.handle_key(KeyCode::Esc);
    conversation.handle_key(Enter);
    let reopened = session_frame(&conversation);
    assert!(
        reopened.contains("Edit item") && reopened.contains("survey 19"),
        "{reopened}"
    );
}

// spec[verify session.timeline.chapter-reader]
#[test]
fn find_session_then_recover_chapters() {
    let (mut state, _) = chapter_session();
    state.set_terminal_width(40);
    state.handle_key(KeyCode::Char('.'));
    let menu = checkpoint(&state, 40, "chapter-menu.svg");
    assert!(menu.contains("Read chapters"), "{menu}");
    state.handle_key(KeyCode::Down);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let current = state.pending_chapters().unwrap().clone();
    assert!(current.expand.is_none() && !current.completion_only);
    assert!(state.handle_key(KeyCode::Enter).is_none());
    assert!(state.finish_chapters(&current, Some(chapter_response())));
    let latest = checkpoint(&state, 40, "chapter-current.svg");
    assert!(
        latest.contains("Two columns") && latest.contains("The columns fit."),
        "{latest}"
    );
    assert!(latest.find("Compared both").unwrap() < latest.find("The columns").unwrap());
    assert!(!latest.contains("Short-lived"));
    // A mouse and a keyboard use the same chapter commands.
    let earlier = latest
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            line.find("← earlier")
                .map(|x| (line[..x].chars().count(), y))
        })
        .unwrap();
    assert!(
        state
            .handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: earlier.0 as u16,
                row: earlier.1 as u16,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })
            .is_none()
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let earlier = state.pending_chapters().unwrap().clone();
    assert_eq!(earlier.expand, Some(1));
    let mut history = chapter_response();
    history["chapters"][0]["turns"] = serde_json::json!([
        {"turn":1,"exchange_id":"e_000000000000000000000001","summary":"Moved the search field."},
        {"turn":2,"exchange_id":"e_000000000000000000000002","summary":"Verified the narrow screen."}
    ]);
    assert!(state.finish_chapters(&earlier, Some(history)));
    state.set_terminal_width(110);
    let expanded = checkpoint(&state, 110, "chapter-earlier.svg");
    assert!(
        expanded.contains("Phone layout") && expanded.contains("Moved the search field."),
        "{expanded}"
    );
    assert!(expanded.find("Moved the").unwrap() < expanded.find("Verified the").unwrap());
    // spec[verify summary.reader.disclosure]
    let (y, line) = expanded
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("Moved the"))
        .unwrap();
    let Some(TuiAction::ReadOriginal(first)) = state.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: line.find("Moved the").unwrap() as u16,
        row: y as u16,
        modifiers: crossterm::event::KeyModifiers::NONE,
    }) else {
        panic!("click on a historical summary must open its original")
    };
    assert_eq!(first.turn, 1);
    let report = |turn: u32| {
        serde_json::from_value(serde_json::json!({
            "state":"ready","host_id":"desk","task_id":"a","session_id":"wrap",
            "trail_session_id":"codex:22635b11502532f4bbc60355","turn":turn,
            "exchange_id":format!("e_{turn:024}"), "source_revision":"b".repeat(64),
            "response":"Field aligned to the left margin.","attachments":[]
        }))
        .unwrap()
    };
    state.finish_original(&first, Some(report(1)));
    state.set_terminal_width(40);
    let full = checkpoint(&state, 40, "chapter-original.svg");
    assert!(
        full.contains("Field aligned") && full.contains("Collapse"),
        "{full}"
    );
    state.handle_key(KeyCode::Esc);
    let returned = checkpoint(&state, 40, "chapter-return.svg");
    assert!(
        returned.contains("Phone layout") && returned.contains("Verified the narrow"),
        "{returned}"
    );
    state.handle_key(KeyCode::Tab);
    let Some(TuiAction::ReadOriginal(second)) = state.handle_key(KeyCode::Char('x')) else {
        panic!()
    };
    assert_eq!(second.turn, 2);
    state.finish_original(&second, Some(report(1)));
    let stale = checkpoint(&state, 40, "chapter-stale.svg");
    assert!(
        stale.contains("unavailable") && !stale.contains("aligned"),
        "{stale}"
    );
    state.handle_key(KeyCode::Char('x'));
    state.set_terminal_width(110);
    assert!(state.handle_key(KeyCode::Enter).is_none());
    state.handle_key(KeyCode::Right);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let latest = state.pending_chapters().unwrap().clone();
    assert_eq!(latest.expand, Some(3));
    let mut history = chapter_response();
    history["chapters"][1]["turns"] = serde_json::json!([
        {"turn":3,"exchange_id":"c","summary":"Measured the margins."},
        history["latest_turn"]
    ]);
    history["latest_turn"] = serde_json::Value::Null;
    assert!(state.finish_chapters(&latest, Some(history)));
    let latest = checkpoint(&state, 110, "chapter-latest.svg");
    assert!(latest.contains("Measured the margins."));
    assert_eq!(latest.matches("The columns fit.").count(), 1);
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.selected_task().unwrap().id, "a");
    assert!(state.pending_chapters().is_none());
}

// spec[verify session.timeline.one-across-harnesses]
#[test]
fn retrying_a_slow_earlier_chapter_cannot_open_the_current_conversation_instead() {
    let (mut state, _) = chapter_session();
    let (page, expanded) = switched_chapters();
    let opening = start_chapters(&mut state);
    assert!(state.finish_chapters(&opening, Some(page.clone())));
    state.handle_key(KeyCode::Left);
    state.handle_key(KeyCode::Left);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let initial = state.pending_chapters().unwrap().clone();
    let denied = serde_json::json!({"state":"unavailable","reason":"reader_busy"});
    assert!(state.finish_chapters(&initial, Some(denied)));
    let missing = checkpoint(&state, 32, "switch-retry.svg");
    assert!(
        missing.contains("Chapters unavailable.") && !missing.contains("missing lines"),
        "{missing}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let retry = state.pending_chapters().unwrap().clone();
    assert!(!std::sync::Arc::ptr_eq(&retry, &initial));
    assert_eq!(retry.earlier, initial.earlier);
    assert_eq!(retry.expand, initial.expand);
    assert_eq!(retry.timeline, initial.timeline);
    assert!(!state.finish_chapters(&initial, Some(page)));
    assert!(state.finish_chapters(&retry, Some(expanded)));
    let restored = checkpoint(&state, 32, "switch-restored.svg");
    assert!(
        restored.contains("Earlier · Claude Code") && !restored.contains("The columns fit."),
        "{restored}"
    );
}

#[test]
fn a_withdrawn_earlier_chapter_retries_the_overview_without_the_expired_source() {
    for denial in [
        serde_json::json!({"state":"unavailable","reason":"scope_changed"}),
        serde_json::json!({"state":"unavailable","reason":"withheld"}),
        serde_json::json!({"state":"unavailable","reason":"source_unavailable"}),
        serde_json::json!({"state":"withheld","reason":"reader_busy"}),
        chapter_response(),
    ] {
        let (mut state, _) = chapter_session();
        let (page, expanded) = switched_chapters();
        let opening = start_chapters(&mut state);
        assert!(state.finish_chapters(&opening, Some(page)));
        state.handle_key(KeyCode::Left);
        state.handle_key(KeyCode::Left);
        assert_eq!(
            state.handle_key(KeyCode::Enter),
            Some(TuiAction::ReadChapters)
        );
        let expired = state.pending_chapters().unwrap().clone();
        assert!(expired.earlier.is_some() && expired.expand.is_some());
        assert!(state.finish_chapters(&expired, Some(denial.clone())));
        let hidden = chapter_frame(&state);
        assert!(
            hidden.contains("Chapters unavailable.")
                && !hidden.contains("Earlier")
                && !hidden.contains("Two columns"),
            "{hidden}"
        );
        assert!(state.native_chapter_query().is_none());
        assert_eq!(
            state.handle_key(KeyCode::Enter),
            Some(TuiAction::ReadChapters)
        );
        let fresh = state.pending_chapters().unwrap().clone();
        assert_eq!(fresh.timeline, opening.timeline);
        assert_eq!((fresh.earlier.as_deref(), fresh.expand), (None, None));
        assert!(!state.finish_chapters(&expired, Some(expanded)));
        assert!(state.finish_chapters(&fresh, Some(chapter_response())));
        let view = if denial["reason"] == "scope_changed" {
            checkpoint(&state, 32, "switch-current.svg")
        } else {
            chapter_frame(&state)
        };
        assert!(
            view.contains("Chapter 2 of 2")
                && view.contains("Two columns")
                && !view.contains("Earlier")
                && !view.contains("missing lines"),
            "{view}"
        );
    }
}

fn switched_chapters() -> (serde_json::Value, serde_json::Value) {
    let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../vapor-proto/fixtures/session-timeline-v1.json"
    ))
    .unwrap();
    let mut page = chapter_response();
    page["earlier"] = fixture["reply"]["earlier"].take();
    let mut expanded = page.clone();
    expanded["earlier"] = fixture["expanded"]["earlier"].take();
    (page, expanded)
}

// spec[verify session.timeline.one-across-harnesses]
#[test]
fn find_session_then_read_a_verified_switch() {
    let (mut state, read) = chapter_session();
    let (page, expanded) = switched_chapters();
    let request = start_chapters(&mut state);
    assert_eq!(
        request.timeline.as_deref(),
        page["trail_session_id"].as_str()
    );
    assert!(request.earlier.is_none());
    assert!(state.finish_chapters(&request, Some(page.clone())));
    let latest = checkpoint(&state, 100, "switch-latest.svg");
    assert!(
        latest.contains("Chapter 3 of 3")
            && latest.contains("Working · Codex")
            && !latest.contains("Active ·")
            && latest.contains("The columns fit."),
        "{latest}"
    );
    state.handle_key(KeyCode::Left);
    state.handle_key(KeyCode::Left);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let request = state.pending_chapters().unwrap().clone();
    assert_eq!(
        request.earlier.as_deref(),
        page["earlier"][0]["trail_session_id"].as_str()
    );
    assert_eq!(request.expand, Some(1));
    assert!(state.finish_chapters(&request, Some(expanded)));
    let earlier = checkpoint(&state, 32, "switch-earlier.svg");
    assert!(
        earlier.contains("Chapter 1 of 3")
            && earlier.contains("Earlier · Claude Code")
            && earlier.contains("Checked the sample.")
            && earlier.contains("Found two missing lines.")
            && !earlier.contains("Original"),
        "{earlier}"
    );
    assert!(state.handle_key(KeyCode::Char('x')).is_none());
    assert!(state.handle_key(KeyCode::Enter).is_none());
    let collapsed = state.native_chapter_query().unwrap();
    assert_eq!(
        (collapsed.expand, collapsed.earlier.as_deref()),
        (None, None)
    );
    assert_eq!(collapsed.timeline, request.timeline);
    let mut gone = page.clone();
    gone["earlier"] = serde_json::json!([]);
    let summary = serde_json::from_value(serde_json::json!({
        "host_id":"desk","sessions":[{
            "task_id":"a","session_id":"wrap","source":"supplied_digests",
            "trail_session_id":page["trail_session_id"],"chapter":page["chapters"][1],
            "latest_turn":page["latest_turn"],
        }]
    }))
    .unwrap();
    assert!(state.apply_timeline_summaries(&read, summary, collapsed, gone));
    let withdrawn = checkpoint(&state, 32, "switch-withdrawn.svg");
    assert!(
        !withdrawn.contains("Found two missing")
            && !withdrawn.contains("Chapter 1 of")
            && state.native_chapter_query().is_none(),
        "{withdrawn}"
    );
}

// spec[verify session.timeline.one-across-harnesses]
#[test]
fn reject_unbound_duplicate_oversized_and_withdrawn_earlier_chapters() {
    for change in [
        "same",
        "duplicate",
        "current",
        "oversized",
        "foreign",
        "number",
        "private",
        "empty",
    ] {
        let (mut state, _) = chapter_session();
        let (mut page, _) = switched_chapters();
        let request = start_chapters(&mut state);
        let first = page["earlier"][0].clone();
        match change {
            "same" => page["earlier"][0]["trail_session_id"] = page["trail_session_id"].clone(),
            "duplicate" => page["earlier"] = serde_json::json!([first, first]),
            "current" => page["trail_session_id"] = "codex:be091036101ef54cb90cfb22".into(),
            "oversized" => {
                page["earlier"][0]["chapters"][0]["summary"] = "x".repeat(256 * 1024).into()
            }
            "foreign" => page["earlier"][0]["trail_session_id"] = "claude:../../source".into(),
            "number" => page["earlier"][0]["chapters"][0]["first_turn"] = 2.into(),
            "private" => page["earlier"][0]["pending_turn"] = page["pending_turn"].clone(),
            "empty" => page["earlier"][0]["chapters"] = serde_json::json!([]),
            _ => unreachable!(),
        }
        assert!(state.finish_chapters(&request, Some(page)));
        let view = chapter_frame(&state);
        assert!(
            view.contains("Chapters unavailable.") && !view.contains("Two columns"),
            "{change}: {view}"
        );
    }
}

fn chapter_response() -> serde_json::Value {
    serde_json::json!({
        "state":"ready","host_id":"desk","task_id":"a","session_id":"wrap",
        "source":"supplied_digests","trail_session_id":"codex:22635b11502532f4bbc60355",
        "chapters":[
            {"first_turn":1,"last_turn":2,"title":"Phone layout","summary":"Tested the phone layout."},
            {"first_turn":3,"last_turn":4,"title":"Two columns","summary":"Compared both tablet sizes."}
        ],
        "latest_turn":{"turn":4,"exchange_id":"d","summary":"The columns fit."},
        "pending_from":5,
        "pending_turn":{"turn":5,"request":"Short-lived request","response":"Short-lived response","exchange_id":"e"}
    })
}

fn start_chapters(state: &mut TuiState) -> std::sync::Arc<vapor_proto::chapters::ChapterQuery> {
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::Down);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    state.pending_chapters().unwrap().clone()
}

#[test]
fn chapter_reader_releases_an_earlier_source_when_scope_changes_under_the_same_title() {
    for update in ["workflow", "prompt", "account", "mission"] {
        let (mut state, _) = chapter_session();
        let current = start_chapters(&mut state);
        let (page, _) = switched_chapters();
        assert!(state.finish_chapters(&current, Some(page)));
        state.handle_key(KeyCode::Left);
        state.handle_key(KeyCode::Left);
        let mut sample = state.selected_task().unwrap().clone();
        sample.title = "A new display name".into();
        state.update_tasks(vec![sample.clone()]);
        assert!(state.native_chapter_query().is_some());
        match update {
            "workflow" | "mission" => {
                sample.facets.insert(
                    format!("vapor.{update}"),
                    serde_json::json!({"id":"another"}),
                );
            }
            "account" => sample.account_id = Some(vapor_proto::AccountId("changed".into())),
            _ => sample.prompt = "A different question".into(),
        }
        state.update_tasks(vec![sample]);
        assert!(state.native_chapter_query().is_none(), "{update}");
        assert!(!chapter_frame(&state).contains("Found two missing"));
    }
}

#[test]
fn chapter_reads_end_with_the_selected_conversation_or_permission() {
    let (mut state, read) = chapter_session();
    let sample = state.selected_task().unwrap().clone();
    let abandoned = start_chapters(&mut state);
    state.handle_key(KeyCode::Esc);
    let current = start_chapters(&mut state);
    assert!(!state.finish_chapters(&abandoned, Some(chapter_response())));
    assert!(state.pending_chapters().is_some());
    let mut other = sample.clone();
    other.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.to_owned(),
        serde_json::json!({"provider":"codex","id":"other"}),
    );
    state.update_tasks(vec![other]);
    state.update_tasks(vec![sample]);
    assert!(state.pending_chapters().is_none());
    assert!(!state.finish_chapters(&current, Some(chapter_response())));
    assert!(!state.apply_session_summaries(&read, None));
    let read = state.summary_query("desk", &["a".into()]).unwrap();
    let current = start_chapters(&mut state);
    assert!(!state.apply_session_summaries(&read, None));
    assert!(!state.finish_chapters(&current, Some(chapter_response())));
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::Down);
    assert!(state.handle_key(KeyCode::Enter).is_none());
    assert!(state.pending_chapters().is_none());
}

fn chapter_session() -> (TuiState, vapor_tui::app::SummaryRead) {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "rex",
        "local",
    );
    let mut sample = task("a", "Review the layout", "working");
    sample.host_id = Some(vapor_proto::HostId("desk".into()));
    sample.session_id = Some(vapor_proto::SessionId("wrap".into()));
    bind_summary(&mut sample);
    state.update_tasks(vec![sample]);
    state.handle_key(KeyCode::Char('1'));
    state.set_terminal_width(32);
    let request = state.summary_query("desk", &["a".into()]).unwrap();
    (state, request)
}

fn chapter_frame(state: &TuiState) -> String {
    chapter_frame_at(state, 32)
}

fn chapter_frame_at(state: &TuiState, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, state)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn chapter_denial_discards_the_old_list_and_invalidates_its_in_flight_reply() {
    let (mut state, read) = chapter_session();
    let batch=vapor_proto::chapters::SessionSummaries {
        host_id:"desk".into(),
        sessions:vec![serde_json::from_value(serde_json::json!({
            "task_id":"a","session_id":"wrap","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter": {"first_turn":1,"last_turn":1,"title":"Private result","summary":"Keep on this host."},
            "latest_turn":{"turn":1,"exchange_id":"a","summary":"Private turn"}
        })).unwrap()]
    };
    assert!(state.apply_session_summaries(&read, Some(batch.clone())));
    let req = start_chapters(&mut state);
    assert!(state.finish_chapters(&req, None));
    state.handle_key(KeyCode::Esc);
    assert!(!chapter_frame(&state).contains("Private result"));
    assert!(!state.apply_session_summaries(&read, Some(batch)));
}

#[test]
fn chapter_retry_checks_identity_and_structure_then_wraps_the_entire_turn() {
    let (mut state, _) = chapter_session();
    let mut req = start_chapters(&mut state);
    for pointer in [
        "/task_id",
        "/session_id",
        "/host_id",
        "/source",
        "/state",
        "/trail_session_id",
        "/chapters/1/first_turn",
        "/latest_turn/turn",
    ] {
        let mut bad = chapter_response();
        let field = bad.pointer_mut(pointer).unwrap();
        *field = if field.is_string() {
            serde_json::json!("")
        } else {
            serde_json::json!(2)
        };
        assert!(state.finish_chapters(&req, Some(bad)));
        let text = chapter_frame(&state);
        assert!(
            !text.contains("Two columns") && text.contains("Enter retry"),
            "{text}"
        );
        assert_eq!(
            state.handle_key(KeyCode::Enter),
            Some(TuiAction::ReadChapters)
        );
        req = state.pending_chapters().unwrap().clone();
    }
    let mut long = chapter_response();
    long["latest_turn"]["summary"] =
        serde_json::json!(format!("\x1b[31m{}end marker", "phone screen ".repeat(33)));
    assert!(state.finish_chapters(&req, Some(long)));
    let first = chapter_frame(&state);
    assert!(
        !first.contains('\x1b') && first.contains("PgDn more"),
        "{first}"
    );
    state.handle_key(KeyCode::End);
    let last = chapter_frame(&state);
    assert!(
        !last.contains('\x1b') && last.contains("end marker"),
        "{last}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let expansion = state.pending_chapters().unwrap().clone();
    assert!(state.finish_chapters(&expansion, Some(chapter_response())));
    assert!(chapter_frame(&state).contains("Enter retry"));
}

fn chapter_batch() -> vapor_proto::chapters::SessionSummaries {
    let detail = chapter_response();
    serde_json::from_value(serde_json::json!({
        "host_id":"desk","sessions":[{
            "task_id":"a","session_id":"wrap","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":detail["chapters"][1],"latest_turn":detail["latest_turn"]
        }]
    }))
    .unwrap()
}

fn earlier_chapter() -> (TuiState, vapor_tui::app::SummaryRead, serde_json::Value) {
    let (mut state, read) = chapter_session();
    let request = start_chapters(&mut state);
    assert!(state.finish_chapters(&request, Some(chapter_response())));
    assert!(state.apply_session_summaries(&read, Some(chapter_batch())));
    state.handle_key(KeyCode::Left);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let mut history = chapter_response();
    history["chapters"][0]["turns"] = serde_json::json!([
        {"turn":1,"exchange_id":"e_000000000000000000000001","summary":concat!(
            "Kept the search field above the list. Moving focus to the sidebar no longer hides the selected result. ",
            "At larger text sizes the field takes a full row and the actions move below it. ",
            "The spacing holds after rotating the phone."
        )},
        {"turn":2,"exchange_id":"e_000000000000000000000002","summary":"Kept the controls in reach."}
    ]);
    let request = state.pending_chapters().unwrap().clone();
    assert!(state.finish_chapters(&request, Some(history.clone())));
    assert!(chapter_frame(&state).contains("Chapter 1 of 2"));
    state.handle_key(KeyCode::Tab);
    state.handle_key(KeyCode::End);
    assert!(chapter_frame(&state).contains("Kept the controls"));
    (state, read, history)
}

fn later_chapter(history: &mut serde_json::Value) -> vapor_proto::chapters::SessionSummaries {
    let mut next = chapter_batch();
    let row = &mut next.sessions[0];
    row.chapter.last_turn = 5;
    row.chapter.summary = "Compared the wider layout.".into();
    row.latest_turn.turn = 5;
    row.latest_turn.exchange_id = "e".into();
    row.latest_turn.summary = "Verified a third size.".into();
    history["chapters"][1] = serde_json::json!(row.chapter);
    history["latest_turn"] = serde_json::json!(row.latest_turn);
    next
}

// spec[verify session.timeline.live-history]
#[test]
fn an_earlier_chapter_keeps_position_and_turn_on_a_confirmed_advance() {
    let (mut state, read, mut history) = earlier_chapter();
    let before = chapter_frame(&state);
    let next = later_chapter(&mut history);
    assert!(state.apply_session_summaries(&read, Some(next)));
    assert_eq!(chapter_frame(&state), before);
    let check = state.pending_chapters().unwrap().clone();
    assert_eq!(check.expand, Some(1));
    assert!(state.finish_chapters(&check, Some(history)));
    let kept = support::sized_surface(32, 10, "chapter-kept.svg", |f| ui::draw_frame(f, &state));
    assert!(kept.contains("Kept the controls"), "{kept}");
    assert_eq!(chapter_frame(&state), before);
    let Some(TuiAction::ReadOriginal(query)) = state.handle_key(KeyCode::Char('x')) else {
        panic!("Lost the selected turn");
    };
    assert_eq!(query.turn, 2);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Right);
    let newer = checkpoint(&state, 54, "chapter-advanced.svg");
    assert!(newer.contains("Verified a third size."));
    assert!(!newer.contains("The columns fit."));
}

#[test]
fn later_turns_coalesce_and_a_late_reply_cannot_dismiss_an_open_original() {
    let (mut state, read, mut history) = earlier_chapter();
    let Some(TuiAction::ReadOriginal(original)) = state.handle_key(KeyCode::Char('x')) else {
        panic!("No historical turn");
    };
    let report = serde_json::from_value(serde_json::json!({
        "state":"ready","host_id":"desk","task_id":"a","session_id":"wrap",
        "trail_session_id":"codex:22635b11502532f4bbc60355","turn":2,
        "exchange_id":original.exchange_id, "source_revision":"b".repeat(64),
        "response":format!("{}Last paragraph.", "Original text. ".repeat(40)),"attachments":[]
    }))
    .unwrap();
    state.finish_original(&original, Some(report));
    chapter_frame(&state);
    state.handle_key(KeyCode::End);
    let before = chapter_frame(&state);
    assert!(before.contains("Last paragraph."), "{before}");
    let mut rows = later_chapter(&mut history);
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    let first = state.pending_chapters().unwrap().clone();
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    assert!(std::sync::Arc::ptr_eq(
        &first,
        state.pending_chapters().unwrap()
    ));
    let row = &mut rows.sessions[0];
    row.latest_turn.turn = 6;
    row.latest_turn.exchange_id = "f".into();
    row.chapter.first_turn = 6;
    row.chapter.last_turn = 6;
    row.chapter.title = Some("Next chapter".into());
    history["chapters"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(row.chapter));
    history["latest_turn"] = serde_json::json!(row.latest_turn);
    assert!(state.apply_session_summaries(&read, Some(rows)));
    let current = state.pending_chapters().unwrap().clone();
    assert!(!std::sync::Arc::ptr_eq(&first, &current));
    assert!(!state.finish_chapters(&first, None));
    assert!(state.finish_chapters(&current, Some(history)));
    assert_eq!(chapter_frame(&state), before);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Home);
    assert!(chapter_frame(&state).contains("Chapter 1 of 3"));
}

#[test]
fn chapter_continuity_requires_the_same_authorized_turns_and_latest_result() {
    for change in [
        "offline",
        "denied",
        "trail",
        "revision",
        "latest",
        "withdrawn",
    ] {
        let (mut state, read, mut history) = earlier_chapter();
        let mut next = later_chapter(&mut history);
        assert!(state.apply_session_summaries(&read, Some(next.clone())));
        let check = state.pending_chapters().unwrap().clone();
        match change {
            "offline" => {}
            "denied" => history = serde_json::json!({"state":"unavailable"}),
            "trail" => history["trail_session_id"] = "codex:be091036101ef54cb90cfb22".into(),
            "revision" => history["chapters"][0]["turns"][1]["summary"] = "Changed text.".into(),
            "latest" => history["latest_turn"]["exchange_id"] = "replaced".into(),
            _ => {
                next.sessions.clear();
                assert!(state.apply_session_summaries(&read, Some(next)));
            }
        }
        assert!(!state.finish_chapters(&check, (change != "offline").then_some(history)));
        let view = chapter_frame(&state);
        assert!(
            !view.contains("Kept the controls") && !view.contains("Changed text"),
            "{change}: {view}"
        );
        assert!(state.pending_chapters().is_none());
    }
}

#[test]
fn legacy_chapter_check_preserves_the_same_earlier_turns_on_advance() {
    let (mut state, read, mut history) = earlier_chapter();
    let before = chapter_frame(&state);
    let mut receipts = later_chapter(&mut history);
    receipts.sessions.clear();
    let query = state.native_chapter_query().unwrap();
    assert!(state.apply_receipt_summaries(&read, receipts, Some((query, history))));
    assert_eq!(chapter_frame(&state), before);
    state.handle_key(KeyCode::Right);
    assert!(chapter_frame_at(&state, 54).contains("Verified a third size."));
}

// spec[verify session.timeline.chapter-reader]
#[test]
fn compact_chapters_must_match_the_observed_conversation() {
    let (mut state, read) = chapter_session();
    // A stale host or helper can report the wrapper's next conversation
    // before the selected task has changed. Do not render an unbound row.
    let mut unbound = chapter_batch();
    unbound.sessions[0].trail_session_id = None;
    assert!(!read.query.accepts(&unbound));
    let mut batch = serde_json::to_value(unbound).unwrap();
    batch["sessions"][0]["trail_session_id"] = serde_json::json!("codex:be091036101ef54cb90cfb22");
    let other = serde_json::from_value(batch.clone()).unwrap();
    assert!(!read.query.accepts(&other));
    assert!(!state.apply_session_summaries(&read, Some(other)));
    assert!(!chapter_frame(&state).contains("The columns fit."));
    batch["sessions"][0]["trail_session_id"] = chapter_response()["trail_session_id"].clone();
    let matching = serde_json::from_value(batch).unwrap();
    assert!(read.query.accepts(&matching));
    // Rejecting a batch retires its generation. Only a new request can recover.
    assert!(!state.apply_session_summaries(&read, Some(matching.clone())));
    let fresh = state.summary_query("desk", &["a".into()]).unwrap();
    assert!(state.apply_session_summaries(&fresh, Some(matching)));
    let recovered = chapter_frame(&state);
    assert!(recovered.contains("Review the layout"));
    assert!(recovered.contains("The columns fit."));
}

#[test]
fn chapter_first_reply_must_match_the_observed_native_session() {
    let (mut state, _) = chapter_session();
    let request = start_chapters(&mut state);
    let mut changed = chapter_response();
    // A different conversation can take the same host, task, and wrapper before a feed update.
    changed["trail_session_id"] = serde_json::json!("codex:be091036101ef54cb90cfb22");
    assert!(state.finish_chapters(&request, Some(changed)));
    assert!(chapter_frame(&state).contains("Enter retry"));
}

fn mission_chapter_session() -> (TuiState, serde_json::Value) {
    let (mut state, _) = chapter_session();
    let mut task = state.selected_task().unwrap().clone();
    task.facets.remove(vapor_proto::NATIVE_SESSION_FACET);
    let wrapper = "mission-0123456789abcdef0123456789abcdef";
    task.session_id = Some(vapor_proto::SessionId(wrapper.into()));
    state.update_tasks(vec![task]);
    state.summary_query("desk", &["a".into()]).unwrap();
    let mut reply = chapter_response();
    reply["session_id"] = wrapper.into();
    (state, reply)
}

#[test]
fn a_new_mission_binding_retires_both_the_reader_and_its_late_confirmation() {
    let (mut state, mut history) = mission_chapter_session();
    let read = state.summary_query("desk", &["a".into()]).unwrap();
    let request = start_chapters(&mut state);
    assert!(state.finish_chapters(&request, Some(history.clone())));
    state.handle_key(KeyCode::Left);
    let mut rows = later_chapter(&mut history);
    rows.sessions[0].session_id = Some(history["session_id"].as_str().unwrap().into());
    rows.sessions[0].trail_session_id = None;
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    let pending = state.pending_chapters().unwrap().clone();
    assert!(chapter_frame(&state).contains("Phone layout"));
    rows.sessions[0].trail_session_id = Some("codex:be091036101ef54cb90cfb22".into());
    assert!(!state.apply_session_summaries(&read, Some(rows)));
    assert!(!state.finish_chapters(&pending, Some(history)));
    assert!(!chapter_frame(&state).contains("Phone layout"));
    assert!(state.pending_chapters().is_none());
}

#[test]
fn chapter_mission_receipts_can_bind_a_session_without_a_native_facet() {
    let (mut state, reply) = mission_chapter_session();
    let missing = start_chapters(&mut state);
    assert!(state.finish_chapters(
        &missing,
        Some(serde_json::json!({
            "state":"unavailable","reason":"source_unavailable"
        }))
    ));
    assert!(chapter_frame(&state).contains("Enter retry"));
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::ReadChapters)
    );
    let request = state.pending_chapters().unwrap().clone();
    assert!(state.finish_chapters(&request, Some(reply)));
    assert!(chapter_frame(&state).contains("Two columns"));
}

// spec[verify session.timeline.chapter-reader]
#[test]
fn chapter_mission_retry_stays_on_the_first_verified_trail_until_close() {
    for width in [32, 110] {
        let (mut state, original) = mission_chapter_session();
        state.set_terminal_width(width);
        let mut other = original.clone();
        other["trail_session_id"] = "codex:be091036101ef54cb90cfb22".into();
        other["chapters"][1]["title"] = "Another conversation".into();
        let first = start_chapters(&mut state);
        assert!(state.finish_chapters(&first, Some(original.clone())));
        assert!(chapter_frame_at(&state, width).contains("Two columns"));

        let enter = |state: &mut TuiState, reply| {
            assert_eq!(
                state.handle_key(KeyCode::Enter),
                Some(TuiAction::ReadChapters)
            );
            let request = state.pending_chapters().unwrap().clone();
            assert!(state.finish_chapters(&request, reply));
            chapter_frame_at(state, width)
        };
        let interrupted = enter(&mut state, None);
        assert!(interrupted.contains("Enter retry") && !interrupted.contains("Two columns"));
        let rejected = enter(&mut state, Some(other.clone()));
        assert!(!rejected.contains("Another conversation"), "{rejected}");
        assert!(rejected.contains("Enter retry"));
        if width == 32 {
            let view = checkpoint(&state, width, "chapter-retry.svg");
            assert!(view.contains("Enter retry") && !view.contains("Another conversation"));
        }
        assert!(enter(&mut state, Some(original)).contains("Two columns"));
        if width == 32 {
            assert!(checkpoint(&state, width, "chapter-recovered.svg").contains("Two columns"));
        }

        state.handle_key(KeyCode::Esc);
        let reopened = start_chapters(&mut state);
        assert!(state.finish_chapters(&reopened, Some(other)));
        assert!(chapter_frame_at(&state, width).contains("Another conversation"));
    }
}

#[test]
fn chapter_first_compact_batch_can_withdraw_digests_but_omit_indexed_activity() {
    for source in ["indexed_activity", "supplied_digests"] {
        let (mut state, read) = chapter_session();
        let request = start_chapters(&mut state);
        let mut detail = chapter_response();
        detail["source"] = serde_json::json!(source);
        assert!(state.finish_chapters(&request, Some(detail)));
        assert!(chapter_frame(&state).contains("Two columns"));
        let mut empty = chapter_batch();
        empty.sessions.clear();
        assert!(state.apply_session_summaries(&read, Some(empty)));
        assert_eq!(
            chapter_frame(&state).contains("Two columns"),
            source == "indexed_activity"
        );
    }
}

#[test]
fn chapter_new_compact_summary_supersedes_displayed_text_or_in_flight_reads() {
    for stage in ["initial", "displayed", "expanding"] {
        let (mut state, read) = chapter_session();
        let mut request = start_chapters(&mut state);
        if stage != "initial" {
            assert!(state.finish_chapters(&request, Some(chapter_response())));
            assert!(state.apply_session_summaries(&read, Some(chapter_batch())));
            assert!(chapter_frame(&state).contains("Chapter 2 of 2"));
        }
        let mut reply = chapter_response();
        if stage == "expanding" {
            state.handle_key(KeyCode::Left);
            assert_eq!(
                state.handle_key(KeyCode::Enter),
                Some(TuiAction::ReadChapters)
            );
            request = state.pending_chapters().unwrap().clone();
            reply["chapters"][0]["turns"] = serde_json::json!([
                {"turn":1,"exchange_id":"a","summary":"Old turn one."},
                {"turn":2,"exchange_id":"b","summary":"Old turn two."}
            ]);
        }
        let mut fresh = chapter_batch();
        if stage == "expanding" {
            fresh.sessions[0].latest_turn.exchange_id = "revised".into();
        } else {
            fresh.sessions[0].chapter.title = Some("Revised layout".into());
        }
        assert!(state.apply_session_summaries(&read, Some(fresh)));
        if stage != "displayed" {
            state.finish_chapters(&request, Some(reply));
        }
        let frame = chapter_frame(&state);
        assert!(
            !frame.contains("Chapter ") && !frame.contains("Old turn"),
            "{stage}: {frame}"
        );
    }
}

#[test]
fn chapter_menu_requires_a_usable_reference_before_reading() {
    for (wrapper, provider, id, offered) in [
        (
            "wrap",
            "codex",
            "11111111-1111-1111-1111-111111111111",
            true,
        ),
        (
            "wrap",
            "claude",
            "11111111-1111-1111-1111-111111111111",
            false,
        ),
        ("wrap", "codex", "invalid", false),
        ("wrap", "", "", false),
        ("mission-invalid", "", "", false),
        ("mission-0123456789abcdef0123456789abcdef", "", "", true),
    ] {
        let (mut state, _) = chapter_session();
        let mut task = state.selected_task().unwrap().clone();
        task.session_id = Some(vapor_proto::SessionId(wrapper.into()));
        task.facets.remove(vapor_proto::NATIVE_SESSION_FACET);
        if !id.is_empty() {
            task.facets.insert(
                vapor_proto::NATIVE_SESSION_FACET.into(),
                serde_json::json!({"provider":provider,"id":id}),
            );
        }
        state.update_tasks(vec![task]);
        let query = state.summary_query("desk", &["a".into()]);
        assert_eq!(query.is_some(), offered, "{wrapper} {provider} {id}");
        state.handle_key(KeyCode::Char('.'));
        let menu = chapter_frame(&state);
        assert!(menu.contains("Open session"), "{menu}");
        assert_eq!(
            menu.contains("Read chapters"),
            offered,
            "{wrapper} {provider} {id} {menu}"
        );
        assert!(state.pending_chapters().is_none());
    }
}

#[test]
fn legacy_batches_leave_the_verified_chapter_reader_open() {
    let (mut state, read) = chapter_session();
    let req = start_chapters(&mut state);
    assert!(state.finish_chapters(&req, Some(chapter_response())));
    assert!(chapter_frame(&state).contains("Chapter 2 of 2"));
    let mut receipts = chapter_batch();
    receipts.sessions.clear();
    for _ in 0..2 {
        let query = state.native_chapter_query().unwrap();
        assert!(state.apply_receipt_summaries(
            &read,
            receipts.clone(),
            Some((query, chapter_response()))
        ));
        assert!(chapter_frame(&state).contains("Chapter 2 of 2"));
    }
    let stale = state.native_chapter_query().unwrap();
    state.handle_key(KeyCode::Esc);
    let reopened = start_chapters(&mut state);
    assert!(state.finish_chapters(&reopened, Some(chapter_response())));
    assert!(state.apply_receipt_summaries(
        &read,
        receipts.clone(),
        Some((stale, serde_json::json!({"state":"unavailable"})))
    ));
    assert!(chapter_frame(&state).contains("Chapter 2 of 2"));
    let mut revoked = chapter_response();
    revoked["trail_session_id"] = "codex:000000000000000000000000".into();
    let query = state.native_chapter_query().unwrap();
    assert!(state.apply_receipt_summaries(&read, receipts, Some((query, revoked))));
    assert!(!chapter_frame(&state).contains("Chapter 2 of 2"));
}

#[test]
fn legacy_recheck_after_local_collapse_honors_withdrawal_without_reopening_turns() {
    for withdrawn in [false, true] {
        let (mut state, read) = chapter_session();
        let req = start_chapters(&mut state);
        assert!(state.finish_chapters(&req, Some(chapter_response())));
        state.handle_key(KeyCode::Enter);
        let latest = state.pending_chapters().unwrap().clone();
        let mut history = chapter_response();
        history["chapters"][1]["turns"] = serde_json::json!([
            {"turn":3,"exchange_id":"c","summary":"Measured the margins."},
            history["latest_turn"]
        ]);
        history["latest_turn"] = serde_json::Value::Null;
        assert!(state.finish_chapters(&latest, Some(history.clone())));
        let check = state.native_chapter_query().unwrap();
        state.handle_key(KeyCode::Enter);
        if withdrawn {
            history = serde_json::json!({"state":"unavailable"});
        }
        let mut receipts = chapter_batch();
        receipts.sessions.clear();
        assert!(state.apply_receipt_summaries(&read, receipts, Some((check, history))));
        let frame = chapter_frame(&state);
        assert_eq!(frame.contains("Chapter 2 of 2"), !withdrawn);
        assert!(!frame.contains("Measured the margins."));
        if !withdrawn {
            assert_eq!(state.native_chapter_query().unwrap().expand, None);
        }
    }
}

// spec[verify session.grid.activity] spec[verify ui.chip.project-label]
#[test]
fn session_activity_keeps_whole_labels_as_a_rex_pane_resizes() {
    use vapor_proto::ProviderKind;
    let mut row = task("a", "Build", "working");
    row.project = "App".into();
    row.headline = "Reading files".into();
    let mut state = compact_sessions(vec![row.clone()]);
    let activity = |state: &mut TuiState, width, label: &str| {
        state.set_terminal_width(width);
        let mut view = Terminal::new(TestBackend::new(width, 22)).unwrap();
        view.draw(|f| ui::draw_frame(f, state)).unwrap();
        view.backend()
            .buffer()
            .content()
            .chunks_exact(usize::from(width))
            .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
            .find(|line| line.contains(label))
            .unwrap()
    };
    // At 100 columns the detail opens and the list shrinks to 38.
    for (width, suffix) in [
        (30, "Codex  app│"),
        (52, "Reading files · Codex · app"),
        (100, "Codex  app││"),
        (132, "Reading files · Codex · app"),
        (30, "Codex  app│"),
    ] {
        let line = activity(&mut state, width, "Reading files");
        assert!(line.contains(suffix), "{width}: {line}");
    }
    let mut column = None;
    for label in ["Reading files", "Searching", "Running commands", "Thinking"] {
        row.headline = label.into();
        state.update_tasks(vec![row.clone()]);
        let line = activity(&mut state, 30, label);
        let cells = unicode_width::UnicodeWidthStr::width(line.split_once("app").unwrap().0);
        assert_eq!(*column.get_or_insert(cells), cells, "{line}");
    }
    for provider in [
        ProviderKind::Codex,
        ProviderKind::Claude,
        ProviderKind::Antigravity,
    ] {
        row.provider = provider;
        row.headline = "Running commands".into();
        row.project = "世界".into();
        state.update_tasks(vec![row.clone()]);
        let line = activity(&mut state, 30, "Running commands");
        // TestBackend leaves a blank continuation cell after each wide glyph.
        assert!(line.contains("世 界 "), "{line}");
        row.facets.insert(
            "vapor.mission".into(),
            serde_json::json!({"mission_id":"desk","run_id":"work"}),
        );
        state.update_tasks(vec![row.clone()]);
        let line = activity(&mut state, 30, "Running commands");
        assert!(line.contains("Mission"), "{line}");
        let wide = activity(&mut state, 62, "Running commands");
        assert!(wide.contains(" · Mission · 世 界 "), "{wide}");
        row.facets.clear();
    }
}

// spec[verify session.grid.activity] spec[verify ui.action.gesture]
#[test]
fn side_panel_shows_activity_and_projects_before_a_prompt() {
    use vapor_proto::ProviderKind;
    let mut request = task("a", "Review the delivery plan", "waiting");
    request.provider = ProviderKind::Claude;
    request.project = "Website".into();
    request.attention = Some(TaskAttention {
        kind: AttentionKind::Permission,
        message: "Review the pending operation".into(),
        since_secs: 1,
    });
    request.rex_block = Some("block-a".into());
    let mut work = task("b", "Check the keyboard shortcuts", "working");
    work.headline = "Editing files".into();
    work.project = "Desktop".into();
    bind_summary(&mut work);
    work.host_id = Some(vapor_proto::HostId("studio".into()));
    work.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    let mut ready = task("c", "Compare the compact layouts", "idle");
    ready.provider = ProviderKind::Antigravity;
    let mut state = compact_sessions(vec![
        request,
        work,
        ready,
        task("d", "Publish the guide", "exited"),
    ]);
    let read = state.summary_query("studio", &["b".into()]).unwrap();
    let batch = serde_json::from_value(serde_json::json!({
        "host_id":"studio", "sessions":[{
            "task_id":"b","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":1,"summary":"Tested the keyboard path."},
            "latest_turn":{"turn":1,"exchange_id":"b","summary":"The shortcuts work at 30 columns."}
        }]
    }))
    .unwrap();
    assert!(state.apply_session_summaries(&read, Some(batch)));
    let pane = support::sized_surface(54, 30, "side-panel.svg", |f| ui::draw_frame(f, &state));
    for text in [
        "n New prompt",
        "o Open in Rex",
        "Enter detail",
        "5 Missions",
        "q Quit",
        "Claude Code",
        "Approval",
        "Editing files",
        "The shortcuts work at 30 columns.",
        "Codex",
        "Antigravity",
        "Ended",
        "desktop",
    ] {
        assert!(pane.contains(text), "Missing {text} in {pane}");
    }
    click_label(&mut state, &pane, "n New prompt");
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
    assert!(state.handle_key(KeyCode::Char('o')).is_none());
    assert_eq!(state.draft, "o");
    state.handle_key(KeyCode::Esc);
    let prompt = state.handle_key(KeyCode::Char('n'));
    assert!(prompt.is_none());
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
}

// spec[verify session.grid.activity] spec[verify summary.pending.original]
#[test]
fn side_panel_reads_only_bound_local_replies_and_withdraws_them() {
    let mut work = host_session("studio");
    bind_summary(&mut work);
    work.title = "Check viewport sizes".into();
    work.headline = "Reading files".into();
    let mut state = compact_sessions(vec![work.clone()]);
    let ids = vec![work.id.clone()];
    let read = state.summary_query("studio", &ids).unwrap();
    assert!(read.query.tasks[0].reply_excerpt);
    let rows: vapor_proto::chapters::SessionSummaries = serde_json::from_value(serde_json::json!({
        "host_id":"studio", "sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"indexed_activity",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":2,"summary":"Indexed counts."},
            "latest_turn":{"turn":2,"exchange_id":"b","summary":"Counted two turns."},
            "reply_excerpt":{"turn":2,"exchange_id":"b","summary":"Both screen sizes fit."}
        }]
    }))
    .unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    assert!(state.has_pending_turns());
    let pane = checkpoint(&state, 54, "side-reply.svg");
    for expected in ["Reading files", "Reply", "Both screen sizes fit."] {
        assert!(pane.contains(expected), "{pane}");
    }
    assert!(!pane.contains("Counted two turns."));
    state.set_terminal_width(30);
    let narrow = checkpoint(&state, 30, "preview-reply.svg");
    assert!(narrow.contains("Reply · Both screen size…"), "{narrow}");
    assert!(narrow.contains("Reading files    terminal"), "{narrow}");
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 30, "side-detail.svg");
    assert!(
        detail.contains("Reply") && detail.contains("Both screen sizes fit."),
        "{detail}"
    );
    assert!(!detail.contains("Latest turn") && !detail.contains("Summarizing"));
    state.clear_pending_turns();
    assert!(!session_frame(&state).contains("Both screen sizes fit."));
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    let mut invalid = rows.clone();
    invalid.sessions[0].reply_excerpt.as_mut().unwrap().turn = 4;
    assert!(!state.apply_session_summaries(&read, Some(invalid)));
    assert!(!session_frame(&state).contains("Both screen sizes fit."));
    let read = state.summary_query("studio", &ids).unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    work.facets.clear();
    state.update_tasks(vec![work.clone()]);
    assert!(!state.apply_session_summaries(&read, Some(rows)));
    assert!(state.summary_query("studio", &ids).is_none());
    assert!(!session_frame(&state).contains("Both screen sizes fit."));
    bind_summary(&mut work);
    work.session_id = None;
    state.update_tasks(vec![work]);
    let unbound = state.summary_query("studio", &ids).unwrap();
    assert!(!unbound.query.tasks[0].reply_excerpt);
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_tracks_host_support_without_losing_the_selected_session() {
    let mut row = host_session("studio");
    row.rex_block = Some("block-1".into());
    let mut state = compact_sessions(vec![row.clone()]);
    for version in [None, Some("1"), Some("invalid"), Some("1"), None] {
        let mut snapshot = vapor_proto::PoolSnapshot::default();
        if let Some(value) = version {
            snapshot.metadata.insert("rex-panel".into(), value.into());
        }
        state.update_snapshot(snapshot);
        assert_eq!(state.selected_task(), Some(&row));
        let available = version == Some("1");
        assert_eq!(session_frame(&state).contains("Open in Rex"), available);
        assert_eq!(state.handle_key(KeyCode::Char('o')).is_some(), available);
    }
    assert!(session_frame(&state).contains("n New prompt"));
    let mut state = send_from_side_panel();
    state.update_snapshot(Default::default());
    state.finish_dispatch(
        "Check the release",
        Ok(task("new", "Starting", "launching")),
    );
    assert!(state.draft.is_empty());
    assert!(session_frame(&state).contains("Host chose the tab"));
}

// spec[verify ui.action.gesture] spec[verify ui.navigation.compact-detail]
#[test]
fn side_panel_opens_only_the_pane_that_offered_the_action() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use vapor_app_core::InputMode;
    let mut task = host_session("studio");
    task.rex_block = Some("block-1".into());
    let mut state = compact_sessions(vec![task.clone()]);
    state.rex_focus_available = false;
    assert!(!session_frame(&state).contains("Open in Rex"));
    assert_eq!(state.handle_key(KeyCode::Char('o')), None);
    state.rex_focus_available = true;
    let expected = Some(TuiAction::OpenInRex(Box::new(task.clone())));
    assert_eq!(state.handle_key(KeyCode::Char('o')), expected);
    assert_eq!(
        state.handle_modified_key(KeyCode::Char('o'), KeyModifiers::CONTROL),
        None
    );
    let click = |screen: &str, label: &str| {
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(label))
            .unwrap();
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row: row as u16,
            column: unicode_width::UnicodeWidthStr::width(line.split_once(label).unwrap().0) as u16,
            modifiers: KeyModifiers::NONE,
        }
    };
    state.set_terminal_width(30);
    let first = checkpoint(&state, 30, "side-focus.svg");
    assert!(
        first.contains("n New prompt")
            && first.contains("Enter detail")
            && first.contains("q Quit"),
        "{first}"
    );
    let button = click(&first, "o Open in Rex");
    assert_eq!(state.handle_mouse(button), expected);
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::End);
    assert!(session_frame(&state).contains("› Open in Rex"));
    state.handle_key(KeyCode::Home);
    assert!(session_frame(&state).contains("› Open session"));
    let menu = checkpoint(&state, 30, "side-menu.svg");
    assert_eq!(state.handle_mouse(click(&menu, "Open in Rex")), expected);
    assert_eq!(state.editor, InputMode::Normal);
    state.handle_key(KeyCode::Enter);
    assert!(state.detail_open);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::Down);
    task.rex_block = Some("block-2".into());
    state.update_tasks(vec![task.clone()]);
    assert_eq!(state.editor, InputMode::Normal);
    assert_eq!(state.handle_mouse(button), None);
    // Reopening the menu and a click can arrive together before the next paint.
    state.handle_key(KeyCode::Char('.'));
    assert_eq!(state.handle_mouse(click(&menu, "Open in Rex")), None);
    if state.editor == InputMode::ContextMenu {
        state.handle_key(KeyCode::Esc);
    }
    let offered = checkpoint(&state, 30, "side-focus-rebound.svg");
    task.session_id = Some(vapor_proto::SessionId("changed".into()));
    state.update_tasks(vec![task.clone()]);
    assert_eq!(state.handle_mouse(click(&offered, "o Open in Rex")), None);
    for (block, life) in [
        (None, vapor_proto::TaskState::Working),
        (Some(" "), vapor_proto::TaskState::Idle),
        (Some("old"), vapor_proto::TaskState::Failed),
        (Some("old"), vapor_proto::TaskState::Exited),
    ] {
        task.rex_block = block.map(str::to_owned);
        task.state = life;
        state.update_tasks(vec![task.clone()]);
        assert!(!session_frame(&state).contains("Open in Rex"));
        assert_eq!(state.handle_key(KeyCode::Char('o')), None);
    }
}

// spec[verify session.summary.generated+2] spec[verify session.grid.activity]
#[test]
fn side_panel_never_labels_an_older_turn_as_the_latest_reply() {
    let mut row = host_session("studio");
    bind_summary(&mut row);
    row.facets.insert(
        "vapor.mission".into(),
        serde_json::json!({"mission_id":"desk","run_id":"run"}),
    );
    let mut state = compact_sessions(vec![row]);
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    let batch = serde_json::from_value(serde_json::json!({
        "host_id":"studio", "sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":1,"summary":"Compared the panes."},
            "latest_turn":{"turn":1,"exchange_id":"a","summary":"First layout only."},
            "pending_from":2,
            "reply_excerpt":{"turn":2,"exchange_id":"b","summary":"Both layouts fit."}
        }]
    }))
    .unwrap();
    assert!(state.apply_session_summaries(&read, Some(batch)));
    let pane = session_frame(&state);
    assert!(
        pane.contains("Both layouts fit.") && pane.contains(" · Mission"),
        "{pane}"
    );
    assert!(!pane.contains("First layout only."), "{pane}");
    state.handle_key(KeyCode::Enter);
    let detail = session_frame(&state);
    for text in [
        "Chapter",
        "Compared the panes.",
        "Reply excerpt",
        "Both layouts fit.",
    ] {
        assert!(detail.contains(text), "{detail}");
    }
    assert!(!detail.contains("Latest turn"), "{detail}");
    state.clear_pending_turns();
    let after = session_frame(&state);
    assert!(
        !after.contains("Both layouts fit.")
            && after.contains("Previous turn")
            && after.contains("First layout only."),
        "{after}"
    );
}

// spec[verify ui.action.gesture]
fn send_from_side_panel() -> TuiState {
    let mut state = compact_sessions(vec![task("old", "Review comments", "working")]);
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("Check the release");
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch("Check the release".into()))
    );
    state.start_dispatch();
    state
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_does_not_repeat_a_send_in_flight() {
    let mut state = send_from_side_panel();
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    let sending = checkpoint(&state, 54, "side-sending.svg");
    assert!(
        sending.contains("Sending")
            && sending.contains("Esc close")
            && !sending.contains("Enter send"),
        "{sending}"
    );
    let mut current = task("new", "Check the release", "working");
    current.updated_at_secs += 1;
    state.update_tasks(vec![
        task("old", "Review comments", "working"),
        current.clone(),
    ]);
    state.finish_dispatch(
        "Check the release",
        Ok(task("new", "Starting", "launching")),
    );
    assert!(state.draft.is_empty());
    assert_eq!(state.editor, vapor_app_core::InputMode::Normal);
    assert_eq!(state.selected_task(), Some(&current));
    assert!(session_frame(&state).contains("Session dispatched"));
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_preserves_edits_and_navigation_when_the_launch_finishes() {
    use vapor_app_core::{InputMode, WorkspaceTab};
    for change in ["type", "restore", "reopen", "switch"] {
        let mut state = send_from_side_panel();
        match change {
            "type" => state.paste_draft(" on Linux"),
            "restore" => {
                state.handle_key(KeyCode::Char('x'));
                state.handle_key(KeyCode::Backspace);
            }
            other => {
                state.handle_key(KeyCode::Esc);
                if other == "reopen" {
                    state.handle_key(KeyCode::Char('n'));
                    // Replace the pending draft with a new one containing identical text.
                    state.voice_key(
                        crossterm::event::KeyEvent::new(
                            KeyCode::Char('u'),
                            crossterm::event::KeyModifiers::CONTROL,
                        ),
                        Instant::now(),
                        false,
                    );
                    state.paste_draft("Check the release");
                    assert_eq!(state.draft, "Check the release");
                } else {
                    state.handle_key(KeyCode::Char('2'));
                    assert_ne!(state.workspace, WorkspaceTab::Sessions);
                }
            }
        }
        let before = (state.workspace, state.editor, state.draft.clone());
        state.finish_dispatch(
            "Check the release",
            Ok(task("new", "Starting", "launching")),
        );
        assert_eq!(state.selected_task().unwrap().id, "old", "{change}");
        assert_eq!(
            (state.workspace, state.editor, state.draft.clone()),
            before,
            "{change}"
        );
        assert!(
            session_frame(&state).contains("Session dispatched"),
            "{change}"
        );
        if state.editor == InputMode::Composer {
            assert_eq!(
                state.handle_key(KeyCode::Enter),
                Some(TuiAction::Dispatch(before.2))
            );
        }
    }
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_retains_an_unconfirmed_send_without_repeating_it_on_enter() {
    use crossterm::event::KeyModifiers;
    let mut state = send_from_side_panel();
    state.dispatch_unconfirmed("Check the release");
    for _ in 0..3 {
        assert_eq!(state.handle_key(KeyCode::Enter), None);
    }
    assert_eq!(state.draft, "Check the release");
    let text = checkpoint(&state, 54, "side-unconfirmed.svg");
    assert!(
        text.contains("Check Rex") && text.contains("Ctrl+R retry") && !text.contains("Enter send"),
        "{text}"
    );
    assert_eq!(
        state.handle_modified_key(KeyCode::Char('r'), KeyModifiers::CONTROL),
        Some(TuiAction::Dispatch(state.draft.clone()))
    );
    state.start_dispatch();
    assert_eq!(
        state.handle_modified_key(KeyCode::Char('r'), KeyModifiers::CONTROL),
        None
    );
    state.paste_draft(" notes");
    state.dispatch_unconfirmed("Check the release");
    assert_eq!(state.draft, "Check the release notes");
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch(state.draft.clone()))
    );
}

// spec[verify compose.draft.recover]
// spec[verify ui.action.check-before-repeat]
#[test]
fn side_panel_checks_an_unconfirmed_send_across_close_search_and_return() {
    use crossterm::event::KeyModifiers;
    for when in ["before close", "during search", "after return"] {
        let mut state = send_from_side_panel();
        if when == "before close" {
            state.dispatch_unconfirmed("Check the release");
        }
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Char('/'));
        state.handle_key(KeyCode::Char('R'));
        if when == "during search" {
            state.dispatch_unconfirmed("Check the release");
        }
        assert_eq!(state.draft, "R");
        state.handle_key(KeyCode::Esc);
        if when == "during search" {
            let mut row = task("old", "Review comments", "working");
            row.rex_block = Some("block-1".into());
            state.update_tasks(vec![row]);
            state.set_terminal_width(30);
            let list = checkpoint(&state, 30, "side-closed.svg");
            assert!(
                list.contains("n Open draft") && list.contains("o Open in Rex"),
                "{list}"
            );
            click_label(&mut state, &list, "n Open draft");
        } else {
            state.handle_key(KeyCode::Char('n'));
        }
        if when == "after return" {
            assert!(session_frame(&state).contains("Sending"));
            assert_eq!(state.handle_key(KeyCode::Enter), None);
            state.dispatch_unconfirmed("Check the release");
        }
        assert_eq!(state.draft, "Check the release", "{when}");
        let view = if when == "during search" {
            checkpoint(&state, 30, "side-return.svg")
        } else {
            session_frame(&state)
        };
        for label in [
            "Check the release",
            "Check Rex",
            "Ctrl+R retry",
            "Esc close",
        ] {
            assert!(view.contains(label), "{when}: {view}");
        }
        assert!(!view.contains("Enter send"));
        assert_eq!(state.handle_key(KeyCode::Enter), None);
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Char('n'));
        assert_eq!(state.handle_key(KeyCode::Enter), None);
        assert_eq!(
            state.handle_modified_key(KeyCode::Char('r'), KeyModifiers::CONTROL),
            Some(TuiAction::Dispatch("Check the release".into()))
        );
        state.start_dispatch();
        assert_eq!(
            state.handle_modified_key(KeyCode::Char('r'), KeyModifiers::CONTROL),
            None
        );
    }
}

// spec[verify compose.draft.recover]
#[test]
fn side_panel_late_success_only_clears_the_submitted_revision_when_closed() {
    for edit in ["none", "append", "undo"] {
        let mut state = send_from_side_panel();
        if edit != "none" {
            state.handle_key(KeyCode::Char('x'));
            if edit == "undo" {
                state.handle_key(KeyCode::Backspace);
            }
        }
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Char('/'));
        state.handle_key(KeyCode::Char('R'));
        state.finish_dispatch(
            "Check the release",
            Ok(task("new", "Starting", "launching")),
        );
        assert_eq!(state.draft, "R");
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Char('n'));
        let expected = match edit {
            "none" => "",
            "append" => "Check the releasex",
            _ => "Check the release",
        };
        assert_eq!(state.draft, expected, "{edit}");
        assert!(!session_frame(&state).contains("Sending"));
    }
}

// spec[verify compose.draft.recover]
#[test]
fn side_panel_keeps_a_rejected_send_until_retry_or_discard() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    for closed in [true, false] {
        let mut state = send_from_side_panel();
        if closed {
            state.handle_key(KeyCode::Esc);
        }
        state.finish_dispatch("Check the release", Err("Send rejected (HTTP 400)".into()));
        if !closed {
            state.handle_key(KeyCode::Esc);
        }
        state.handle_key(KeyCode::Char('n'));
        assert!(session_frame(&state).contains("HTTP 400"));
        assert_eq!(
            state.handle_key(KeyCode::Enter),
            Some(TuiAction::Dispatch("Check the release".into()))
        );
        state.start_dispatch();
        state.dispatch_unconfirmed("Check the release");
        state.voice_key(
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            Instant::now(),
            false,
        );
        let cleared = session_frame(&state);
        assert!(
            !cleared.contains("Check Rex") && !cleared.contains("Ctrl+R retry"),
            "{cleared}"
        );
        state.handle_key(KeyCode::Esc);
        assert!(session_frame(&state).contains("n New prompt"));
        state.handle_key(KeyCode::Char('n'));
        assert!(state.draft.is_empty());
        assert!(!session_frame(&state).contains("Ctrl+R retry"));
    }
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_rejected_launch_keeps_the_draft_and_can_retry() {
    let mut state = send_from_side_panel();
    state.enable_manual_missions();
    state.set_terminal_width(30);
    state.finish_dispatch("Check the release", Err("Send rejected (HTTP 400)".into()));
    assert_eq!(state.editor, vapor_app_core::InputMode::Composer);
    assert_eq!(state.draft, "Check the release");
    assert_eq!(state.selected_task().unwrap().id, "old");
    let error = checkpoint(&state, 30, "side-retry.svg");
    assert!(
        error.contains("HTTP 400") && error.contains("Enter send") && error.contains("Esc close"),
        "{error}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch(state.draft.clone()))
    );
    state.start_dispatch();
    state.finish_dispatch(
        "Check the release",
        Ok(task("new", "Starting", "launching")),
    );
    assert_eq!(state.selected_task().unwrap().id, "new");
    state.finish_dispatch("Check the release", Err("Old error".into()));
    assert!(!session_frame(&state).contains("Old error"));
}

// spec[verify summary.pending.original]
#[test]
fn side_panel_hidden_titles_cannot_renew_an_old_reply_request() {
    let mut row = host_session("studio");
    bind_summary(&mut row);
    let mut state = compact_sessions(vec![row]);
    let visible = state.summary_query("studio", &["shared".into()]).unwrap();
    assert!(visible.query.tasks[0].reply_excerpt);
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('z'));
    assert_eq!(state.sessions.total_matching, 0);
    let hidden = state.summary_query("studio", &[]).unwrap();
    assert!(!hidden.query.tasks[0].reply_excerpt);
    assert!(!visible.is_current(&state));
    assert!(hidden.is_current(&state));
}

// spec[verify summary.pending.original]
#[test]
fn side_panel_ambiguous_rows_cannot_request_or_keep_a_private_reply() {
    let mut row = host_session("studio");
    bind_summary(&mut row);
    let mut state = compact_sessions(vec![row.clone()]);
    let original = state.summary_query("studio", &["shared".into()]).unwrap();
    let mut other = row.clone();
    other.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({"provider":"codex","id":"22222222-2222-2222-2222-222222222222"}),
    );
    state.update_tasks(vec![row.clone(), other]);
    assert!(!original.is_current(&state));
    assert!(state.summary_query("studio", &["shared".into()]).is_none());
    state.update_tasks(vec![row]);
    assert!(!original.is_current(&state));
    let refreshed = state.summary_query("studio", &["shared".into()]).unwrap();
    assert!(refreshed.query.tasks[0].reply_excerpt);
}

// spec[verify ui.action.gesture]
#[test]
fn side_panel_opens_only_the_action_advertised_before_a_reader_change() {
    use vapor_app_core::InputMode;
    let mut row = host_session("studio");
    bind_summary(&mut row);
    row.rex_block = Some("pane".into());
    let mut state = compact_sessions(vec![row]);
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::Down);
    assert!(!session_frame(&state).contains("Read chapters"));
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    assert_eq!(state.editor, InputMode::Normal);
    state.handle_key(KeyCode::Char('.'));
    state.handle_key(KeyCode::Down);
    assert!(session_frame(&state).contains("Read chapters"));
    assert!(!state.apply_session_summaries(&read, None));
    assert_eq!(state.editor, InputMode::Normal);
    assert_eq!(state.handle_key(KeyCode::Enter), None);
}

// spec[verify session.grid.activity]
#[test]
fn side_panel_never_leaves_a_group_heading_without_a_session_when_resized() {
    let mut state = compact_sessions(vec![
        task("first", "Fix checkout", "working"),
        task("last", "Test checkout", "exited"),
    ]);
    state.set_terminal_width(52);
    let mut saw_recent = false;
    for height in 10..=22 {
        let mut view = Terminal::new(TestBackend::new(52, height)).unwrap();
        view.draw(|frame| ui::draw_frame(frame, &state)).unwrap();
        let text: String = view
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        if text.contains("Recent") {
            assert!(
                text.contains("Test checkout"),
                "Heading alone at {height} rows in {text}"
            );
            saw_recent = true;
        }
    }
    assert!(saw_recent);
}

// spec[verify ui.terminal.responsive]
#[test]
fn launch_grid_reflows_from_menu_to_cells_without_changing_the_target() {
    let mut rows = Vec::new();
    for (id, title) in [
        ("a", "Check links"),
        ("b", "Read the score"),
        ("c", "Update the graph"),
        ("d", "Review sources"),
        ("e", "Check the reader"),
    ] {
        let mut row = task(id, title, "working");
        row.prompt = format!("Continue {id} on the selected host.");
        row.headline = "Reading files".into();
        rows.push(row);
    }
    rows.push(task("z", "Archive links", "idle"));
    let mut state = compact_sessions(rows);
    state.set_terminal_width(100);
    let wide = checkpoint(&state, 100, "grid-wide.svg");
    assert!(
        wide.lines()
            .any(|line| line.contains("Check links") && line.contains("Read the score")),
        "{wide}"
    );
    assert!(wide.contains("Continue a on the selected host."));
    state.handle_key(KeyCode::Right);
    assert_eq!(state.selected_task().unwrap().id, "b");
    state.handle_key(KeyCode::Down);
    assert_eq!(state.selected_task().unwrap().id, "d");
    state.handle_key(KeyCode::Down);
    assert_eq!(state.selected_task().unwrap().id, "e");
    state.handle_key(KeyCode::Down);
    assert_eq!(state.selected_task().unwrap().id, "z");
    for key in [KeyCode::Up, KeyCode::Up] {
        state.handle_key(key);
    }
    assert_eq!(state.selected_task().unwrap().id, "d");
    state.handle_key(KeyCode::Right);
    assert_eq!(state.selected_task().unwrap().id, "d");
    state.handle_key(KeyCode::Left);
    assert_eq!(state.selected_task().unwrap().id, "c");

    state.set_terminal_width(99);
    let compact = checkpoint(&state, 99, "grid-compact.svg");
    assert!(!compact.contains("Session detail"));
    assert!(
        !compact
            .lines()
            .any(|line| line.contains("Check links") && line.contains("Read the score"))
    );
    assert_eq!(state.selected_task().unwrap().id, "c");

    state.set_terminal_width(152);
    let wider = checkpoint(&state, 152, "grid-pointer.svg");
    assert!(
        wider
            .lines()
            .any(|line| ["Check links", "Read the score", "Update the graph"]
                .iter()
                .all(|title| line.contains(title))),
        "{wider}"
    );
    click_label(&mut state, &wider, "Read the score");
    assert_eq!(state.selected_task().unwrap().id, "b");
    state.set_terminal_width(54);
    let detail = checkpoint(&state, 54, "grid-return.svg");
    assert!(detail.contains("Continue b on the selected host.") && detail.contains("Esc back"));
    state.handle_key(KeyCode::Esc);
    assert!(!state.detail_open);
    assert_eq!(state.selected_task().unwrap().id, "b");
}

// spec[verify summary.mission.replies]
#[test]
fn launch_mission_result_folds_and_survives_a_resize_or_replacement() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Desk",
        "Local",
    );
    state.handle_key(KeyCode::Char('5'));
    let body = format!(
        "Verified the sources.\n\nEvidence follows.\n{}Which source should we keep? Please confirm.\nEnd of report.",
        "Detail. ".repeat(5120)
    );
    state.missions.push(serde_json::from_value(serde_json::json!({
        "id":"review", "host":"studio", "revision":7,"status":"active",
        "brief":{"title":"Review sources","instructions":"Check dates.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":30000000,"goals":[], "last_result":body, "pending_wake":false
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    let preview = checkpoint(&state, 62, "result-folded.svg");
    for text in [
        "Verified the sources.",
        "Which source should we keep?",
        "Excerpt",
        "Show result",
        "30.00",
    ] {
        assert!(preview.contains(text), "{text} missing from {preview}");
    }
    assert!(!preview.contains("Detail."));
    {
        let mut chat = state.clone();
        chat.enable_session_input(true);
        chat.handle_key(KeyCode::Char('i'));
        click_label(&mut chat, &preview, "Show result");
        chat.handle_key(KeyCode::Char('x'));
        let draft = checkpoint(&chat, 30, "result-question.svg");
        assert!(
            draft.lines().any(|line| line.trim() == "x")
                && draft.contains("Enter chat · Esc keep")
                && !draft.contains("Show result")
                && !draft.contains("x Collapse"),
            "{draft}"
        );
        chat.handle_key(KeyCode::Esc);
        assert!(chapter_frame_at(&chat, 30).contains("x Show result"));
    }
    state.missions[0].last_summary = Some("Sources verified. Which source should we keep?".into());
    let concise = checkpoint(&state, 62, "result-summary.svg");
    assert!(
        concise.contains("Sources verified.") && concise.contains("Which source should we keep?")
    );
    assert!(concise.contains("✦") && !concise.contains("Excerpt") && !concise.contains("Detail."));
    click_label(&mut state, &concise, "Show result");
    let opened = checkpoint(&state, 62, "result-open.svg");
    assert!(
        opened.contains("Detail.") && opened.contains("Collapse"),
        "{opened}"
    );
    state.handle_key(KeyCode::End);
    let end = checkpoint(&state, 30, "result-end.svg");
    assert!(
        end.contains("End of report.") && end.contains("Collapse"),
        "{end}"
    );
    state.handle_key(KeyCode::Char('x'));
    assert_eq!(state.page_scroll.get(), 0);
    assert_eq!(checkpoint(&state, 62, "result-return.svg"), concise);
    state.handle_key(KeyCode::Char('x'));
    state.handle_key(KeyCode::End);
    state.missions[0].last_summary = None;
    assert_eq!(checkpoint(&state, 30, "result-reading.svg"), end);
    state.handle_key(KeyCode::Char('x'));
    assert_eq!(checkpoint(&state, 62, "result-withdrawn.svg"), preview);
    state.handle_key(KeyCode::Char('x'));
    state.missions[0].last_result = Some(format!("Review paused.\n{}", "Private. ".repeat(240)));
    let revised = checkpoint(&state, 62, "result-replaced.svg");
    assert!(
        revised.contains("Show result") && revised.contains("Review paused."),
        "{revised}"
    );
    assert!(!revised.contains("Verified the sources."));
}

// spec[verify session.timeline.composer] spec[verify ui.focus.prompt]
#[test]
fn session_reply_keeps_live_context_and_yields_to_grid_navigation() {
    use vapor_proto::{
        ViewNode,
        panel::App,
        session_input::{Availability, Target},
    };
    use vapor_tui::app::{
        panel::{Answer, Request},
        reply::{InputRequest, InputResponse},
    };
    let (mut state, _) = chapter_session();
    let mut sample = state.selected_task().unwrap().clone();
    sample.headline = "Reading files".into();
    state.update_tasks(vec![sample.clone(), host_session("south")]);
    state.enable_session_input(true);
    let read = state.summary_query("desk", &["a".into()]).unwrap();
    state.handle_key(KeyCode::Enter);
    let now = pin_reading_tab(&mut state, App::Forum, "Plan");
    let forum = state.panel_request(now, true).unwrap();
    assert!(matches!(&*forum, Request::Forum { .. }));
    let section = serde_json::from_value(serde_json::json!({
        "id": "threads", "title": "Threads",
        "items": [{"id": "one", "title": "Screen sizes"}]
    }))
    .unwrap();
    state.finish_panel(
        &forum,
        Some(Answer::Forum(ViewNode::SectionList {
            sections: vec![section],
        })),
    );
    let Some(TuiAction::SessionInput(request)) = state.handle_key(KeyCode::Char('i')) else {
        panic!()
    };
    let InputRequest::Read(subject) = &*request else {
        panic!()
    };
    let offer = Availability {
        steer_turn: None,
        prompt_revision: 1,
        target: Target {
            subject: subject.clone(),
            instance: "a".repeat(32),
            generation: "b".repeat(32),
        },
        idle: false,
    };
    state.finish_session_input(&request, Some(InputResponse::Offer(offer.clone())));
    state.paste_reply("Check tablet?");
    let first = support::sized_surface(32, 12, "reply-context-first.svg", |f| {
        ui::draw_frame(f, &state)
    });
    let (before, _) = first.split_once("Check tablet?").expect("first draft");
    assert!(before.contains("Reading files"), "{first}");
    assert!(!first.contains('✦'), "{first}");
    assert!(state.apply_session_summaries(&read, Some(chapter_batch())));
    let compact = checkpoint(&state, 32, "reply-context-narrow.svg");
    sample.headline = "Thinking".into();
    state.update_tasks(vec![sample, host_session("south")]);
    state.set_terminal_width(118);
    assert_eq!(state.handle_key(KeyCode::Left), None);
    assert_eq!(state.handle_key(KeyCode::Char('s')), None);
    assert_eq!(state.selected_task().unwrap().id, "a");
    let wide = support::sized_surface(118, 32, "reply-context-wide.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(!wide.contains("Reading files"));
    assert_eq!(state.handle_key(KeyCode::Esc), None);
    assert_eq!(state.handle_key(KeyCode::Right), None);
    assert_eq!(state.selected_task().unwrap().title, "south");
    assert_eq!(state.handle_key(KeyCode::Left), None);
    assert_eq!(state.selected_task().unwrap().id, "a");
    let Some(TuiAction::SessionInput(request)) = state.handle_key(KeyCode::Char('i')) else {
        panic!()
    };
    state.finish_session_input(&request, Some(InputResponse::Offer(offer)));
    state.set_terminal_width(32);
    let restored = support::sized_surface(32, 18, "reply-context-restored.svg", |f| {
        ui::draw_frame(f, &state)
    });
    let short = support::sized_surface(32, 12, "reply-context-short.svg", |f| {
        ui::draw_frame(f, &state)
    });
    for (text, width, activity, draft) in [
        (&compact, 32, "Reading files", "Check tablet?"),
        (&wide, 118, "Thinking", "Check tablets?"),
        (&restored, 32, "Thinking", "Check tablets?"),
        (&short, 32, "Thinking", "Check tablets?"),
    ] {
        // The grid repeats the status and latest turn. Check the detail
        // positions explicitly so a list-only match cannot pass this test.
        let rows: Vec<_> = text.lines().collect();
        let line = |value: &str| {
            rows.iter()
                .rposition(|row| row.contains(value))
                .unwrap_or_else(|| panic!("missing {value} in {text}"))
        };
        let order = [
            "Plan",
            activity,
            "Compared both tablet sizes.",
            "The columns fit.",
            "Enter queue",
            draft,
            "Esc keep draft",
        ]
        .map(line);
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{text}");
        // The 32-column editor may clip the session name beside activity.
        assert_eq!(line("Review the"), line(activity), "{text}");
        assert!(!text.contains("Terminal · Codex"), "{text}");
        if rows.len() <= 18 {
            assert!(text.contains("✦ Compared both tablet sizes."), "{text}");
            assert!(text.contains("✦ The columns fit."), "{text}");
        } else {
            assert!(
                text.contains("✦ Chapter") && text.contains("✦ Latest turn"),
                "{text}"
            );
        }
        if width == 118 {
            assert!(text.contains("south"), "{text}");
            for value in ["Plan", activity, "The columns fit.", draft] {
                let (before, _) = rows[line(value)].rsplit_once(value).unwrap();
                assert!(before.chars().count() > width / 2, "{text}");
            }
        }
        if rows.len() >= 18 {
            assert!(line("Screen sizes") < line(activity), "{text}");
        }
    }
}

#[test]
fn launch_session_reply_is_bound_across_resize_recovery_and_replacement() {
    use vapor_proto::session_input::{Availability, Phase, Receipt, Target, Timing};
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    let mut state = compact_sessions(vec![host_session("north"), host_session("south")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 54, "reply-idle.svg");
    assert!(detail.contains("i Reply to session"), "{detail}");
    let Some(TuiAction::SessionInput(read)) = state.handle_key(KeyCode::Char('i')) else {
        panic!()
    };
    let InputRequest::Read(subject) = &*read else {
        panic!()
    };
    let offer = Availability {
        steer_turn: None,
        prompt_revision: 12,
        target: Target {
            subject: subject.clone(),
            instance: "a".repeat(32),
            generation: "b".repeat(32),
        },
        idle: false,
    };
    state.paste_reply("Check both sources.\nAsk before editing.");
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.finish_session_input(&read, Some(InputResponse::Offer(offer.clone())));
    state.set_terminal_width(118);
    let draft = checkpoint(&state, 118, "reply-draft.svg");
    assert!(
        draft.contains("Check both sources.") && draft.contains("Ask before editing."),
        "{draft}"
    );
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    assert!(checkpoint(&state, 118, "reply-invalid.svg").contains("One line"));
    state.handle_key(KeyCode::Esc);
    state.set_terminal_width(42);
    let kept = checkpoint(&state, 42, "reply-kept.svg");
    assert!(kept.contains("i Edit reply"), "{kept}");
    let Some(TuiAction::SessionInput(read)) = state.handle_key(KeyCode::Char('i')) else {
        panic!()
    };
    state.finish_session_input(&read, Some(InputResponse::Offer(offer.clone())));
    state.handle_modified_key(KeyCode::Char('z'), crossterm::event::KeyModifiers::CONTROL);
    state.paste_reply("Which source?");
    let queued = checkpoint(&state, 42, "reply-queue.svg");
    assert!(queued.contains("Enter queue"), "{queued}");
    let Some(TuiAction::SessionInput(send)) = state.handle_key(KeyCode::Enter) else {
        panic!()
    };
    let InputRequest::Send(sent) = &*send else {
        panic!()
    };
    assert_eq!(sent.target, offer.target);
    assert_eq!(sent.timing, Timing::Queue);
    assert_eq!(sent.text, "Which source?");
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::Esc);
    state.set_terminal_width(118);
    checkpoint(&state, 118, "receipt-grid.svg");
    state.handle_key(KeyCode::Right);
    assert_eq!(state.selected_task().unwrap().title, "south");
    state.finish_session_input(&send, None);
    let other = checkpoint(&state, 118, "receipt-other.svg");
    assert!(
        !other.contains("Which source?") && !other.contains("check status"),
        "{other}"
    );
    state.handle_key(KeyCode::Left);
    assert_eq!(state.selected_task().unwrap().title, "north");
    assert_eq!(state.handle_key(KeyCode::Char('i')), None);
    state.set_terminal_width(42);
    let unknown = checkpoint(&state, 42, "reply-unknown.svg");
    assert!(unknown.contains("check status"), "{unknown}");
    let Some(TuiAction::SessionInput(status)) = state.handle_key(KeyCode::Enter) else {
        panic!()
    };
    let InputRequest::Status(key) = &*status else {
        panic!()
    };
    assert_eq!(key.request_id, sent.request_id);
    let receipt = |phase| {
        Some(InputResponse::Receipt(Receipt {
            phase,
            request_id: key.request_id.clone(),
        }))
    };
    state.finish_session_input(&status, receipt(Phase::Queued));
    let waiting = checkpoint(&state, 42, "reply-waiting.svg");
    assert!(waiting.contains("cancel"), "{waiting}");
    let Some(TuiAction::SessionInput(cancel)) =
        state.handle_modified_key(KeyCode::Char('x'), crossterm::event::KeyModifiers::CONTROL)
    else {
        panic!()
    };
    assert!(matches!(&*cancel,InputRequest::Cancel(k) if k == key));
    let mut next = state.selected_task().unwrap().clone();
    next.session_id = Some(vapor_proto::SessionId("other".into()));
    state.update_tasks(vec![next]);
    state.finish_session_input(&cancel, receipt(Phase::Cancelled));
    let revised = checkpoint(&state, 42, "reply-replaced.svg");
    assert!(
        !revised.contains("Which source?") && !revised.contains("cancelled"),
        "{revised}"
    );
    assert!(!matches!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::SessionInput(_) | TuiAction::Dispatch(_))
    ));
}

// spec[verify summary.reader.disclosure] spec[verify summary.media.render]
#[test]
fn launch_original_scrolls_in_place_and_expires_with_the_bound_summary() {
    use vapor_proto::chapters::{SessionSummaries, TurnReport};
    let mut task = host_session("studio");
    bind_summary(&mut task);
    let mut state = compact_sessions(vec![task]);
    state.enable_session_input(true);
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    let rows:SessionSummaries=serde_json::from_value(serde_json::json!({
        "host_id":"studio","sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":2,"summary":"Verified the artwork."},
            "latest_turn":{"turn":2,"exchange_id":"e_22635b11502532f4bbc60355","summary":"Two alternatives are ready."}
        }]
    })).unwrap();
    let mut local = rows.clone();
    local.sessions[0].chapter.summary = "The first turn has no generated summary.".into();
    local.sessions[0].chapter.title = Some("Summary unavailable".into());
    local.sessions[0].latest_turn.summary = "Excerpt · Two alternatives are ready.".into();
    assert!(state.apply_session_summaries(&read, Some(local)));
    let list = checkpoint(&state, 54, "original-excerpt-list.svg");
    assert!(
        !list.contains("✦") && list.contains("Excerpt ·") && list.contains("studio"),
        "{list}"
    );
    state.handle_key(KeyCode::Enter);
    let detail = checkpoint(&state, 54, "original-excerpt-detail.svg");
    assert!(
        !detail.contains("✦") && detail.contains("Excerpt ·") && detail.contains("x Original"),
        "{detail}"
    );
    state.handle_key(KeyCode::Esc);
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    state.handle_key(KeyCode::Enter);
    let folded = checkpoint(&state, 54, "original-ready.svg");
    assert!(
        folded.contains("✦") && folded.contains("x Original"),
        "{folded}"
    );
    let (y, line) = folded
        .lines()
        .enumerate()
        .find(|(_, s)| s.contains("Two alternatives"))
        .unwrap();
    let x = line.find("Two alternatives").unwrap() as u16;
    let Some(TuiAction::ReadOriginal(query)) = state.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: x,
        row: y as u16,
        modifiers: crossterm::event::KeyModifiers::NONE,
    }) else {
        panic!()
    };
    let report = |exchange: &str| -> TurnReport {
        serde_json::from_value(serde_json::json!({
        "state":"ready","host_id":"studio","task_id":"shared","session_id":"wrapper",
        "trail_session_id":"codex:22635b11502532f4bbc60355","turn":2,"exchange_id":exchange,
        "source_revision":"a".repeat(64),
        "response":format!("First alternative.\n\n{}\n\nFile f_0123456789abcdefghjkmnpqrs\nLast alternative.","Evidence. ".repeat(4800)),
        "attachments":[{"id":"f".repeat(64),"kind":"image","label":"First alternative"}]
    })).unwrap()
    };
    state.finish_original(&query, Some(report("other")));
    let refused = checkpoint(&state, 54, "original-refused.svg");
    assert!(
        !refused.contains("Evidence.") && refused.contains("unavailable"),
        "{refused}"
    );
    assert!(refused.contains("r Retry"));
    let mut replying = state.clone();
    replying.handle_key(KeyCode::Char('i'));
    let unavailable = chapter_frame_at(&replying, 54);
    assert!(
        unavailable.contains("unavailable") && !unavailable.contains("r Retry"),
        "{unavailable}"
    );
    // A later turn may arrive between the failure and the explicit retry.
    {
        let mut late = state.clone();
        let mut advanced = rows.clone();
        advanced.sessions[0].chapter.last_turn = 3;
        advanced.sessions[0].latest_turn.turn = 3;
        advanced.sessions[0].latest_turn.exchange_id = "e_22635b11502532f4bbc60356".into();
        let refresh = late.summary_query("studio", &["shared".into()]).unwrap();
        assert!(late.apply_session_summaries(&refresh, Some(advanced)));
        assert_eq!(
            late.handle_key(KeyCode::Char('r')),
            Some(TuiAction::ReadOriginal(query.clone()))
        );
        late.clear_session_summaries();
        assert!(late.handle_key(KeyCode::Char('r')).is_none());
    }
    let Some(TuiAction::ReadOriginal(current)) = state.handle_key(KeyCode::Char('r')) else {
        panic!()
    };
    assert_eq!(query, current);
    assert!(state.handle_key(KeyCode::Char('r')).is_none());
    state.finish_original(&query, Some(report("e_22635b11502532f4bbc60355")));
    assert!(!checkpoint(&state, 54, "original-pending.svg").contains("Evidence."));
    // spec[verify summary.media.render]
    {
        let mut mixed = state.clone();
        let mut reply = report("e_22635b11502532f4bbc60355");
        let mut video = reply.attachments[0].clone();
        video.id = "1".repeat(64);
        video.kind = "video".into();
        video.label = "Demo clip".into();
        reply.attachments.insert(0, video);
        mixed.finish_original(&current, Some(reply));
        let clip = checkpoint(&mixed, 39, "original-video.svg");
        assert!(
            clip.contains("Demo clip") && clip.contains("s Save") && !clip.contains("m Preview"),
            "{clip}"
        );
        assert!(mixed.handle_key(KeyCode::Char('m')).is_none());
        let Some(TuiAction::ReadAttachment {
            request,
            save: true,
        }) = mixed.handle_key(KeyCode::Char('s'))
        else {
            panic!()
        };
        assert_eq!(request.attachment_id, "1".repeat(64));
        mixed.handle_key(KeyCode::Char(']'));
        mixed.finish_attachment(&request, vapor_tui::app::original::Preview::Missing);
        let image = checkpoint(&mixed, 39, "original-video-next.svg");
        assert!(
            image.contains("First alternative") && image.contains("m Preview"),
            "{image}"
        );
        assert!(matches!(
            mixed.handle_key(KeyCode::Char('m')),
            Some(TuiAction::ReadAttachment { save: false, .. })
        ));
    }
    state.finish_original(&current, Some(report("e_22635b11502532f4bbc60355")));
    let top = checkpoint(&state, 54, "original-open.svg");
    assert!(
        top.contains("Evidence.")
            && top.contains("x Collapse")
            && top.contains("First alternative")
            && top.contains("i Reply"),
        "{top}"
    );
    // spec[verify ui.focus.prompt]
    {
        let mut wide = state.clone();
        wide.update_tasks(vec![
            wide.selected_task().unwrap().clone(),
            host_session("studio-b"),
            host_session("studio-c"),
        ]);
        wide.set_terminal_width(118);
        let expanded = checkpoint(&wide, 118, "keys-original.svg");
        assert!(
            expanded.contains("Evidence.") && expanded.contains("Tab reply"),
            "{expanded}"
        );
        assert!(matches!(
            wide.handle_key(KeyCode::Tab),
            Some(TuiAction::SessionInput(_))
        ));
        wide.paste_reply("Which alternative?");
        assert!(wide.handle_key(KeyCode::Esc).is_none());
        assert!(wide.handle_key(KeyCode::Down).is_none());
        let moved = checkpoint(&wide, 118, "keys-below.svg");
        assert_eq!(wide.selected_task().unwrap().title, "studio-c", "{moved}");
        assert!(
            !moved.contains("Which alternative?") && !moved.contains("Evidence."),
            "{moved}"
        );
        wide.handle_key(KeyCode::Up);
        wide.handle_key(KeyCode::Tab);
        let restored = checkpoint(&wide, 118, "keys-restored.svg");
        assert!(
            restored.contains("Which alternative?") && !restored.contains("x Original"),
            "{restored}"
        );
    }
    // spec[verify files.preview.panel]
    {
        use vapor_proto::panel::{App, Panel};
        use vapor_tui::app::panel::{Answer, Request, files};
        let mut pin = state.clone();
        let mut focused = state.clone();
        let tick = pin_reading_tab(&mut focused, App::Notes, "Notes");
        reading_reply(&mut focused, tick, "/v1/notes/list", |_| {
            Some(serde_json::json!({"notes":[]}))
        });
        focused.handle_key(KeyCode::Char('v'));
        let panel = checkpoint(&focused, 54, "original-panel-controls.svg");
        assert!(
            panel.contains("Preview")
                && panel.contains("Save copy")
                && panel.contains("Pin file")
                && !panel.contains("m Preview")
                && !panel.contains("s Save")
                && !panel.contains("f Pin file"),
            "{panel}"
        );
        assert!(matches!(
            activate_label(&mut focused, &panel, "Preview"),
            Some(TuiAction::ReadAttachment { save: false, .. })
        ));
        let now = Instant::now();
        let read = pin.panel_request(now, true).unwrap();
        let Request::Read(subject) = &*read else {
            panic!()
        };
        pin.finish_panel(
            &read,
            Some(Answer::Panel(Panel {
                subject: subject.clone(),
                revision: 5,
                focus: None,
                tabs: vec![],
            })),
        );
        let before = checkpoint(&pin, 54, "original-file.svg");
        assert!(before.contains("Pin file"), "{before}");
        let mut typing = pin.clone();
        assert!(matches!(
            typing.handle_key(KeyCode::Char('i')),
            Some(TuiAction::SessionInput(_))
        ));
        click_label(&mut typing, &before, "m Preview");
        for c in "xms[]f".chars() {
            assert_eq!(typing.handle_key(KeyCode::Char(c)), None);
        }
        let draft = checkpoint(&typing, 30, "original-typing.svg");
        assert!(
            draft.contains("xms[]f")
                && draft.contains("First alternative")
                && !draft.contains("x Collapse")
                && !draft.contains("m View")
                && !draft.contains("s Save")
                && !draft.contains("Pin file"),
            "{draft}"
        );
        typing.set_terminal_width(128);
        let wide = checkpoint(&typing, 128, "original-typing-wide.svg");
        assert!(
            wide.contains("xms[]f")
                && wide.contains("Evidence.")
                && !wide.contains("x Collapse")
                && !wide.contains("m Preview")
                && !wide.contains("s Save")
                && !wide.contains("Pin file"),
            "{wide}"
        );
        assert!(typing.panel_request(now, true).is_none());
        typing.handle_key(KeyCode::Esc);
        // A key queued behind Escape must wait for the attachment to reappear.
        assert_eq!(typing.handle_key(KeyCode::Char('s')), None);
        let back = checkpoint(&typing, 128, "original-buttons-back.svg");
        assert!(
            back.contains("x Collapse")
                && back.contains("m Preview")
                && back.contains("s Save")
                && back.contains("Pin file"),
            "{back}"
        );
        assert!(matches!(
            activate_label(&mut typing, &back, "m Preview"),
            Some(TuiAction::ReadAttachment { save: false, .. })
        ));
        assert!(pin.panel_request(now, true).is_none());
        click_label(&mut pin, &before, "Pin file");
        let pending = pin.panel_request(now, true).unwrap();
        let Request::Set(edit) = &*pending else {
            panic!()
        };
        assert_eq!(edit.tabs[0].app, App::Files);
        assert_eq!(
            edit.tabs[0].target.as_deref(),
            Some("f_0123456789abcdefghjkmnpqrs")
        );
        let mut updated = edit.clone();
        updated.revision += 1;
        pin.finish_panel(&pending, Some(Answer::Panel(updated)));
        let fetch = pin.panel_request(now, true).unwrap();
        assert!(matches!(
            &*fetch,
            Request::Files(files::Request::Read {
                action: files::Action::Preview,
                ..
            })
        ));
        pin.finish_panel(&fetch, None);
        let missing = checkpoint(&pin, 54, "original-file-unavailable.svg");
        assert!(
            missing.contains("File unavailable")
                && !missing.contains("Opening Files")
                && missing.contains("First alternative"),
            "{missing}"
        );
        click_label(&mut pin, &missing, "refresh");
        let retry = pin.panel_request(now, true).unwrap();
        let Some(id) = edit.tabs[0].target.clone() else {
            panic!()
        };
        assert!(
            matches!(&*retry,Request::Files(files::Request::Read{id:selected,action:files::Action::Preview}) if *selected==id)
        );
        pin.finish_panel(
            &retry,
            Some(Answer::Files(files::Answer::File {
                id,
                name: "design.md".into(),
                bytes: 12,
                text: Some("Final image.".into()),
                png: None,
                can_open: false,
            })),
        );
        let ok = checkpoint(&pin, 54, "original-file-back.svg");
        assert!(
            ok.contains("design.md") && ok.contains("Final image.") && !ok.contains("unavailable"),
            "{ok}"
        );
    }
    use base64::Engine;
    use vapor_proto::chapters::AttachmentReport;
    use vapor_tui::app::original::preview_png;
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let Some(TuiAction::ReadAttachment {
        request,
        save: false,
    }) = state.handle_key(KeyCode::Char('m'))
    else {
        panic!()
    };
    let pixels = vapor_tui::graphics::render_pool_sparkline_pixmap(
        144,
        60,
        &[2500, 4800, 3100, 7400, 8900, 6000],
    )
    .unwrap()
    .encode_png()
    .unwrap();
    let mut media: AttachmentReport = serde_json::from_value(serde_json::json!({
        "state":"ready","host_id":"studio","task_id":"shared","session_id":"wrapper",
        "trail_session_id":"codex:22635b11502532f4bbc60355","turn":2,
        "exchange_id":"e_22635b11502532f4bbc60355",
        "source_revision":"0".repeat(64),"id":"f".repeat(64),
        "kind":"image","media_type":"image/png",
        "base64":base64::engine::general_purpose::STANDARD.encode(&pixels)
    }))
    .unwrap();
    assert!(preview_png(&request, &media).is_none());
    media.source_revision = request.expected_revision.clone();
    let mut web = media.clone();
    web.media_type = "image/webp".into();
    assert!(preview_png(&request, &web).is_none());
    web.base64 = "UklGRhwAAABXRUJQVlA4TA8AAAAvAQAAAAcQ/Y/+ByKi/wEA".into();
    let mut still = state.clone();
    still.finish_attachment(&request, preview_png(&request, &web).unwrap());
    still.set_terminal_width(39);
    let still_view = checkpoint(&still, 39, "original-webp.svg");
    assert!(
        still_view.contains("First alternative") && still_view.contains("s Save"),
        "{still_view}"
    );
    let payload =
        ui::render_kitty_overlay(&still, ratatui::layout::Rect::new(0, 0, 39, 22)).unwrap();
    assert!(payload.contains("a=T,f=100") && !payload.contains(&web.base64));
    let preview = preview_png(&request, &media).unwrap();
    state.finish_attachment(&request, preview);
    state.set_terminal_width(39);
    let kitty = checkpoint(&state, 39, "original-kitty.svg");
    assert!(
        kitty.contains("First alternative") && kitty.contains("s Save"),
        "{kitty}"
    );
    let bounds = ratatui::layout::Rect::new(0, 0, 39, 22);
    assert!(
        ui::render_kitty_overlay(&state, bounds)
            .unwrap()
            .contains("a=T,f=100")
    );
    state.graphics_mode = GraphicsMode::UnicodeTruecolor;
    let fallback = checkpoint(&state, 39, "original-fallback.svg");
    assert!(
        fallback.contains("s Save copy") && fallback.contains('▀'),
        "{fallback}"
    );
    assert!(ui::render_kitty_overlay(&state, bounds).is_none());
    state.set_terminal_width(54);
    state.handle_key(KeyCode::End);
    let bottom = checkpoint(&state, 54, "original-end.svg");
    assert!(bottom.contains("Last alternative."), "{bottom}");
    state.set_terminal_width(100);
    let wide = checkpoint(&state, 100, "original-resized.svg");
    assert!(wide.contains("Last alternative."), "{wide}");
    let mut newer = rows;
    newer.sessions[0].chapter.last_turn = 3;
    newer.sessions[0].latest_turn.turn = 3;
    newer.sessions[0].latest_turn.exchange_id = "e_22635b11502532f4bbc60356".into();
    newer.sessions[0].latest_turn.summary = "Third alternative added.".into();
    let refreshed = state.summary_query("studio", &["shared".into()]).unwrap();
    let mut interrupted = newer.clone();
    interrupted.sessions[0].latest_turn.summary = vapor_proto::chapters::INTERRUPTED_TURN.into();
    assert!(state.apply_session_summaries(&refreshed, Some(interrupted)));
    let current = checkpoint(&state, 100, "original-newer.svg");
    assert!(
        current.contains("Last alternative.") && current.contains("New turn"),
        "{current}"
    );
    click_label(&mut state, &current, "Collapse");
    let status = checkpoint(&state, 100, "original-interrupted.svg");
    assert!(
        status.matches("Turn interrupted.").count() == 2
            && !status.contains("x Original")
            && !status.contains("Evidence.")
            && status.contains("i Reply"),
        "{status}"
    );
    assert!(state.handle_key(KeyCode::Char('x')).is_none());
    let mut oversized = newer.clone();
    oversized.sessions[0].chapter.last_turn = 4;
    oversized.sessions[0].latest_turn.turn = 4;
    oversized.sessions[0].latest_turn.exchange_id = "e_22635b11502532f4bbc60357".into();
    oversized.sessions[0].latest_turn.summary = vapor_proto::chapters::OVERSIZED_TURN.into();
    assert!(state.apply_session_summaries(&refreshed, Some(oversized)));
    let status = checkpoint(&state, 100, "original-oversized.svg");
    assert!(
        status.matches("Turn exceeds the size limit.").count() == 2
            && !status.contains("x Original")
            && status.contains("i Reply"),
        "{status}"
    );
    assert!(state.handle_key(KeyCode::Char('x')).is_none());
    newer.sessions[0].chapter.last_turn = 5;
    newer.sessions[0].latest_turn.turn = 5;
    newer.sessions[0].latest_turn.exchange_id = "e_22635b11502532f4bbc60358".into();
    assert!(state.apply_session_summaries(&refreshed, Some(newer)));
    let closed = checkpoint(&state, 100, "original-closed.svg");
    assert!(
        closed.contains("Third alternative added.")
            && closed.contains("x Original")
            && !closed.contains("Evidence."),
        "{closed}"
    );
    let Some(TuiAction::ReadOriginal(last)) = state.handle_key(KeyCode::Char('x')) else {
        panic!()
    };
    state.clear_session_summaries();
    state.finish_original(&last, Some(report("e_22635b11502532f4bbc60355")));
    let withdrawn = checkpoint(&state, 100, "original-withdrawn.svg");
    assert!(
        !withdrawn.contains("Evidence.") && !withdrawn.contains("Original"),
        "{withdrawn}"
    );
}

// spec[verify field.panel.above-title] spec[verify field.panel.height]
// spec[verify app.panel.discovery] spec[verify field.agent.visibility+2]
#[test]
fn launch_pinned_panel_follows_its_owner_and_recovers_from_stale_edits() {
    use vapor_proto::panel::{App, Panel, Tab};
    use vapor_tui::app::panel::{Answer, Request};
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    panel.tabs.push(Tab {
        id: "score".into(),
        title: "New take".into(),
        app: App::Music,
        pinned: true,
        target: Some("idea".into()),
    });
    state.finish_panel(&read, Some(Answer::Panel(panel.clone())));
    let forum = state.panel_request(now, true).unwrap();
    assert!(matches!(&*forum, Request::Forum { .. }));
    state.finish_panel(&forum,Some(Answer::Forum(vapor_proto::ViewNode::SectionList{
        sections:vec![serde_json::from_value(serde_json::json!({"id":"threads","title":"Threads","items":[{"id":"proof","title":"Design review"}]})).unwrap()]
    })));
    state.enable_session_input(true);
    let initial = checkpoint(&state, 54, "panel-initial.svg");
    assert!(
        initial.contains("Design review")
            && initial.find("Forum").unwrap() < initial.find("studio").unwrap(),
        "{initial}"
    );
    click_label(&mut state, &initial, "Design review");
    let thread = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &thread,
        Some(Answer::Forum(vapor_proto::ViewNode::ThreadView {
            start: None,
            next: None,
            thread_id: "proof".into(),
            title: "Design review".into(),
            status: "open".into(),
            posts: vec![vapor_proto::ThreadPostNode {
                id: "reply".into(),
                author: "Agent".into(),
                body: "**Ready** for review.".into(),
                created_at_secs: 1,
                badge: None,
            }],
        })),
    );
    let opened = checkpoint(&state, 54, "panel-thread.svg");
    assert!(opened.contains("Ready for review."), "{opened}");
    state.handle_key(KeyCode::Char('='));
    let taller = checkpoint(&state, 54, "panel-height.svg");
    assert!(
        taller.find("studio").unwrap() > opened.find("studio").unwrap(),
        "{taller}"
    );
    assert!(taller.contains("i Reply to session"), "{taller}");
    assert!(matches!(
        state.handle_key(KeyCode::Char('i')),
        Some(TuiAction::SessionInput(_))
    ));
    state.paste_reply("Review the design.");
    // A newly requested agent tab cannot switch the page under an editor.
    let refresh = state
        .panel_request(now + Duration::from_secs(6), true)
        .unwrap();
    assert!(matches!(&*refresh, Request::Read(_)));
    panel.focus = Some("score".into());
    panel.revision = 1;
    state.finish_panel(&refresh, Some(Answer::Panel(panel.clone())));
    let draft = checkpoint(&state, 54, "panel-reply.svg");
    assert!(
        draft.contains("Review the design.") && draft.contains("Design review"),
        "{draft}"
    );
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('v'));
    state.set_terminal_width(134);
    let wide = checkpoint(&state, 134, "panel-reflow.svg");
    assert!(
        wide.contains("Ready for review.") && wide.contains("Session detail"),
        "{wide}"
    );
    click_label(&mut state, &wide, "Collapse");
    let folded = checkpoint(&state, 134, "panel-collapse.svg");
    assert!(
        folded.contains("Expand")
            && folded.contains("New take")
            && !folded.contains("Ready for review."),
        "{folded}"
    );
    click_label(&mut state, &folded, "+ Apps");
    let apps = checkpoint(&state, 134, "panel-apps.svg");
    for name in [
        "Forum", "Browser", "Music", "Links", "Notes", "Files", "agent", "Docs",
    ] {
        assert!(apps.contains(name), "{name} missing from {apps}");
    }
    click_label(&mut state, &apps, "Links");
    let save = state.panel_request(now, true).unwrap();
    let Request::Set(next) = &*save else { panic!() };
    assert_eq!(next.revision, 1);
    assert_eq!(next.tabs.last().unwrap().app, App::Links);
    state.finish_panel(&save, None);
    let stale = checkpoint(&state, 134, "panel-stale.svg");
    assert!(stale.contains("refresh"), "{stale}");
    state.handle_key(KeyCode::Char('r'));
    let retry = state.panel_request(now, true).unwrap();
    panel.revision = 2;
    panel.tabs.swap(0, 1);
    panel.tabs[0].title = "Studio".into();
    state.finish_panel(&retry, Some(Answer::Panel(panel)));
    let reconciled = checkpoint(&state, 134, "panel-revised.svg");
    assert!(
        reconciled.contains("Studio") && !reconciled.contains("Links"),
        "{reconciled}"
    );
    let mut replacement = host_session("other");
    replacement.title = "Unrelated".into();
    state.update_tasks(vec![replacement]);
    let changed = checkpoint(&state, 134, "panel-replaced.svg");
    assert!(
        !changed.contains("Studio") && !changed.contains("Ready for review."),
        "{changed}"
    );
}

// spec[verify mission.reader.composer]
#[test]
fn launch_mission_question_keeps_the_target_and_never_wakes_a_pass() {
    use vapor_proto::missions::MissionStatus;
    use vapor_tui::app::mission_chat::Delivery;
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Char('5'));
    state.missions.push(serde_json::from_value(serde_json::json!({
        "id":"guides","host":"studio","revision":7,"status":"paused",
        "brief":{"title":"Care for the guides","instructions":"Check onboarding.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":0,"goals":[],"pending_wake":false
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    let ready = checkpoint(&state, 62, "mission-chat.svg");
    assert!(
        ready.contains("schedule") && ready.contains("fuel"),
        "{ready}"
    );
    click_label(&mut state, &ready, "Ask about");
    state.paste_reply("What would a Friday schedule change?");
    let draft = checkpoint(&state, 62, "mission-chat-draft.svg");
    assert!(
        draft.contains("Friday") && draft.contains("Enter"),
        "{draft}"
    );
    state.missions[0].revision += 1;
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    let stale = checkpoint(&state, 62, "mission-chat-stale.svg");
    assert!(
        stale.contains("changed") && stale.contains("Friday"),
        "{stale}"
    );
    state.handle_key(KeyCode::Esc);
    state.missions[0].status = MissionStatus::Ended;
    state.missions[0].active_run_id = Some("historic".into());
    state.handle_key(KeyCode::Char('i'));
    let ended = checkpoint(&state, 62, "mission-chat-ended.svg");
    assert!(ended.contains("read only"), "{ended}");
    let Some(TuiAction::MissionChat(request)) = state.handle_key(KeyCode::Enter) else {
        panic!()
    };
    assert_eq!(
        (request.host.as_str(), request.id.as_str(), request.revision),
        ("studio", "guides", 8)
    );
    assert!(request.prompt.contains("Friday"));
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.finish_mission_chat(&request, Delivery::Unknown);
    let uncertain = checkpoint(&state, 62, "mission-chat-unknown.svg");
    assert!(uncertain.contains("Check Sessions"), "{uncertain}");
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::Esc);
    let mut second = state.missions[0].clone();
    second.host = "laptop".into();
    second.brief.title = "Review the index".into();
    state.missions.push(second);
    for key in [
        KeyCode::Esc,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Char('i'),
    ] {
        state.handle_key(key);
    }
    state.paste_reply("Where is the index?");
    let separate = checkpoint(&state, 62, "mission-chat-other.svg");
    assert!(
        separate.contains("Where is the index?") && !separate.contains("Friday"),
        "{separate}"
    );
    for key in [KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Enter] {
        state.handle_key(key);
    }
    state.handle_key(KeyCode::Char('i'));
    let resumed = checkpoint(&state, 62, "mission-chat-resume.svg");
    assert!(
        resumed.contains("Check Sessions")
            && resumed.contains("Friday")
            && !resumed.contains("index?"),
        "{resumed}"
    );
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_modified_key(KeyCode::Char('z'), crossterm::event::KeyModifiers::CONTROL);
    state.paste_reply("What was completed?");
    let Some(TuiAction::MissionChat(fresh)) = state.handle_key(KeyCode::Enter) else {
        panic!()
    };
    let mut started = host_session("studio");
    started.id = "dedicated".into();
    started.title = "Guides question".into();
    state.finish_mission_chat(&fresh, Delivery::Opened(Box::new(started)));
    let chat = checkpoint(&state, 62, "mission-chat-opened.svg");
    assert!(
        chat.contains("Guides question") && chat.contains("i Reply to session"),
        "{chat}"
    );
    assert_eq!(state.selected_task().unwrap().id, "dedicated");
    assert_eq!(state.missions[0].status, MissionStatus::Ended);
}

fn returned_mission_chat() -> (TuiState, TaskRecord) {
    use vapor_tui::app::mission_chat::Delivery;
    let mut state = compact_sessions(vec![]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Char('5'));
    state.missions.push(serde_json::from_value(serde_json::json!({
        "id":"guides","host":"studio","revision":7,"status":"paused",
        "brief":{"title":"Care for the guides","instructions":"Check onboarding.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":0,"goals":[],"pending_wake":false
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Char('i'));
    state.paste_reply("What would a Friday schedule cost?");
    let Some(TuiAction::MissionChat(request)) = state.handle_key(KeyCode::Enter) else {
        panic!("Expected a Mission question");
    };
    let mut launched = host_session("studio");
    launched.id = "discussion".into();
    launched.title = "Friday fuel".into();
    launched.prompt = format!(
        "Generated Mission scope.\n\nMy question\n{}",
        request.prompt
    );
    launched.state = vapor_proto::TaskState::Launching;
    launched.session_id = None;
    state.finish_mission_chat(&request, Delivery::Opened(Box::new(launched.clone())));
    let mut live = launched;
    live.state = vapor_proto::TaskState::Working;
    live.session_id = Some(vapor_proto::SessionId("discussion-wrapper".into()));
    bind_summary(&mut live);
    state.update_tasks(vec![live.clone()]);
    state.handle_key(KeyCode::Char('5'));
    (state, live)
}

// spec[verify mission.reader.composer] spec[verify ui.focus.prompt]
#[test]
fn continue_mission_chat_reopens_the_verified_reply_editor_without_sending() {
    use vapor_tui::app::reply::InputRequest;
    let (mut state, mut chat) = returned_mission_chat();
    let mission = state.missions[0].clone();
    let controls = checkpoint(&state, 54, "mission-chat-continue.svg");
    assert!(
        controls.contains("Continue chat") && controls.contains("New chat"),
        "{controls}"
    );
    let check = |action| {
        let Some(TuiAction::SessionInput(request)) = action else {
            panic!("Expected a local input check")
        };
        let InputRequest::Read(subject) = &*request else {
            panic!("Continuing must not send anything")
        };
        assert_eq!(subject.host_id, "studio");
        assert_eq!(subject.task_id, "discussion");
        assert_eq!(subject.session_id, "discussion-wrapper");
    };
    check(activate_label(&mut state, &controls, "Continue chat"));
    state.paste_reply("What about Tuesday?");
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('5'));
    chat.headline = "Reading files".into();
    state.update_tasks(vec![chat.clone()]);
    state.set_terminal_width(30);
    check(state.handle_key(KeyCode::Char('c')));
    let continued = checkpoint(&state, 30, "mission-chat-same.svg");
    assert!(
        continued.contains("What would a Friday") && !continued.contains("Generated Mission"),
        "{continued}"
    );
    assert!(
        continued.contains("Friday fuel") && continued.contains("What about Tuesday?"),
        "{continued}"
    );
    assert_eq!(state.missions[0], mission);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('5'));
    chat.state = vapor_proto::TaskState::Exited;
    state.update_tasks(vec![chat]);
    assert_eq!(state.handle_key(KeyCode::Char('c')), None);
    let ended = checkpoint(&state, 30, "mission-chat-closed.svg");
    assert!(
        !ended.contains("Continue") && ended.contains("i Ask"),
        "{ended}"
    );
    assert_eq!(state.missions[0], mission);
}

#[test]
fn returning_to_chat_requires_the_same_mission_access_and_live_wrapper() {
    for change in [
        "host",
        "revision",
        "mission",
        "wrapper",
        "native",
        "authorization",
        "duplicate",
        "pass",
    ] {
        let (mut state, mut task) = returned_mission_chat();
        let original = task.clone();
        match change {
            "host" => state.missions[0].host = "laptop".into(),
            "mission" => state.missions[0].id = "another".into(),
            "revision" => state.missions[0].revision += 1,
            "wrapper" => task.session_id = Some(vapor_proto::SessionId("replacement".into())),
            "native" => {
                task.facets.remove(vapor_proto::NATIVE_SESSION_FACET);
            }
            "authorization" => {
                state.enable_session_input(false);
                state.enable_session_input(true);
            }
            "duplicate" => state.update_tasks(vec![task.clone(), task.clone()]),
            _ => {
                task.facets.insert(
                    "vapor.mission".into(),
                    serde_json::json!({"mission_id":"guides"}),
                );
            }
        }
        state.update_tasks(vec![task]);
        state.update_tasks(vec![original]);
        assert_eq!(state.handle_key(KeyCode::Char('c')), None, "{change}");
        assert_eq!(
            state.workspace,
            vapor_app_core::WorkspaceTab::Missions,
            "{change}"
        );
        state.handle_key(KeyCode::Char('i'));
        let draft = session_frame(&state);
        assert!(!draft.contains("Friday schedule"), "{change}: {draft}");
    }
}

#[test]
fn losing_access_before_the_chat_receipt_prevents_a_late_link_or_duplicate_send() {
    use vapor_tui::app::mission_chat::Delivery;
    let (mut state, mut task) = returned_mission_chat();
    let frame = checkpoint(&state, 30, "mission-chat-choice.svg");
    click_label(&mut state, &frame, "New chat");
    state.paste_reply("Discuss the next pass.");
    let Some(TuiAction::MissionChat(request)) = state.handle_key(KeyCode::Enter) else {
        panic!("No request")
    };
    state.enable_session_input(false);
    state.enable_session_input(true);
    task.id = "late".into();
    state.update_tasks(vec![task.clone()]);
    state.finish_mission_chat(&request, Delivery::Opened(Box::new(task)));
    assert_eq!(state.workspace, vapor_app_core::WorkspaceTab::Missions);
    assert!(session_frame(&state).contains("delivery unknown"));
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.handle_key(KeyCode::Char('c')), None);
    assert_eq!(state.workspace, vapor_app_core::WorkspaceTab::Missions);
}

#[test]
fn a_withdrawn_session_prompt_is_not_restored_from_the_mission_request() {
    let (mut state, mut task) = returned_mission_chat();
    task.prompt = "Replacement text.".into();
    state.update_tasks(vec![task]);
    state.handle_key(KeyCode::Char('c'));
    let frame = session_frame(&state);
    assert!(
        frame.contains("Replacement text.") && !frame.contains("Friday schedule"),
        "{frame}"
    );
}

#[test]
fn launch_files_panel_uses_host_ids_and_requires_explicit_open() {
    use vapor_proto::panel::{App, Panel, Tab};
    use vapor_tui::app::panel::{
        Answer, Request,
        files::{self, Action},
    };
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let query = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*query else {
        panic!()
    };
    let id = format!("f_{}", "0".repeat(26));
    state.finish_panel(
        &query,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 1,
            focus: None,
            tabs: vec![Tab {
                id: "docs".into(),
                title: "Guides".into(),
                app: App::Files,
                pinned: true,
                target: Some(id.clone()),
            }],
        })),
    );
    let read = state.panel_request(now, true).unwrap();
    assert!(
        matches!(&*read,Request::Files(files::Request::Read{id:asked,action:Action::Preview}) if *asked==id)
    );
    let display = |id: String| {
        Some(Answer::Files(files::Answer::File {
            id,
            name: "plan.md".into(),
            bytes: 42,
            text: Some("**Second** review.\n\nNext step.".into()),
            png: None,
            can_open: true,
        }))
    };
    state.finish_panel(&read, display(id.clone()));
    let page = checkpoint(&state, 54, "file-preview.svg");
    assert!(
        page.contains("Second review.")
            && page.contains("Open copy")
            && page.contains("Save copy")
            && !page.contains("s Save copy")
            && !page.contains("o Open copy"),
        "{page}"
    );
    assert!(state.panel_request(now, true).is_none());
    // Space and the pointer use the same focus transition. A stale click
    // from the previous frame cannot trigger a copy after collapse.
    state.handle_key(KeyCode::Char('v'));
    state.handle_key(KeyCode::Char(' '));
    click_label(&mut state, &page, "Open copy");
    assert!(state.panel_request(now, true).is_none());
    let collapsed = session_frame(&state);
    assert!(
        collapsed.contains("Expand") && collapsed.contains("v Tabs"),
        "{collapsed}"
    );
    state.handle_key(KeyCode::Char('s'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('v'));
    let expanded = session_frame(&state);
    assert!(
        expanded.contains("o Open copy")
            && expanded.contains("s Save copy")
            && expanded.contains("Esc back"),
        "{expanded}"
    );
    for _ in 0..5 {
        state.handle_key(KeyCode::Char('-'));
    }
    let short = chapter_frame_at(&state, 30);
    assert!(short.contains("Second review."), "{short}");
    state.handle_key(KeyCode::End);
    let end = chapter_frame_at(&state, 30);
    assert!(end.contains("Next step."), "{end}");
    state.handle_key(KeyCode::Home);
    for _ in 0..2 {
        state.handle_key(KeyCode::Char('='));
    }
    assert!(session_frame(&state).contains("Open copy"));
    click_label(&mut state, &page, "Open copy");
    let open = state.panel_request(now, true).unwrap();
    assert!(
        matches!(&*open,Request::Files(files::Request::Read{id:asked,action:Action::Open}) if *asked==id)
    );
    state.finish_panel(
        &open,
        Some(Answer::Files(files::Answer::Copied {
            id: id.clone(),
            notice: "Opened ./vapor-guide.txt".into(),
        })),
    );
    assert!(checkpoint(&state, 54, "file-copy.svg").contains("Opened ./vapor-guide.txt"));
    state.handle_key(KeyCode::Esc);
    let list = state.panel_request(now, true).unwrap();
    assert!(matches!(
        &*list,
        Request::Files(files::Request::List { after: None })
    ));
    state.finish_panel(
        &list,
        Some(Answer::Files(files::Answer::List {
            rows: vec![(id, "plan.md".into())],
            next: None,
        })),
    );
    let names = checkpoint(&state, 54, "file-index.svg");
    assert!(names.contains("plan.md") && !names.contains("Second review."));
    click_label(&mut state, &names, "plan.md");
    let recheck = state.panel_request(now, true).unwrap();
    state.finish_panel(&recheck, display("another".into()));
    let lost = checkpoint(&state, 54, "file-gone.svg");
    assert!(
        lost.contains("File unavailable") && !lost.contains("Second review."),
        "{lost}"
    );
}

fn reading_panel(app: vapor_proto::panel::App) -> (TuiState, Instant) {
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Enter);
    let now = pin_reading_tab(&mut state, app, &format!("{app:?}"));
    state.handle_key(KeyCode::Char('v'));
    (state, now)
}

fn pin_reading_tab(state: &mut TuiState, app: vapor_proto::panel::App, title: &str) -> Instant {
    use vapor_proto::panel::{Panel, Tab};
    use vapor_tui::app::panel::{Answer, Request};
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let tab = Tab {
        id: "reading".into(),
        title: title.into(),
        app,
        pinned: true,
        target: None,
    };
    state.finish_panel(
        &read,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 1,
            tabs: vec![tab],
            focus: None,
        })),
    );
    now
}

fn reading_reply(
    state: &mut TuiState,
    now: Instant,
    expected: &str,
    reply: impl FnOnce(&serde_json::Value) -> Option<serde_json::Value>,
) -> serde_json::Value {
    scoped_reply(state, now, expected, Some("shared"), reply)
}

fn scoped_reply(
    state: &mut TuiState,
    now: Instant,
    expected: &str,
    session: Option<&str>,
    reply: impl FnOnce(&serde_json::Value) -> Option<serde_json::Value>,
) -> serde_json::Value {
    use vapor_tui::app::panel::{Answer, Request};
    let query = state.panel_request(now, true).expect("reader request");
    let Request::Reader(q) = &*query else {
        panic!("unexpected panel operation")
    };
    let (path, bytes) = q.post().unwrap();
    assert_eq!(path, expected);
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    if let Some(id) = session {
        assert_eq!(body["subject"]["host_id"], "studio");
        assert_eq!(body["subject"]["kind"], "session");
        assert_eq!(body["subject"]["id"], id);
    } else {
        assert_eq!(body["host_id"], "studio");
        assert!(body.get("subject").is_none());
    }
    let answer = reply(&body)
        .and_then(|value| q.answer(&serde_json::to_vec(&value).unwrap()))
        .map(Answer::Reader);
    state.finish_panel(&query, answer);
    body
}

// spec[verify writing.meeting.recovery]
#[test]
fn recover_a_meeting_from_a_removed_session_without_rebinding_it() {
    use serde_json::json;
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request};
    let (mut state, now) = reading_panel(App::Notes);
    let session = |state: &mut TuiState| {
        reading_reply(state, now, "/v1/notes/list", |_| Some(json!({"notes":[]})));
    };
    session(&mut state);
    let current = checkpoint(&state, 39, "notes-session.svg");
    assert!(current.contains("a All notes"), "{current}");
    click_label(&mut state, &current, "All notes");
    let meeting = json!({
        "id":"ce430a09-7ca8-44cf-ab14-576afed7ca80", "title":"Site walk", "source":"menu",
        "subject":{"host_id":"studio","kind":"session","id":"removed"}, "created_at":1790000000
    });
    let library = |state: &mut TuiState| {
        scoped_reply(state, now, "/v1/notes/library", None, |q| {
            assert_eq!(q["offset"], 0);
            Some(json!({"notes":[meeting]}))
        });
    };
    library(&mut state);
    let list = checkpoint(&state, 39, "notes-library.svg");
    assert!(
        list.contains("All notes")
            && list.contains("studio")
            && list.contains("Site walk")
            && !list.contains("Add transcript"),
        "{list}"
    );
    let mut library_keys = state.clone();
    library_keys.handle_key(KeyCode::F(1));
    let keys = session_frame(&library_keys);
    assert!(
        keys.contains("Shared panel") && !keys.contains("p pin") && !keys.contains("F2 rename"),
        "{keys}"
    );
    state.handle_key(KeyCode::Char('n'));
    click_label(&mut state, &list, "Site walk");
    let mut saved = meeting.clone();
    saved["transcript"] = json!("Reroute the footpath.");
    let read = |state: &mut TuiState| {
        scoped_reply(state, now, "/v1/notes/read", Some("removed"), |q| {
            assert_eq!(q["id"], saved["id"]);
            Some(saved.clone())
        });
    };
    read(&mut state);
    let page = checkpoint(&state, 54, "notes-recovered.svg");
    assert!(
        page.contains("All notes")
            && page.contains("Reroute the footpath.")
            && page.contains("Reply to session"),
        "{page}"
    );
    state.handle_key(KeyCode::Char('p'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('r'));
    read(&mut state);
    let mut moved = state.clone();
    moved.handle_key(KeyCode::Char('r'));
    let pending = moved.panel_request(now, true).unwrap();
    let Request::Reader(q) = &*pending else {
        panic!()
    };
    let mut next = host_session("studio");
    next.id = "another".into();
    moved.update_tasks(vec![next]);
    moved.finish_panel(
        &pending,
        q.answer(&serde_json::to_vec(&saved).unwrap())
            .map(Answer::Reader),
    );
    let replaced = checkpoint(&moved, 134, "notes-changed.svg");
    assert!(
        !replaced.contains("Site walk")
            && !replaced.contains("footpath")
            && !replaced.contains("All notes"),
        "{replaced}"
    );
    state.handle_key(KeyCode::Esc);
    library(&mut state);
    state.handle_key(KeyCode::Char('r'));
    let mut wrong = meeting.clone();
    wrong["subject"]["host_id"] = json!("away");
    scoped_reply(&mut state, now, "/v1/notes/library", None, |_| {
        Some(json!({"notes":[meeting,wrong]}))
    });
    let refused = checkpoint(&state, 54, "notes-library-refused.svg");
    assert!(
        !refused.contains("Site walk") && refused.contains("Unavailable"),
        "{refused}"
    );
    state.handle_key(KeyCode::Esc);
    session(&mut state);
    let returned = checkpoint(&state, 39, "notes-returned.svg");
    assert!(
        returned.contains("Add transcript") && !returned.contains("Site walk"),
        "{returned}"
    );
}

#[test]
fn note_library_preserves_the_library_page_and_rejects_a_different_source() {
    use serde_json::json;
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Notes);
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('a'));
    let note = |i| {
        json!({
            "id": format!("ce430a09-7ca8-44cf-ab14-{i:012x}"),
            "title":format!("Workshop {i}"), "source":"menu", "created_at":1790000000,
            "subject":{"host_id":"studio","kind":"session","id":"former"}
        })
    };
    scoped_reply(&mut state, now, "/v1/notes/library", None, |_| {
        Some(json!({"notes":(0..100).map(note).collect::<Vec<_>>()}))
    });
    state.handle_key(KeyCode::End);
    state.handle_key(KeyCode::PageDown);
    let last = |state: &mut TuiState| {
        scoped_reply(state, now, "/v1/notes/library", None, |q| {
            assert_eq!(q["offset"], 100);
            Some(json!({"notes":[note(100)]}))
        });
    };
    last(&mut state);
    state.handle_key(KeyCode::Enter);
    scoped_reply(&mut state, now, "/v1/notes/read", Some("former"), |_| {
        let mut wrong = note(100);
        wrong["subject"]["id"] = json!("shared");
        wrong["transcript"] = json!("Different session.");
        Some(wrong)
    });
    let screen = session_frame(&state);
    assert!(screen.contains("Unavailable") && !screen.contains("Different session."));
    state.handle_key(KeyCode::Esc);
    last(&mut state);
    state.handle_key(KeyCode::PageUp);
    scoped_reply(&mut state, now, "/v1/notes/library", None, |q| {
        assert_eq!(q["offset"], 0);
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('n'));
    state.paste_reading("New workshop");
    state.handle_key(KeyCode::Enter);
    state.paste_reading("New session only.");
    state.handle_modified_key(KeyCode::Char('s'), crossterm::event::KeyModifiers::CONTROL);
    reading_reply(&mut state, now, "/v1/notes/save", |_| None);
}

// spec[verify app.notes.save]
#[test]
fn meeting_receipt_requires_the_same_transcript_identity_and_timing() {
    use crossterm::event::KeyModifiers;
    use serde_json::json;
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::Request;
    let (mut state, now) = reading_panel(App::Notes);
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('n'));
    state.paste_reading("Private review");
    state.handle_key(KeyCode::Enter);
    state.paste_reading("Synthetic transcript.");
    let compact = chapter_frame_at(&state, 30);
    assert!(
        compact.contains("Synthetic transcript.") && compact.contains("Ctrl-S save"),
        "{compact}"
    );
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let request = state.panel_request(now, true).unwrap();
    let Request::Reader(save) = &*request else {
        panic!()
    };
    let mut receipt: serde_json::Value = serde_json::from_slice(&save.post().unwrap().1).unwrap();
    receipt["created_at"] = json!(1710000000);
    let accepts =
        |value: &serde_json::Value| save.answer(&serde_json::to_vec(value).unwrap()).is_some();
    assert!(accepts(&receipt));
    for (key, wrong) in [
        ("duration_secs", json!(12)),
        ("started_at", json!(1709999988)),
        ("created_at", json!(253402300800_u64)),
        ("created_at", json!(null)),
        (
            "subject",
            json!({"host_id":"studio","kind":"session","id":"other"}),
        ),
        ("id", json!("ce430a09-7ca8-44cf-ab14-576afed7ca8f")),
        ("source", json!("ios")),
        ("title", json!("Another meeting")),
        ("transcript", json!("Another transcript.")),
    ] {
        let mut changed = receipt.clone();
        changed[key] = wrong;
        assert!(!accepts(&changed), "accepted changed {key}");
    }
}

#[test]
fn meeting_canonical_json_fits_a_full_mebibyte_of_escaped_transcript() {
    use crossterm::event::KeyModifiers;
    use serde_json::json;
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Notes);
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('n'));
    state.paste_reading(&"📋".repeat(128));
    state.handle_key(KeyCode::Enter);
    let text = "\"\n".repeat(512 * 1024);
    state.paste_reading(&text);
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let sent = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
    assert_eq!(sent["transcript"].as_str().map(str::len), Some(text.len()));
    assert!(sent["transcript"] == text);
}

// spec[verify app.notes.save] spec[verify app.notes.open]
#[test]
fn a_meeting_save_retries_one_note_without_touching_the_prompt() {
    use crossterm::event::KeyModifiers;
    use serde_json::json;
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request};
    let (mut state, now) = reading_panel(App::Notes);
    state.draft = "Keep this prompt".into();
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    let empty = checkpoint(&state, 54, "notes-empty.svg");
    assert!(
        empty.contains("n Add transcript")
            && empty.contains("No notes")
            && empty.contains("New prompt")
            && !empty.contains("n New prompt")
            && !empty.contains("/ search"),
        "{empty}"
    );
    click_label(&mut state, &empty, "Add transcript");
    for c in "Design review".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    state.paste_reading(&"z".repeat(1024 * 1024 + 1));
    let oversized = checkpoint(&state, 54, "notes-limit.svg");
    assert!(oversized.contains("Over 1 MiB"), "{oversized}");
    let text = format!(
        "Opening discussion.\n{}Final decision.",
        "Second topic for today.\n".repeat(4500)
    );
    state.paste_reading(&text);
    state.handle_key(KeyCode::Esc);
    // A queued key before the confirmation is visible must not lose the transcript.
    state.handle_modified_key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let confirm = checkpoint(&state, 39, "notes-protect.svg");
    assert!(
        confirm.contains("Discard draft") && confirm.contains("Esc keep"),
        "{confirm}"
    );
    let mut discarded = state.clone();
    discarded.handle_modified_key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    reading_reply(&mut discarded, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    assert_eq!(discarded.draft, "Keep this prompt");
    click_label(&mut state, &confirm, "Esc keep");
    let shown = checkpoint(&state, 54, "notes-compose.svg");
    assert!(
        shown.contains("Design review")
            && shown.contains("Ctrl-S save")
            && !shown.contains("New prompt")
            && !shown.contains("i Reply")
            && !shown.contains("p pin"),
        "{shown}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let sent = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
    assert_eq!(sent["title"], "Design review");
    assert_eq!(sent["transcript"], text);
    assert_eq!(sent["source"], "terminal");
    assert_eq!(sent["id"].as_str().unwrap().len(), 36);
    let lost = checkpoint(&state, 54, "notes-retry.svg");
    assert!(
        lost.contains("Save unconfirmed")
            && lost.contains("Ctrl-S retry")
            && !lost.contains("Tab field")
            && !lost.contains("Ctrl-S save"),
        "{lost}"
    );
    state.handle_key(KeyCode::Tab);
    state.paste_reading("Do not replace content.");
    state.handle_key(KeyCode::Esc);
    let confirm = checkpoint(&state, 39, "notes-unconfirmed.svg");
    assert_eq!(confirm.matches("Save unconfirmed").count(), 1);
    assert!(
        confirm.contains("Discard draft") && confirm.contains("Esc keep"),
        "{confirm}"
    );
    state.handle_key(KeyCode::Esc);
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let mut saved = sent.clone();
    saved["created_at"] = json!(1790000000);
    let repeated = reading_reply(&mut state, now, "/v1/notes/save", |_| Some(saved.clone()));
    assert_eq!(sent, repeated);
    let update = state.panel_request(now, true).unwrap();
    let Request::Set(panel) = &*update else {
        panic!("no pin")
    };
    let mut panel = panel.clone();
    assert!(panel.tabs[0].pinned);
    assert_eq!(panel.tabs[0].target.as_deref(), saved["id"].as_str());
    assert_eq!(panel.tabs[0].title, "Notes");
    panel.revision += 1;
    state.finish_panel(&update, Some(Answer::Panel(panel)));
    reading_reply(&mut state, now, "/v1/notes/read", |q| {
        assert_eq!(q["id"], sent["id"]);
        Some(saved.clone())
    });
    let opened = checkpoint(&state, 54, "notes-open.svg");
    assert!(
        opened.contains("Opening discussion.") && opened.contains("Reply to session"),
        "{opened}"
    );
    state.handle_key(KeyCode::End);
    state.set_terminal_width(134);
    let long = checkpoint(&state, 134, "notes-end.svg");
    assert!(long.contains("Final decision."), "{long}");
    assert_eq!(state.draft, "Keep this prompt");
    state.handle_key(KeyCode::Char('r'));
    let mut wrong = saved;
    wrong["subject"]["id"] = json!("other");
    reading_reply(&mut state, now, "/v1/notes/read", |_| Some(wrong));
    let unavailable = checkpoint(&state, 134, "notes-refused.svg");
    assert!(
        !unavailable.contains("Final decision.") && unavailable.contains("Unavailable"),
        "{unavailable}"
    );
    assert_eq!(state.draft, "Keep this prompt");
}

// spec[verify library.capture.prompt-links+2]
#[test]
fn writing_a_personal_note_never_converts_a_transcript_or_a_draft() {
    use crossterm::event::KeyModifiers;
    use serde_json::json;
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Notes);
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('v'));
    let unfocused = checkpoint(&state, 30, "personal-note-pinned.svg");
    assert!(
        unfocused.contains("Meeting   Note")
            && !unfocused.contains("w Note")
            && !unfocused.contains("n Meeting"),
        "{unfocused}"
    );
    state.handle_key(KeyCode::Char('v'));
    let empty = checkpoint(&state, 30, "personal-note-list.svg");
    assert!(
        empty.contains("w Note") && empty.contains("n Meeting"),
        "{empty}"
    );
    click_label(&mut state, &empty, "w Note");
    for c in "Book".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::F(2));
    state.handle_key(KeyCode::F(3));
    assert!(state.note_capture(now).is_none());
    state.paste_reading("https://example.org/book");
    let draft = checkpoint(&state, 54, "personal-note-draft.svg");
    assert!(
        draft.contains("Personal note")
            && draft.contains("Only you")
            && !draft.contains("F2")
            && !draft.contains("F3"),
        "{draft}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let sent = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
    assert_eq!(sent["body"], "https://example.org/book");
    assert!(sent.get("transcript").is_none());
    let retry = checkpoint(&state, 54, "personal-note-retry.svg");
    assert!(retry.contains("Ctrl-S retry"), "{retry}");
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let repeated = reading_reply(&mut state, now, "/v1/notes/save", |q| {
        let mut saved = q.clone();
        saved["created_at"] = json!(1790000000);
        saved["personal"] = json!(true);
        saved["transcript"] = saved.as_object_mut().unwrap().remove("body").unwrap();
        Some(saved)
    });
    assert_eq!(repeated, sent);
    assert!(matches!(
        state.panel_request(now, true).as_deref(),
        Some(vapor_tui::app::panel::Request::Set(_))
    ));
}

// The host saves eligible links only after a submitted receipt. This
// journey covers the local person's control over eligible writing.
#[test]
fn link_saving_requires_a_visible_choice_and_rereads_after_a_lost_receipt() {
    use serde_json::json;
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Links);
    let list = json!({"hits":[],"mode":"lexical"});
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(list.clone()));
    state.set_terminal_width(30);
    let actions = checkpoint(&state, 30, "links-auto-list.svg");
    click_label(&mut state, &actions, "Auto-save");
    let policy = |enabled: bool, revision: u64| json!({"host_id":"studio","enabled":enabled,"revision":revision,"scope":if enabled {"writing"} else {"off"}});
    let read = |s: &mut TuiState, enabled: bool, revision: u64| {
        scoped_reply(s, now, "/v1/links/status", None, |q| {
            assert_eq!(q, &json!({"host_id":"studio","scope":"writing"}));
            Some(policy(enabled, revision))
        });
    };
    read(&mut state, false, 0);
    state.handle_key(KeyCode::Enter);
    assert!(
        state.panel_request(now, true).is_none(),
        "a stale key cannot opt in"
    );
    let off = checkpoint(&state, 30, "links-auto-off.svg");
    assert!(
        off.contains("Auto-save off")
            && off.contains("This host · no transcripts")
            && off.contains("Prompts, replies, your notes")
            && off.contains("Turn on"),
        "{off}"
    );
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(list.clone()));
    state.handle_key(KeyCode::Char('a'));
    read(&mut state, false, 4);
    let off = checkpoint(&state, 30, "links-auto-confirm.svg");
    click_label(&mut state, &off, "Turn on");
    scoped_reply(&mut state, now, "/v1/links/on", None, |q| {
        assert_eq!(
            q,
            &json!({"host_id":"studio","scope":"writing","revision":4})
        );
        None
    });
    let uncertain = checkpoint(&state, 30, "links-auto-unknown.svg");
    assert!(
        uncertain.contains("Unconfirmed") && uncertain.contains("r check"),
        "{uncertain}"
    );
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &uncertain, "r check");
    read(&mut state, true, 5);
    let on = checkpoint(&state, 54, "links-auto-on.svg");
    assert!(
        on.contains("Auto-save on") && on.contains("Turn off"),
        "{on}"
    );
    state.handle_key(KeyCode::Enter);
    scoped_reply(&mut state, now, "/v1/links/off", None, |q| {
        assert_eq!(
            q,
            &json!({"host_id":"studio","scope":"writing","revision":5})
        );
        Some(policy(false, 6))
    });
    let saved = checkpoint(&state, 54, "links-auto-disabled.svg");
    assert!(
        saved.contains("Auto-save off") && saved.contains("Esc list"),
        "{saved}"
    );
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(list));
}

#[test]
fn automatic_saving_rejects_uncorrelated_or_incomplete_receipts() {
    use serde_json::json;
    use vapor_proto::panel::App;
    for wrong in [
        json!({"enabled":true}),
        json!({"host_id":"elsewhere","enabled":true,"revision":3}),
        json!({"host_id":"studio","enabled":true,"revision":4}),
        json!({"host_id":"studio","enabled":false,"revision":3}),
    ] {
        let (mut state, now) = reading_panel(App::Links);
        reading_reply(&mut state, now, "/v1/links/list", |_| {
            Some(json!({"hits":[],"mode":"lexical"}))
        });
        state.handle_key(KeyCode::Char('a'));
        scoped_reply(&mut state, now, "/v1/links/status", None, |_| {
            Some(json!({"host_id":"studio","enabled":false,"revision":2,"scope":"off"}))
        });
        let screen = session_frame(&state);
        assert!(screen.contains("Turn on"), "{screen}");
        state.handle_key(KeyCode::Enter);
        scoped_reply(&mut state, now, "/v1/links/on", None, |_| Some(wrong));
        assert!(session_frame(&state).contains("Unconfirmed"));
        state.handle_key(KeyCode::Char('r'));
        scoped_reply(&mut state, now, "/v1/links/status", None, |_| {
            Some(json!({"host_id":"wrong","enabled":true,"revision":3}))
        });
        assert!(!session_frame(&state).contains("Turn off"));
    }
}

fn queued_link(state: &mut TuiState) -> std::sync::Arc<vapor_tui::app::reply::InputRequest> {
    use vapor_proto::session_input::{Availability, Phase, Receipt, Target};
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    state.handle_key(KeyCode::Char('v'));
    let Some(TuiAction::SessionInput(read)) = state.handle_key(KeyCode::Char('i')) else {
        panic!("session reply")
    };
    let InputRequest::Read(subject) = &*read else {
        panic!()
    };
    state.finish_session_input(
        &read,
        Some(InputResponse::Offer(Availability {
            steer_turn: None,
            prompt_revision: 12,
            target: Target {
                subject: subject.clone(),
                instance: "a".repeat(32),
                generation: "b".repeat(32),
            },
            idle: false,
        })),
    );
    state.paste_reply("Read https://example.org/cove");
    let Some(TuiAction::SessionInput(send)) = state.handle_key(KeyCode::Enter) else {
        panic!("queue link")
    };
    let InputRequest::Send(sent) = &*send else {
        panic!()
    };
    state.finish_session_input(
        &send,
        Some(InputResponse::Receipt(Receipt {
            phase: Phase::Queued,
            request_id: sent.request_id.clone(),
        })),
    );
    let Some(TuiAction::SessionInput(status)) = state.handle_key(KeyCode::Enter) else {
        panic!("check delivery")
    };
    assert!(matches!(&*status, InputRequest::Status(key) if key.request_id == sent.request_id));
    status
}

fn confirm_link(
    state: &mut TuiState,
    status: &std::sync::Arc<vapor_tui::app::reply::InputRequest>,
) {
    use vapor_proto::session_input::{Phase, Receipt};
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    let InputRequest::Status(key) = &**status else {
        panic!()
    };
    state.finish_session_input(
        status,
        Some(InputResponse::Receipt(Receipt {
            phase: Phase::Submitted,
            request_id: key.request_id.clone(),
        })),
    );
}

fn links(titles: &[&str]) -> serde_json::Value {
    use serde_json::json;
    let hits = titles.iter().map(|title| {
        json!({"item":{"id":title,"title":title,"url":format!("https://example.org/{title}")}})
    }).collect::<Vec<_>>();
    json!({"mode":"lexical","hits":hits})
}

// spec[verify library.capture.prompt-links+2]
#[test]
fn cancelling_or_refusing_a_pasted_link_preserves_the_draft_without_refreshing_links() {
    use crossterm::event::KeyModifiers;
    use vapor_proto::{
        panel::App,
        session_input::{Phase, Receipt},
    };
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    for cancelled in [true, false] {
        let (mut state, now) = reading_panel(App::Links);
        reading_reply(&mut state, now, "/v1/links/list", |_| {
            Some(links(&["Beach"]))
        });
        let status = queued_link(&mut state);
        let InputRequest::Status(key) = &*status else {
            panic!()
        };
        let receipt = |phase| {
            Some(InputResponse::Receipt(Receipt {
                request_id: key.request_id.clone(),
                phase,
            }))
        };
        if cancelled {
            state.finish_session_input(&status, receipt(Phase::Queued));
            let queued = checkpoint(&state, 54, "links-cancel-queued.svg");
            assert!(
                queued.contains("Ctrl+X") && queued.contains("Beach"),
                "{queued}"
            );
            let Some(TuiAction::SessionInput(cancel)) =
                state.handle_modified_key(KeyCode::Char('x'), KeyModifiers::CONTROL)
            else {
                panic!()
            };
            assert!(matches!(&*cancel,InputRequest::Cancel(k) if k==key));
            state.finish_session_input(&cancel, receipt(Phase::Cancelled));
        } else {
            state.finish_session_input(&status, receipt(Phase::Refused));
        }
        confirm_link(&mut state, &status);
        assert!(state.panel_request(now, true).is_none());
        let (name, notice) = if cancelled {
            ("links-cancelled.svg", "Cancelled")
        } else {
            ("links-refused.svg", "Not sent")
        };
        let kept = checkpoint(&state, 54, name);
        assert!(
            kept.contains(notice)
                && kept.contains("https://example.org/cove")
                && kept.contains("Beach")
                && kept.contains("Auto-save")
                && !kept.contains("a Auto-save")
                && !kept.contains("/ Find")
                && !kept.contains("v Tabs")
                && !kept.contains("Cove"),
            "{kept}"
        );
        let Some(TuiAction::SessionInput(check)) = state.handle_key(KeyCode::Enter) else {
            panic!()
        };
        assert!(matches!(&*check,InputRequest::Read(subject) if subject==&key.subject));
    }
}

// spec[verify library.capture.prompt-links+2]
#[test]
fn submitted_reply_refreshes_only_the_matching_links_list_once() {
    use vapor_proto::panel::App;
    use vapor_proto::session_input::{Phase, Receipt};
    use vapor_tui::app::{
        panel::{Answer, Request},
        reply::InputResponse,
    };
    let (mut state, now) = reading_panel(App::Links);
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(links(&["Map", "Beach"]))
    });
    let status = queued_link(&mut state);
    let before = checkpoint(&state, 54, "links-reply-pending.svg");
    assert!(
        before.contains("Map") && !before.contains("Cove"),
        "{before}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.finish_session_input(
        &status,
        Some(InputResponse::Receipt(Receipt {
            phase: Phase::Submitted,
            request_id: "z".repeat(32),
        })),
    );
    assert!(state.panel_request(now, true).is_none());
    let Some(TuiAction::SessionInput(status)) = state.handle_key(KeyCode::Enter) else {
        panic!()
    };
    confirm_link(&mut state, &status);
    let update = state
        .panel_request(now, true)
        .expect("refresh visible Links");
    let Request::Reader(query) = &*update else {
        panic!()
    };
    assert_eq!(query.post().unwrap().0, "/v1/links/list");
    state.handle_key(KeyCode::Char('v'));
    state.handle_key(KeyCode::Down);
    let rows = links(&["Cove", "Map", "Beach"]);
    state.finish_panel(
        &update,
        query
            .answer(&serde_json::to_vec(&rows).unwrap())
            .map(Answer::Reader),
    );
    confirm_link(&mut state, &status);
    assert!(state.panel_request(now, true).is_none());
    let after = checkpoint(&state, 54, "links-reply-updated.svg");
    assert!(after.contains("Cove") && after.contains("Beach"), "{after}");
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "Beach");
        None
    });
}

#[test]
fn submitted_reply_handles_first_save_and_a_removed_selection() {
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Links);
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(links(&[])));
    let status = queued_link(&mut state);
    confirm_link(&mut state, &status);
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(links(&["Cove"]))
    });
    let first = checkpoint(&state, 42, "links-reply-first.svg");
    assert!(first.contains("Cove"), "{first}");
    state.handle_key(KeyCode::Char('v'));
    state.handle_key(KeyCode::Char('m'));
    for c in "water".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/search", |q| {
        assert_eq!(q["semantic"], true);
        Some(links(&["Cove"]))
    });
    let status = queued_link(&mut state);
    confirm_link(&mut state, &status);
    let reload = |q: &serde_json::Value| {
        assert_eq!(q["semantic"], false);
        assert_eq!(q["filter"]["q"], "water");
        Some(links(&["Beach"]))
    };
    reading_reply(&mut state, now, "/v1/links/search", reload);
    state.handle_key(KeyCode::Char('v'));
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    let changed = checkpoint(&state, 42, "links-reply-removed.svg");
    assert!(
        changed.contains("r refresh") && !changed.contains("Cove"),
        "{changed}"
    );
    state.handle_key(KeyCode::Char('r'));
    reading_reply(&mut state, now, "/v1/links/search", reload);
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "Beach");
        None
    });
}

#[test]
fn submitted_reply_for_a_parked_draft_does_not_touch_another_host() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request};
    let mut state = compact_sessions(vec![host_session("studio"), host_session("west")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Enter);
    let now = pin_reading_tab(&mut state, App::Links, "Links");
    state.handle_key(KeyCode::Char('v'));
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(links(&["Map"])));
    let status = queued_link(&mut state);
    state.handle_key(KeyCode::Esc);
    state.set_terminal_width(118);
    checkpoint(&state, 118, "links-reply-host.svg");
    state.handle_key(KeyCode::Right);
    assert_eq!(state.selected_task().unwrap().title, "west");
    let now = pin_reading_tab(&mut state, App::Links, "Links");
    let load = state.panel_request(now, true).unwrap();
    let Request::Reader(q) = &*load else { panic!() };
    let rows = serde_json::to_vec(&links(&["Beach"])).unwrap();
    state.finish_panel(&load, q.answer(&rows).map(Answer::Reader));
    confirm_link(&mut state, &status);
    assert!(state.panel_request(now, true).is_none());
}

#[test]
fn submitted_reply_preserves_a_busy_list_and_search_draft() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::Request;
    let (mut state, now) = reading_panel(App::Links);
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(links(&["Map"])));
    state.handle_key(KeyCode::Char('f'));
    let status = queued_link(&mut state);
    confirm_link(&mut state, &status);
    let check_filter = |q: &serde_json::Value| assert_eq!(q["filter"]["format"], "pdf");
    reading_reply(&mut state, now, "/v1/links/list", |q| {
        check_filter(q);
        Some(links(&["Map"]))
    });
    let update = state
        .panel_request(now, true)
        .expect("read after pending list");
    let Request::Reader(query) = &*update else {
        panic!()
    };
    let (path, bytes) = query.post().unwrap();
    assert_eq!(path, "/v1/links/list");
    check_filter(&serde_json::from_slice(&bytes).unwrap());
    state.handle_key(KeyCode::Char('v'));
    for key in "/waves".chars() {
        state.handle_key(KeyCode::Char(key));
    }
    state.finish_panel(&update, None);
    let draft = checkpoint(&state, 54, "links-reply-search.svg");
    assert!(
        draft.contains("waves") && draft.contains("Enter search"),
        "{draft}"
    );
    state.handle_key(KeyCode::Esc);
    assert!(session_frame(&state).contains("Map"));
    for key in "/waves".chars() {
        state.handle_key(KeyCode::Char(key));
    }
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/search", |q| {
        check_filter(q);
        assert_eq!(q["filter"]["q"], "waves");
        Some(links(&[]))
    });
}

// spec[verify library.reader.search]
#[test]
fn filtered_links_open_the_matching_pdf_page_and_keep_search_context() {
    use serde_json::json;
    use vapor_proto::panel::App;
    let (mut state, now) = reading_panel(App::Links);
    let mut item = json!({"id":"6","title":"Field guide","url":"https://example.org/guide.pdf",
        "format":"pdf","kept":true,"summary":"Read the field guide.","markdown":"","revision":1});
    let result = json!({"hits":[{"item":item,"page":2,"headings":["Map"],"excerpt":"Seashore map."}],"mode":"lexical"});
    reading_reply(&mut state, now, "/v1/links/list", |_| Some(result.clone()));
    let list = checkpoint(&state, 54, "links-list.svg");
    assert!(
        list.contains("Field guide") && list.contains("Choose"),
        "{list}"
    );
    state.handle_key(KeyCode::Char('f'));
    reading_reply(&mut state, now, "/v1/links/list", |q| {
        assert_eq!(q["filter"]["format"], "pdf");
        Some(result.clone())
    });
    state.handle_key(KeyCode::Char('k'));
    reading_reply(&mut state, now, "/v1/links/list", |q| {
        assert_eq!(q["filter"]["kept"], true);
        Some(result.clone())
    });
    state.handle_key(KeyCode::Char('m'));
    for c in "quiet cove".chars() {
        state.handle_key(KeyCode::Char(c));
    }
    state.handle_key(KeyCode::Enter);
    let search = reading_reply(&mut state, now, "/v1/links/search", |q| {
        assert_eq!(q["filter"]["q"], "quiet cove");
        assert_eq!(q["semantic"], true);
        let mut sem = result.clone();
        sem["mode"] = json!("semantic");
        Some(sem)
    });
    let hits = checkpoint(&state, 54, "links-results.svg");
    assert!(
        hits.contains("Meaning · quiet cove") && hits.contains("Seashore map."),
        "{hits}"
    );
    click_label(&mut state, &hits, "Field guide");
    item["markdown"] = json!("Start here.\u{c}**Second** page.\nA cove.\u{c}End of guide.");
    // An unpinned result must retry its exact matching page, not reset to the library.
    reading_reply(&mut state, now, "/v1/links/read", |_| None);
    state.handle_key(KeyCode::Char('r'));
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "6");
        Some(item.clone())
    });
    let page = checkpoint(&state, 54, "links-page.svg");
    assert!(
        page.contains("p2/3") && page.contains("Second page.") && !page.contains("Start here"),
        "{page}"
    );
    state.handle_key(KeyCode::Char('>'));
    reading_reply(&mut state, now, "/v1/links/read", |_| Some(item));
    let end = checkpoint(&state, 54, "links-next.svg");
    assert!(
        end.contains("p3/3") && end.contains("End of guide."),
        "{end}"
    );
    click_label(&mut state, &end, "Esc list");
    let back = reading_reply(&mut state, now, "/v1/links/search", |_| Some(result));
    assert_eq!(search, back);
    let fallback = checkpoint(&state, 54, "links-fallback.svg");
    assert!(
        fallback.contains("Text · quiet cove")
            && fallback.contains("f pdf")
            && fallback.contains("k kept"),
        "{fallback}"
    );
    state.handle_key(KeyCode::Char('c'));
    reading_reply(&mut state, now, "/v1/links/choices", |_| {
        Some(json!({"urls":["https://example.org/design","https://example.org/review"]}))
    });
    state.handle_key(KeyCode::Down);
    state.handle_key(KeyCode::Enter);
    // A queued Enter cannot save a selection before its URL is painted.
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    assert!(session_frame(&state).contains("Save this link?"));
    assert!(!chapter_frame_at(&state, 20).contains("Enter save"));
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    let review = checkpoint(&state, 54, "links-choice.svg");
    assert!(
        review.contains("Save this link?") && review.contains("example.org/review"),
        "{review}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/save", |q| {
        assert_eq!(q["url"], "https://example.org/review");
        Some(
            json!({"id":"7","title":"Review","kept":true,"url":q["url"],"format":"article","summary":"","markdown":"**Review** the draft."}),
        )
    });
    let saved = checkpoint(&state, 54, "links-saved.svg");
    assert!(
        saved.contains("Review the draft.") && !saved.contains("example.org/design"),
        "{saved}"
    );
}

fn open_suggestion(edit: bool) -> (TuiState, Instant, serde_json::Value) {
    use serde_json::json;
    let (mut state, now) = reading_panel(vapor_proto::panel::App::Links);
    let mut draft = json!({"id":"d".repeat(32),"revision":4,"url":"https://example.org/map",
        "title":"Coast guide","summary":"Excerpt · Check the tide.","format":"article","markdown":"**Check** [the tide](https://example.org/tide).","kept":false});
    if edit {
        draft["proposal_for"] = json!("b".repeat(32));
        draft["proposal_revision"] = json!(8);
        draft["summary"] = json!("Check the tide before leaving.");
    }
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(json!({"hits":[{"item":draft}]}))
    });
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], draft["id"]);
        Some(draft.clone())
    });
    (state, now, draft)
}

fn kept_version(draft: &serde_json::Value, revision: u64) -> serde_json::Value {
    let mut saved = draft.clone();
    if draft["proposal_for"].is_string() {
        saved["id"] = draft["proposal_for"].clone();
    }
    let obj = saved.as_object_mut().unwrap();
    obj.remove("proposal_for");
    obj.remove("proposal_revision");
    saved["kept"] = true.into();
    saved["revision"] = revision.into();
    saved
}

fn refresh_links(state: &mut TuiState, now: Instant, target: Option<String>) {
    use vapor_proto::panel::{App, Panel, Tab};
    use vapor_tui::app::panel::{Answer, Request};
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    state.finish_panel(
        &read,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 2,
            tabs: vec![Tab {
                id: "reading".into(),
                title: "Links".into(),
                app: App::Links,
                pinned: true,
                target,
            }],
            focus: None,
        })),
    );
}

#[test]
fn pinned_links_follow_the_saved_original_or_clear_the_discarded_proposal() {
    use vapor_tui::app::panel::Request;
    for accept in [true, false] {
        let (mut state, now, draft) = open_suggestion(true);
        let now = now + Duration::from_secs(6);
        refresh_links(&mut state, now, Some(draft["id"].as_str().unwrap().into()));
        reading_reply(&mut state, now, "/v1/links/read", |_| Some(draft.clone()));
        let saved = kept_version(&draft, 9);
        if accept {
            state.handle_key(KeyCode::Char('k'));
            reading_reply(&mut state, now, "/v1/links/read", |_| {
                Some(kept_version(&draft, 8))
            });
            for key in [KeyCode::Char('o'), KeyCode::Char('k')] {
                state.handle_key(key);
            }
            assert!(session_frame(&state).contains("Enter Apply edit"));
            state.handle_key(KeyCode::Enter);
            reading_reply(&mut state, now, "/v1/links/keep", |_| Some(saved.clone()));
        } else {
            state.handle_key(KeyCode::Char('d'));
            assert!(session_frame(&state).contains("Enter Reject"));
            state.handle_key(KeyCode::Enter);
            reading_reply(&mut state, now, "/v1/links/forget", |_| {
                Some(serde_json::json!({"removed":true}))
            });
        }
        let update = state.panel_request(now, true).unwrap();
        let Request::Set(panel) = &*update else {
            panic!()
        };
        assert_eq!(panel.revision, 2);
        assert_eq!(
            panel.tabs[0].target.as_deref(),
            if accept { saved["id"].as_str() } else { None }
        );
        assert_eq!(panel.tabs[0].title, "Links");
        assert!(panel.tabs[0].pinned);
    }
}

#[test]
fn links_recheck_both_revisions_during_review_and_clear_a_withdrawn_original() {
    let (mut state, now, draft) = open_suggestion(true);
    state.handle_key(KeyCode::Char('k'));
    reading_reply(&mut state, now, "/v1/links/read", |_| {
        Some(kept_version(&draft, 8))
    });
    state.handle_key(KeyCode::Char('o'));
    for (step, saved) in [Some(8), Some(9), None].into_iter().enumerate() {
        let now = now + Duration::from_secs((step as u64 + 1) * 6);
        refresh_links(&mut state, now, None);
        reading_reply(&mut state, now, "/v1/links/read", |q| {
            assert_eq!(q["id"], draft["id"]);
            Some(draft.clone())
        });
        reading_reply(&mut state, now, "/v1/links/read", |q| {
            assert_eq!(q["id"], draft["proposal_for"]);
            saved.map(|r| kept_version(&draft, r))
        });
        let view = session_frame(&state);
        assert_eq!(view.contains("k Apply"), saved == Some(8), "{view}");
        if saved.is_none() {
            assert!(
                !view.contains("Coast guide") && view.contains("r refresh"),
                "{view}"
            );
        }
    }
}

#[test]
fn links_invalid_proposals_never_offer_to_remove_the_saved_version() {
    for mutation in ["proposal_for", "proposal_revision", "revision", "url"] {
        let (mut state, now, mut draft) = open_suggestion(true);
        state.handle_key(KeyCode::Char('r'));
        draft[mutation] = match mutation {
            "proposal_for" => draft["id"].clone(),
            "proposal_revision" => serde_json::Value::Null,
            "url" => "https://account@example.org/map".into(),
            _ => 0.into(),
        };
        reading_reply(&mut state, now, "/v1/links/read", |_| Some(draft));
        let view = session_frame(&state);
        assert!(
            !view.contains("d Reject") && view.contains("Unavailable"),
            "{view}"
        );
        state.handle_key(KeyCode::Char('d'));
        state.handle_key(KeyCode::Enter);
        assert!(state.panel_request(now, true).is_none());
    }
}

#[test]
fn links_resize_or_reopen_requires_a_visible_current_confirmation() {
    let (mut state, now, _) = open_suggestion(false);
    for _ in 0..7 {
        state.handle_key(KeyCode::Char('-'));
    }
    assert!(session_frame(&state).contains("Coast guide"));
    state.handle_key(KeyCode::Char('k'));
    assert!(session_frame(&state).contains("Enter Save link"));
    assert!(!chapter_frame_at(&state, 20).contains("Enter Save link"));
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    assert!(session_frame(&state).contains("Enter Save link"));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('d'));
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    assert!(session_frame(&state).contains("Enter Reject"));
}

#[test]
fn links_hidden_confirmation_can_never_consume_enter() {
    let (mut state, now, _) = open_suggestion(false);
    state.handle_key(KeyCode::Char('d'));
    let review = checkpoint(&state, 54, "links-discard.svg");
    assert!(review.contains("Remove this suggestion?"), "{review}");
    click_label(&mut state, &review, "⌃ Collapse");
    let closed = checkpoint(&state, 54, "links-collapse.svg");
    assert!(
        closed.contains("Expand") && !closed.contains("Enter Reject"),
        "{closed}"
    );
    click_label(&mut state, &closed, "⌄ Expand");
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    assert!(!session_frame(&state).contains("Enter Reject"));
}

// spec[verify library.reader.summary]
#[test]
fn review_agent_links_and_apply_only_the_version_on_screen() {
    let (mut state, now, draft) = open_suggestion(false);
    let open = checkpoint(&state, 54, "links-offer.svg");
    assert!(
        open.contains("Excerpt · Check") && !open.contains("✦ Excerpt"),
        "{open}"
    );
    assert!(
        open.contains("Unsaved") && open.contains("k Keep") && open.contains("d Reject"),
        "{open}"
    );
    click_label(&mut state, &open, "k Keep");
    let confirm = checkpoint(&state, 39, "links-keep.svg");
    assert!(
        confirm.contains("Enter Save link") && confirm.contains("Esc Cancel"),
        "{confirm}"
    );
    state.handle_key(KeyCode::Esc);
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('k'));
    assert!(session_frame(&state).contains("Enter Save link"));
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/keep", |q| {
        assert_eq!(q["id"], draft["id"]);
        assert_eq!(q["revision"], 4);
        Some(kept_version(&draft, 5))
    });
    let saved = checkpoint(&state, 54, "links-kept.svg");
    assert!(
        saved.contains("Excerpt · Check") && !saved.contains("✦ Excerpt"),
        "{saved}"
    );
    assert!(
        saved.contains("Saved · Coast guide") && !saved.contains("k Keep"),
        "{saved}"
    );

    let (mut state, now, draft) = open_suggestion(true);
    state.handle_key(KeyCode::Char('k'));
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], draft["proposal_for"]);
        let mut original = kept_version(&draft, 8);
        original["markdown"] = "Old tide guide".into();
        original["summary"] = "".into();
        Some(original)
    });
    let original = checkpoint(&state, 54, "links-original.svg");
    assert!(
        original.contains("Saved version")
            && original.contains("o Proposal")
            && original.contains("Old tide guide")
            && !original.contains("k Apply"),
        "{original}"
    );
    click_label(&mut state, &original, "o Proposal");
    let proposed = checkpoint(&state, 54, "links-draft.svg");
    assert!(
        proposed.contains("Suggested edit")
            && proposed.contains("✦ Check the tide")
            && proposed.contains("**Check** [the tide](https://example.org/tide)")
            && proposed.contains("k Apply")
            && proposed.contains("o Saved"),
        "{proposed}"
    );
    state.handle_key(KeyCode::Char('k'));
    let apply = checkpoint(&state, 54, "links-apply.svg");
    assert!(
        apply.contains("Replace saved version?") && apply.contains("Enter Apply edit"),
        "{apply}"
    );
    click_label(&mut state, &apply, "Enter Apply edit");
    reading_reply(&mut state, now, "/v1/links/keep", |q| {
        assert_eq!(q["id"], draft["id"]);
        assert_eq!(q["revision"], 4);
        Some(kept_version(&draft, 9))
    });
    let updated = checkpoint(&state, 54, "links-updated.svg");
    assert!(
        updated.contains("Saved · Coast guide")
            && updated.contains("✦ Check the tide")
            && !updated.contains("k Apply"),
        "{updated}"
    );
}

#[test]
fn link_review_declines_stale_edits_and_never_retries_an_unconfirmed_write() {
    use serde_json::json;
    let (mut state, now, draft) = open_suggestion(true);
    state.handle_key(KeyCode::Char('k'));
    reading_reply(&mut state, now, "/v1/links/read", |_| {
        Some(kept_version(&draft, 9))
    });
    state.handle_key(KeyCode::Char('o'));
    let stale = checkpoint(&state, 39, "links-stale.svg");
    assert!(
        stale.contains("Stale edit") && !stale.contains("k Apply"),
        "{stale}"
    );
    state.handle_key(KeyCode::Char('k'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('d'));
    let reject = checkpoint(&state, 39, "links-reject.svg");
    assert!(
        reject.contains("Keep saved version") && reject.contains("Enter Reject"),
        "{reject}"
    );
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/forget", |q| {
        assert_eq!(q["id"], draft["id"]);
        assert_ne!(q["id"], draft["proposal_for"]);
        assert_eq!(q["revision"], 4);
        Some(json!({"removed":true}))
    });
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(json!({"hits":[{"item":kept_version(&draft,9)}]}))
    });
    let list = checkpoint(&state, 54, "links-rejected.svg");
    assert!(
        list.contains("Coast guide") && !list.contains("Suggested edit"),
        "{list}"
    );

    let (mut state, now, draft) = open_suggestion(false);
    state.handle_key(KeyCode::Char('k'));
    assert!(session_frame(&state).contains("Enter Save link"));
    state.handle_key(KeyCode::Enter);
    reading_reply(&mut state, now, "/v1/links/keep", |_| {
        let mut other = kept_version(&draft, 5);
        other["markdown"] = "Different receipt".into();
        Some(other)
    });
    let unknown = checkpoint(&state, 54, "links-unconfirmed.svg");
    assert!(
        unknown.contains("Unconfirmed") && !unknown.contains("Different receipt"),
        "{unknown}"
    );
    state.handle_key(KeyCode::Char('r'));
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], draft["id"]);
        Some(kept_version(&draft, 5))
    });
    let fetched = checkpoint(&state, 54, "links-confirmed.svg");
    assert!(
        fetched.contains("Coast guide") && !fetched.contains("Unsaved"),
        "{fetched}"
    );
}

#[test]
fn meeting_segments_append_only_to_the_active_note_and_never_to_a_prompt() {
    use crossterm::event::KeyModifiers;
    use serde_json::json;
    use vapor_proto::panel::App;
    use vapor_tui::SpeechEvent::{Error, Final, Preview, Recording};
    let (mut state, now) = reading_panel(App::Notes);
    state.draft = "An unrelated draft.".into();
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(KeyCode::Char('n'));
    state.paste_reading("Design review");
    let f2 = KeyCode::F(2);
    state.handle_key(f2);
    let (id, stop) = state.note_capture(now).unwrap();
    assert!(!stop);
    state.note_speech(&id, Error("Microphone unavailable".into()), now);
    let stopped = checkpoint(&state, 54, "meeting-unavailable.svg");
    assert!(
        stopped.contains("Incomplete") && stopped.contains("paste text"),
        "{stopped}"
    );
    state.handle_key(f2);
    state.note_speech(&id, Recording(String::new()), now);
    state.note_speech(&id, Preview("One option".into()), now);
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(state.panel_request(now, true).is_none());
    let listening = checkpoint(&state, 54, "meeting-start.svg");
    assert!(
        listening.contains("Recording")
            && listening.contains("One option")
            && listening.contains("F2 stop"),
        "{listening}"
    );
    let cap = now + Duration::from_secs(120);
    assert_eq!(state.note_capture(cap), Some((id.clone(), true)));
    state.note_speech(&id, Final("One option.".into()), cap);
    let paused = checkpoint(&state, 54, "meeting-cap.svg");
    assert!(
        paused.contains("Paused at 2:00") && paused.contains("F2 continue"),
        "{paused}"
    );
    assert!(state.note_capture(cap).is_none());
    state.handle_key(f2);
    state.note_speech(&id, Recording(String::new()), Instant::now());
    state.note_speech("wrong-note", Final("unrelated".into()), Instant::now());
    state.handle_key(f2);
    assert_eq!(state.note_capture(Instant::now()), Some((id.clone(), true)));
    state.note_speech(&id, Final("Another option.".into()), Instant::now());
    state.note_speech(&id, Final("Duplicate.".into()), Instant::now());
    let paused = checkpoint(&state, 54, "meeting-paused.svg");
    assert!(
        paused.contains("One option. Another option.") && paused.contains("Ctrl-S save"),
        "{paused}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let saved = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
    assert_eq!(saved["transcript"], "One option.\nAnother option.");
    assert!(saved["duration_secs"].as_u64().unwrap() >= 120);
    assert!(saved["started_at"].is_u64());
    assert_eq!(saved["id"], id);
    assert_eq!(state.draft, "An unrelated draft.");
}

#[test]
fn music_reads_a_local_take_and_only_opens_after_an_explicit_action() {
    use vapor_proto::panel::{App, Panel, Tab};
    use vapor_tui::app::panel::{
        Answer, Request, files,
        music::{Action, Track},
    };
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let project = format!("f_{}", "0".repeat(26));
    let audio = format!("f_{}", "1".repeat(26));
    let mut panel = Panel::initial(subject.clone());
    panel.tabs = vec![Tab {
        id: "take".into(),
        title: "Music".into(),
        app: App::Music,
        pinned: true,
        target: Some(format!("{project}:{audio}")),
    }];
    state.finish_panel(&read, Some(Answer::Panel(panel)));
    let finish = |state: &mut TuiState, action: Action, notice: Option<&str>, playable: bool| {
        let query = state.panel_request(now, true).unwrap();
        let Request::Files(files::Request::Music(q)) = &*query else {
            panic!()
        };
        assert_eq!(q.project, project);
        assert_eq!(q.audio, audio);
        assert_eq!(q.action, action);
        let track = Track {
            request: q.clone(),
            title: "Night Bus".into(),
            credits: "Model A · self-reported".into(),
            audio_bytes: playable.then_some(1048576),
            notice: notice.map(String::from),
        };
        state.finish_panel(&query, Some(Answer::Files(files::Answer::Music(track))));
    };
    finish(&mut state, Action::Preview, None, true);
    let ready = checkpoint(&state, 54, "music-ready.svg");
    for line in ["Night Bus", "Model A", "1.0 MiB", "Play", "Project", "WAV"] {
        assert!(ready.contains(line), "{ready}");
    }
    assert!(ready.contains("Play       Project   WAV"), "{ready}");
    for hint in ["Enter play", "s Project", "w WAV"] {
        assert!(!ready.contains(hint), "{ready}");
    }
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &ready, "Play");
    finish(
        &mut state,
        Action::Play,
        Some("Opened ./vapor-example.wav"),
        true,
    );
    let opened = checkpoint(&state, 54, "music-play.svg");
    for label in [
        "Opened ./vapor-example.wav",
        "Enter play",
        "s Project",
        "w WAV",
    ] {
        assert!(opened.contains(label), "{opened}");
    }
    state.handle_key(KeyCode::Char('s'));
    finish(
        &mut state,
        Action::ExportProject,
        Some("Saved ./vapor-example.vmusic"),
        true,
    );
    let exported = checkpoint(&state, 54, "music-project.svg");
    assert!(exported.contains(".vmusic"), "{exported}");
    state.handle_key(KeyCode::Char('w'));
    finish(
        &mut state,
        Action::ExportAudio,
        Some("Saved ./vapor-example.wav"),
        true,
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('r'));
    finish(&mut state, Action::Preview, None, false);
    let partial = checkpoint(&state, 54, "music-no-audio.svg");
    assert!(
        partial.contains("Audio unavailable")
            && partial.contains("s Project")
            && !partial.contains("Enter play"),
        "{partial}"
    );
    state.handle_key(KeyCode::Enter);
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('r'));
    let read = state.panel_request(now, true).unwrap();
    state.finish_panel(&read, None);
    let missing = checkpoint(&state, 54, "music-unavailable.svg");
    assert!(
        missing.contains("Take unavailable") && !missing.contains("Night Bus"),
        "{missing}"
    );
}

#[test]
fn forum_panel_at_minimum_height_keeps_the_selected_match_visible() {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    use vapor_proto::{
        ViewNode,
        panel::App,
        search::{ForumMatch, ForumMatches, ForumMode},
    };
    use vapor_tui::app::panel::{Answer, Request};
    let (mut state, now) = reading_panel(App::Forum);
    let load = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &load,
        Some(Answer::Forum(ViewNode::SectionList { sections: vec![] })),
    );
    for _ in 0..3 {
        state.handle_key(KeyCode::Char('-'));
    }
    let draw = |s: &TuiState, width, image| {
        support::sized_surface(width, 12, image, |f| ui::draw_frame(f, s))
    };
    state.handle_key(KeyCode::Char('/'));
    state.paste_reading("quiet cove");
    assert!(draw(&state, 30, "forum-short-query.svg").contains("quiet cove▏"));
    state.handle_key(KeyCode::Enter);
    let search = state.panel_request(now, true).unwrap();
    let Request::Search(q) = &*search else {
        panic!()
    };
    let hits = (1..=3)
        .map(|n| ForumMatch {
            id: format!("post-{n}"),
            thread_id: format!("topic-{n}"),
            title: format!("Cove {n}"),
            snippet: "Drawing · Camp to Cove".into(),
        })
        .collect();
    state.finish_panel(
        &search,
        Some(Answer::Matches(ForumMatches {
            host_id: q.host_id.clone(),
            project: q.project.clone(),
            mode: ForumMode::Lexical,
            partial: false,
            hits,
        })),
    );
    let first = draw(&state, 30, "forum-short-first.svg");
    assert!(
        first.contains("Cove 1  Drawing · Camp to Cove") && first.contains("1/3"),
        "{first}"
    );
    state.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 6,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    let second = draw(&state, 30, "forum-short-next.svg");
    assert!(
        second.contains("Cove 2") && second.contains("2/3"),
        "{second}"
    );
    state.handle_key(KeyCode::PageDown);
    let last = draw(&state, 10, "forum-short-narrow.svg");
    assert!(last.contains("Cove 3"), "{last}");
    state.handle_key(KeyCode::Enter);
    let opened = state.panel_request(now, true).unwrap();
    assert!(matches!(&*opened, Request::Post { start, .. } if start.post == "post-3"));
    state.finish_panel(&opened, None);
    let failed = draw(&state, 30, "forum-short-retry.svg");
    assert!(
        failed.contains("retry") && failed.contains("Cove 3"),
        "{failed}"
    );
    click_label(&mut state, &failed, "Cove 3");
    assert_eq!(state.panel_request(now, true).as_deref(), Some(&*opened));
}

// spec[verify forum.page.search]
#[test]
fn forum_panel_finds_a_passage_and_returns_to_the_previous_scroll_position() {
    use vapor_proto::{
        ForumPageCursor, ThreadPostNode, ViewNode,
        panel::App,
        search::{ForumMatch, ForumMatches, ForumMode},
    };
    use vapor_tui::app::panel::{Answer, Request};
    let (mut state, now) = reading_panel(App::Forum);
    let load = state.panel_request(now, true).unwrap();
    let Request::Forum { project, .. } = &*load else {
        panic!()
    };
    let project = project.clone();
    state.finish_panel(&load,Some(Answer::Forum(ViewNode::SectionList{sections:vec![
        serde_json::from_value(serde_json::json!({"id":"threads","title":"Threads","items":[{"id":"original","title":"Trip planning"}]})).unwrap()
    ]})));
    state.handle_key(KeyCode::Enter);
    let open = state.panel_request(now, true).unwrap();
    let thread = |id: &str, author: &str, post: &str, body: String, anchored: bool| {
        Answer::Forum(ViewNode::ThreadView {
            thread_id: id.into(),
            title: "Trip planning".into(),
            status: "open".into(),
            next: None,
            start: anchored.then(|| ForumPageCursor {
                post: post.into(),
                offset: 0,
            }),
            posts: vec![ThreadPostNode {
                id: post.into(),
                author: author.into(),
                body,
                created_at_secs: 1,
                badge: None,
            }],
        })
    };
    state.finish_panel(
        &open,
        Some(thread(
            "original",
            "Guide",
            "intro",
            "- Heading\n- Trailhead\n- Trail markers\n- Bridge\n- Waterfall\n- Summit\n- Return\n- Camp\n- [Trip](vapor://library/11111111111111111111111111111111) [Guide](vapor://library/22222222222222222222222222222222)".into(),
            false,
        )),
    );
    for _ in 0..4 {
        state.handle_key(KeyCode::Down);
    }
    let before = checkpoint(&state, 54, "forum-panel-scroll.svg");
    assert!(
        before.contains("Trail markers") && !before.contains("Trailhead"),
        "{before}"
    );
    // spec[verify library.reader.open]
    assert!(
        before.contains("l Links · Trip") && before.contains("F7 next"),
        "{before}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('v'));
    let unfocused = checkpoint(&state, 54, "forum-citation-blur.svg");
    assert!(
        unfocused.contains("Links · Trip")
            && unfocused.contains("Next")
            && unfocused.contains("Search")
            && unfocused.contains("Threads")
            && !unfocused.contains("/ Search")
            && !unfocused.contains("Esc threads")
            && !unfocused.contains("l Links")
            && !unfocused.contains("F7"),
        "{unfocused}"
    );
    state.handle_key(KeyCode::F(7));
    state.handle_key(KeyCode::Char('l'));
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &unfocused, "Next");
    let changed = checkpoint(&state, 54, "forum-citation-click.svg");
    assert!(
        changed.contains("Links · Guide") && !changed.contains("F7"),
        "{changed}"
    );
    state.handle_key(KeyCode::Char('v'));
    state.handle_key(KeyCode::F(7));
    assert_eq!(checkpoint(&state, 54, "forum-citation-focus.svg"), before);
    state.handle_key(KeyCode::F(7));
    click_label(&mut state, &before, "l Links");
    assert!(state.panel_request(now, true).is_none());
    let chosen = checkpoint(&state, 54, "forum-citation-next.svg");
    assert!(chosen.contains("l Links · Guide"), "{chosen}");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, "/v1/links/read", |query| {
        assert_eq!(query["id"], "22222222222222222222222222222222");
        None
    });
    let failed = checkpoint(&state, 54, "forum-citation-lost.svg");
    assert!(
        failed.contains("Unavailable") && failed.contains("b Back") && !failed.contains("i Reply"),
        "{failed}"
    );
    assert_eq!(state.handle_key(KeyCode::Char('i')), None);
    assert!(session_frame(&state).contains("b Back"));
    let mut folded = state.clone();
    folded.handle_key(KeyCode::Char(' '));
    // A refresh reveals the parent Mission while the citation is folded.
    let mut child = folded.selected_task().unwrap().clone();
    child.facets.insert(
        "vapor.mission".into(),
        serde_json::json!({"mission_id":"guides","run_id":child.id}),
    );
    folded.update_tasks(vec![child]);
    let fold = scrolling::screen(&folded, 54, 22);
    assert!(
        fold.contains("b Back") && !fold.contains("b Mission"),
        "{fold}"
    );
    folded.handle_key(KeyCode::Char('b'));
    assert_eq!(folded.handle_key(KeyCode::Char('b')), None);
    state.handle_key(KeyCode::Char('b'));
    assert_eq!(checkpoint(&state, 54, "forum-citation-return.svg"), chosen);
    assert_eq!(
        scrolling::screen(&folded, 54, 22),
        scrolling::screen(&state, 54, 22)
    );
    folded.handle_key(KeyCode::Char('v'));
    assert!(scrolling::screen(&folded, 54, 22).contains("b Missions"));
    state.handle_key(KeyCode::F(7));
    click_label(&mut state, &before, "Search");
    state.paste_reading("quiet cove");
    let edit = checkpoint(&state, 54, "forum-panel-search.svg");
    assert!(
        edit.contains("Tab Text")
            && edit.contains("quiet cove")
            && !edit.contains("New prompt")
            && !edit.contains("i Reply")
            && edit.contains("Esc cancel")
            && !edit.contains("Apps")
            && !edit.contains("Collapse")
            && !edit.contains("Enter open"),
        "{edit}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Enter);
    let q = state.panel_request(now, true).unwrap();
    assert!(
        matches!(&*q,Request::Search(q) if q.text=="quiet cove" && !q.semantic && q.host_id=="studio" && q.project==project)
    );
    let results = |mode: ForumMode| {
        Answer::Matches(ForumMatches {
            host_id: "studio".into(),
            project: project.clone(),
            mode,
            partial: false,
            hits: (1..=5)
                .map(|n| ForumMatch {
                    id: format!("post-{n}"),
                    thread_id: format!("topic-{n}"),
                    title: format!("South coast {n}"),
                    snippet: format!("Map {n} of the quiet cove"),
                })
                .collect(),
        })
    };
    state.finish_panel(&q, Some(results(ForumMode::Lexical)));
    let text = checkpoint(&state, 54, "forum-panel-text.svg");
    assert!(
        text.contains("Text · quiet cove") && text.contains("South coast 1"),
        "{text}"
    );
    click_label(&mut state, &text, "m Meaning");
    let semantic = state.panel_request(now, true).unwrap();
    assert!(matches!(&*semantic,Request::Search(q) if q.semantic));
    state.finish_panel(&semantic, Some(results(ForumMode::Semantic)));
    let meaning = checkpoint(&state, 54, "forum-panel-meaning.svg");
    assert!(meaning.contains("Meaning · quiet cove"), "{meaning}");
    state.handle_key(KeyCode::Char('r'));
    let fallback = state.panel_request(now, true).unwrap();
    assert!(matches!(&*fallback,Request::Search(q) if q.semantic));
    state.finish_panel(&fallback, Some(results(ForumMode::Lexical)));
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    for _ in 0..4 {
        state.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 6,
            row: 6,
            modifiers: KeyModifiers::NONE,
        });
    }
    let last = checkpoint(&state, 54, "forum-panel-fallback.svg");
    assert!(
        last.contains("Text (fallback)")
            && last.contains("South coast 5")
            && !last.contains("South coast 1"),
        "{last}"
    );
    click_label(&mut state, &last, "South coast 5");
    let request = state.panel_request(now, true).unwrap();
    assert!(
        matches!(&*request,Request::Post{project:p,thread,start} if p==&project&&thread=="topic-5"&&start.post=="post-5"&&start.offset==0)
    );
    state.finish_panel(
        &request,
        Some(thread(
            "topic-5",
            "Guide",
            "other",
            "Unrelated post".into(),
            true,
        )),
    );
    let unavailable = checkpoint(&state, 54, "forum-panel-missing.svg");
    assert!(
        unavailable.contains("Post unavailable") && !unavailable.contains("Unrelated post"),
        "{unavailable}"
    );
    state.handle_key(KeyCode::Enter);
    let retry = state.panel_request(now, true).unwrap();
    assert_eq!(retry, request);
    let body = format!(
        "{}**Quiet cove** by the lighthouse.\n{}\n[Harbor](vapor://library/33333333333333333333333333333333#page-2)",
        "Walk along the beach.\n\n".repeat(150),
        "Follow the path.\n".repeat(10)
    );
    let matched = || {
        let Answer::Forum(mut page) = thread("topic-5", "Guide", "post-5", body.clone(), true)
        else {
            unreachable!()
        };
        let ViewNode::ThreadView { next, .. } = &mut page else {
            unreachable!()
        };
        *next = Some(ForumPageCursor {
            post: "post-6".into(),
            offset: 0,
        });
        Answer::Forum(page)
    };
    state.finish_panel(&retry, Some(matched()));
    let detail = checkpoint(&state, 54, "forum-panel-passage.svg");
    assert!(
        detail.contains("Quiet cove by the lighthouse.") && detail.contains("Reply to session"),
        "{detail}"
    );
    assert!(detail.contains("l Links · p2 · Harbor"), "{detail}");
    assert!(state.panel_request(now, true).is_none());
    state.set_terminal_width(30);
    let narrow = checkpoint(&state, 30, "forum-match-narrow.svg");
    assert!(
        narrow.contains("Esc back / Edit m Text f Full") && narrow.contains("Quiet cove"),
        "{narrow}"
    );
    click_label(&mut state, &narrow, "f Full");
    state.set_terminal_width(54);
    let full = checkpoint(&state, 54, "forum-match-full.svg");
    assert!(
        full.contains("Quiet cove by the lighthouse.")
            && full.contains("Tab Source")
            && !full.contains("Reply to session"),
        "{full}"
    );
    let read_map = |state: &mut TuiState| {
        reading_reply(state, now, "/v1/links/read", |query| {
            assert_eq!(query["id"], "33333333333333333333333333333333");
            Some(serde_json::json!({
                "id":query["id"],"url":"https://example.org/harbor.pdf","title":"Harbor",
                "format":"pdf","summary":"","markdown":"Cover\u{c}Cove map","kept":true,"revision":1
            }))
        })
    };
    assert!(full.contains("l Links · p2 · Harbor"), "{full}");
    state.handle_key(KeyCode::Char('l'));
    read_map(&mut state);
    let opened = checkpoint(&state, 54, "forum-match-pdf.svg");
    assert!(
        opened.contains("Cove map") && opened.contains("b Back") && !opened.contains("Cover"),
        "{opened}"
    );
    state.handle_key(KeyCode::Char('b'));
    assert_eq!(checkpoint(&state, 54, "forum-match-restored.svg"), full);
    state.handle_key(KeyCode::End);
    state.handle_key(KeyCode::PageDown);
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &full, "Esc Back");
    assert_eq!(checkpoint(&state, 54, "forum-match-back.svg"), detail);
    click_label(&mut state, &detail, "l Links");
    read_map(&mut state);
    let map = checkpoint(&state, 54, "forum-citation-pdf.svg");
    assert!(map.contains("Cove map") && !map.contains("Cover"), "{map}");
    state.set_terminal_width(30);
    let compact = checkpoint(&state, 30, "forum-citation-compact.svg");
    assert!(
        compact.contains("Cove map") && compact.contains("b Back") && compact.contains("p2/2"),
        "{compact}"
    );
    state.set_terminal_width(54);
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(serde_json::json!({"hits":[]}))
    });
    let all = checkpoint(&state, 54, "forum-citation-list.svg");
    click_label(&mut state, &all, "Back");
    assert_eq!(checkpoint(&state, 54, "forum-citation-match.svg"), detail);
    state.handle_key(KeyCode::End);
    let bottom = support::sized_surface(54, 22, "forum-panel-match-end.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        bottom.contains("Follow the path")
            && bottom.contains("PgDn more")
            && bottom.contains("Harbor (Links · p2)")
            && !bottom.contains("vapor://library/"),
        "{bottom}"
    );
    state.handle_key(KeyCode::PageDown);
    let extra = state.panel_request(now, true).unwrap();
    assert!(matches!(&*extra, Request::Post{project:p,thread,start}
        if p==&project && thread=="topic-5" && start.post=="post-6" && start.offset==0));
    state.finish_panel(
        &extra,
        Some(thread(
            "topic-5",
            "Guide",
            "post-6",
            "Take the ferry.".into(),
            true,
        )),
    );
    let farther = checkpoint(&state, 54, "forum-panel-more.svg");
    assert!(
        farther.contains("Take the ferry.") && farther.contains("PgUp earlier"),
        "{farther}"
    );
    state.handle_key(KeyCode::PageUp);
    let prior = state.panel_request(now, true).unwrap();
    assert_eq!(prior, request);
    state.finish_panel(&prior, Some(matched()));
    let restored = checkpoint(&state, 54, "forum-panel-return.svg");
    assert_eq!(restored, bottom);
    click_label(&mut state, &restored, "Esc back");
    let again = checkpoint(&state, 54, "forum-panel-results.svg");
    assert_eq!(last, again);
    state.handle_key(KeyCode::Esc);
    let after = checkpoint(&state, 54, "forum-panel-resume.svg");
    assert_eq!(before, after);
    state.handle_key(KeyCode::Char('/'));
    state.paste_reading("other query");
    state.handle_key(KeyCode::Enter);
    let pending = state.panel_request(now, true).unwrap();
    state.handle_key(KeyCode::Esc);
    state.finish_panel(&pending, Some(results(ForumMode::Lexical)));
    assert_eq!(before, checkpoint(&state, 54, "forum-panel-cancel.svg"));
}
