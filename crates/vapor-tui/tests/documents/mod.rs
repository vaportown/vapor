// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use vapor_proto::{ThreadPostNode, ViewNode};
use vapor_tui::{GraphicsMode, TuiState, ui};

mod mission_passes;

fn screen(state: &TuiState, width: u16) -> (String, impl Fn(&str) -> Modifier + use<>) {
    let mut terminal = Terminal::new(TestBackend::new(width, 31)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, state)).unwrap();
    let rows: Vec<String> = (0..31)
        .map(|y| {
            (0..width)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    let style = move |needle: &str| {
        for (y, row) in rows.iter().enumerate() {
            if let Some(offset) = row.find(needle) {
                let x = row[..offset].chars().count();
                return terminal.backend().buffer()[(x as u16, y as u16)].modifier;
            }
        }
        panic!("Missing {needle} in {rows:#?}");
    };
    (text, style)
}

fn state(tab: char) -> TuiState {
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    state.handle_key(KeyCode::Char(tab));
    state
}

fn mission(instructions: &str) -> TuiState {
    let mut state = state('5');
    state.missions.push(serde_json::from_value(serde_json::json!({
        "id":"guide","host":"studio","revision":7,"status":"active",
        "brief":{"title":"Review the guide","instructions":instructions,
             "project":"Guide","cwd":"/demo","work_class":"taste","daily_microfuel":20000000,
             "capacity_microfuel":60000000,"estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":20000000,"goals":[{"title":"Review examples","done":false}],
        "last_result":"Read *draft* and ~~notes~~.","pending_wake":false
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    state
}

// spec[verify ui.focus.navigation] spec[verify ui.action.gesture]
#[test]
fn mission_guide_never_offers_a_draft_in_place_of_setup() {
    use vapor_tui::TuiAction;
    let mut state = mission("Test the build.");
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("Saved prompt");
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('5'));
    for detail in [false, true] {
        state.mission_detail = detail;
        let _ = screen(&state, 30);
        state.handle_key(KeyCode::Char('?'));
        let guide = if detail {
            super::checkpoint(&state, 30, "keys-mission-guide.svg")
        } else {
            screen(&state, 30).0
        };
        assert_eq!(guide.matches("n setup interview").count(), 1, "{guide}");
        assert!(
            !guide.contains("Open draft") && !guide.contains("New prompt"),
            "{guide}"
        );
        assert_eq!(state.handle_key(KeyCode::Char('n')), None);
        state.handle_key(KeyCode::Esc);
        let _ = screen(&state, 30);
        assert_eq!(
            state.handle_key(KeyCode::Char('n')),
            Some(TuiAction::SetupMission)
        );
    }
    state.handle_key(KeyCode::Char('1'));
    state.handle_key(KeyCode::Char('n'));
    assert_eq!(state.draft, "Saved prompt");
}

// spec[verify ui.focus.navigation] spec[verify ui.action.gesture]
#[test]
fn mission_guide_dismissal_waits_for_the_refreshed_controls_before_resuming_input() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use vapor_proto::missions::{MissionAction, MissionStatus};
    use vapor_tui::TuiAction;
    for click in [false, true] {
        let mut state = mission("Test the build.");
        let _ = screen(&state, 54);
        state.handle_key(KeyCode::F(1));
        let (guide, _) = screen(&state, 54);
        assert!(guide.contains("p pause"));
        let mut revised = state.missions[0].clone();
        revised.revision += 1;
        revised.status = MissionStatus::Paused;
        state.replace_mission_page(vec![revised], vec![], false);
        let (shown, _) = screen(&state, 54);
        let mouse = |kind| MouseEvent {
            kind,
            column: shown.find("Esc back").unwrap() as u16,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        if click {
            state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left)));
        } else {
            state.handle_key(KeyCode::Esc);
        }
        assert_eq!(state.handle_key(KeyCode::Char('p')), None);
        assert_eq!(state.handle_key(KeyCode::Char('n')), None);
        assert_eq!(state.handle_mouse(mouse(MouseEventKind::ScrollDown)), None);
        assert_eq!(state.page_scroll.get(), 0);
        let (revealed, _) = screen(&state, 87);
        assert!(revealed.contains("p resume"), "{revealed}");
        assert!(matches!(
            state.handle_key(KeyCode::Char('p')),
            Some(TuiAction::MissionControl {
                revision: 8,
                action: MissionAction::Resume,
                ..
            })
        ));
    }
}

// spec[verify markdown.budget.degrade]
#[test]
fn mission_wraps_continuous_text_at_the_terminal_width_and_refreshes_the_last_row() {
    let mut state = mission(&format!("{}tail", "x".repeat(8192)));
    state.page_scroll.set(usize::MAX);
    let (end, _) = screen(&state, 30);
    assert!(end.contains("xxxxxxxxxxxxxxxxtail"), "{end}");
    state.mission_history.push("Pass complete".into());
    state.page_scroll.set(usize::MAX);
    let (wide, _) = screen(&state, 54);
    assert!(
        wide.contains(&format!("{}tail", "x".repeat(8192 % 52))),
        "{wide}"
    );
    assert!(wide.contains("Pass complete"), "{wide}");
    state.missions[0].brief.instructions = "**Replacement**".into();
    let (fresh, style) = screen(&state, 30);
    assert!(!fresh.contains("tail"), "{fresh}");
    assert!(style("Replacement").contains(Modifier::BOLD));
    assert_eq!(state.page_scroll.get(), 0);
}

// spec[verify ui.action.gesture]
#[test]
fn compact_mission_offers_source_and_scroll_before_status_controls() {
    let mut state = mission("**Instructions**");
    for width in [30, 42] {
        let (view, _) = screen(&state, width);
        assert!(
            view.contains("Esc back") && view.contains("Tab ") && view.contains("source"),
            "{view}"
        );
        assert!(view.contains("scroll") || view.contains("↑↓"), "{view}");
        state.handle_key(KeyCode::Tab);
        let (source, _) = screen(&state, width);
        assert!(
            source.contains("Tab ") && source.contains("text"),
            "{source}"
        );
        assert!(source.contains("**Instructions**"), "{source}");
        state.handle_key(KeyCode::Tab);
    }
}

// spec[verify markdown.rich.shared]
// spec[verify markdown.text.control]
#[test]
fn mission_keeps_goals_ahead_of_the_brief_and_never_executes_its_text() {
    let state_body = "## Checklist\n\nTry **every** step.\n\n```sh\necho '\u{1b}example'\n```";
    let mut state = mission(state_body);
    let (text, style) = screen(&state, 66);
    let brief = text.find("Checklist").unwrap();
    for fact in ["Status", "Fuel", "Schedule", "Review examples"] {
        assert!(text.find(fact).unwrap() < brief, "{text}");
    }
    assert!(style("Checklist").contains(Modifier::BOLD));
    assert!(style("every").contains(Modifier::BOLD));
    assert!(style("draft").contains(Modifier::ITALIC));
    assert!(style("notes").contains(Modifier::CROSSED_OUT));
    assert!(!text.contains('\u{1b}'));
    state.handle_key(KeyCode::Tab);
    let (raw, _) = screen(&state, 66);
    assert!(
        raw.contains("## Checklist") && raw.contains("**every**"),
        "{raw}"
    );
    assert!(!raw.contains('\u{1b}'));
    assert!(raw.contains("⟦U+001B⟧"));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Enter);
    state.missions[0].last_result = Some("**Revised**".into());
    let (latest, style) = screen(&state, 66);
    assert!(!latest.contains("draft") && !latest.contains("## Checklist"));
    assert!(style("Revised").contains(Modifier::BOLD));
}

// spec[verify markdown.raw-markup.as-text]
// spec[verify markdown.remote.no-fetch]
// spec[verify markdown.text.control]
#[test]
fn forum_styles_survive_wrapping_and_native_failures_keep_the_fence() {
    let mut state = state('3');
    let post = |body: &str| ThreadPostNode {
        id: body.len().to_string(),
        author: "Agent".into(),
        body: body.into(),
        created_at_secs: 1,
        badge: None,
    };
    state.set_forum_page(Some(ViewNode::ThreadView {
        start: None, next: None, thread_id: "demo".into(), title: "Handoff".into(),
        status: "open".into(),
        posts: vec![
            post("Some words before **wrapping across rows**.\n\n![Alt](https://assets.invalid/icon)\n\n<img src='photo'>\n\n```text\nx\u{1b}y\u{202e}z\n```"),
            post("```vapor-view-v1\n{malformed}\n```"),
        ],
    }));
    let (compact, _) = screen(&state, 24);
    assert!(
        compact.contains("Esc back") && compact.contains("Tab source"),
        "{compact}"
    );
    let (view, style) = screen(&state, 29);
    for word in ["wrapping", "rows"] {
        assert!(style(word).contains(Modifier::BOLD), "{view}");
    }
    for label in [
        "Alt",
        "assets.invalid",
        "<img src='photo'>",
        "```vapor-view-v1",
        "{malformed}",
    ] {
        assert!(view.contains(label), "{label} missing from {view}");
    }
    assert!(!view.contains(['\u{1b}', '\u{202e}']));
    state.handle_key(KeyCode::Tab);
    let (raw, _) = screen(&state, 68);
    assert!(raw.contains("**wrapping across rows**") && raw.contains("![Alt]"));
    assert!(!raw.contains(['\u{1b}', '\u{202e}']));
    assert!(raw.contains("⟦U+001B⟧") && raw.contains("⟦U+202E⟧"));
}

// spec[verify markdown.text.invisible-shown]
#[test]
fn mission_titles_and_pass_labels_stay_on_one_line() {
    let mut work = mission("Run the check.");
    work.mission_history.push("pass\nok\u{202e}1".to_string());
    let (view, _) = screen(&work, 68);
    assert!(
        view.contains("pass ok 1") && !view.contains('\u{202e}'),
        "{view}"
    );
    work.handle_key(KeyCode::Esc);
    work.missions[0].brief.title = "Keep\nnotes\u{202e}here".into();
    let (list, _) = screen(&work, 68);
    assert!(
        list.contains("Keep notes here") && !list.contains('\u{202e}'),
        "{list}"
    );
}

// spec[verify markdown.text.invisible-shown]
#[test]
fn mission_notices_cannot_break_the_footer_or_change_its_direction() {
    let mut work = mission("Run the check.");
    work.status_message = Some("Updated Keep\nnotes\u{202e}here.".into());
    let (detail, _) = screen(&work, 68);
    assert!(
        detail.contains("Updated Keep notes here.") && !detail.contains('\u{202e}'),
        "{detail}"
    );
    work.handle_key(KeyCode::Esc);
    work.missions.clear();
    work.mission_notice = Some("Host\nStudio\u{202e}offline".into());
    let (empty, _) = screen(&work, 68);
    assert!(
        empty.contains("Host Studio offline") && !empty.contains('\u{202e}'),
        "{empty}"
    );
}
