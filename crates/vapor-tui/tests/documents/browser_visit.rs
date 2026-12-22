// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the real panel, tab protocol and terminal image renderer. Never
//! contact the person's browser or rely on a system clipboard in this test.
use super::super::scrolling::screen;
use super::*;
use KeyCode::{Char, Esc};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::sync::Arc;

fn pinned() -> (TuiState, Instant, TaskRecord, Panel) {
    let (mut state, now, base) = panel_with_review(false);
    state.handle_key(Char('v'));
    let mut task = host_session("studio");
    task.pid = Some(77);
    state.update_tasks(vec![task.clone()]);
    let mut fields = serde_json::to_value(&base).unwrap();
    let receipt: serde_json::Map<String, Value> =
        serde_json::from_str(include_str!("browser-panel.json")).unwrap();
    fields.as_object_mut().unwrap().extend(receipt);
    let panel: Panel = serde_json::from_value(fields).unwrap();
    let later = now + Duration::from_secs(6);
    let read = state.panel_request(later, true).unwrap();
    assert_eq!(&*read, &Request::Read(base.subject));
    state.finish_panel(&read, Some(Answer::Panel(panel.clone())));
    state.set_terminal_width(42);
    state.handle_key(Char('v'));
    (state, Instant::now(), task, panel)
}

fn tab() -> Value {
    json!({"tabId":"tab_17","link":{"sessionId":"wrapper","taskId":"shared"},
           "origin":"https://example.invalid","profile":"default",
           "documentId":"C844F457-27A9-4858-B6D7-8A39E4DD1C6E",
           "canPick":true,"canPreview":true})
}

fn reply(data: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"ok":true,"data":data})).unwrap()
}

fn begin(state: &mut TuiState, now: Instant, key: char) -> Arc<Request> {
    assert_eq!(state.handle_key(Char(key)), None);
    let request = state.panel_request(now, true).unwrap();
    assert!(state.pending_browser(&request));
    request
}

fn preview(state: &mut TuiState, now: Instant, task: &TaskRecord) {
    let read = begin(state, now, 'e');
    finish_preview(state, read, task);
}

fn finish_preview(state: &mut TuiState, read: Arc<Request>, task: &TaskRecord) {
    let Request::Browser(q) = &*read else {
        panic!()
    };
    let page = q
        .resolve(std::slice::from_ref(task), &reply(json!([tab()])))
        .unwrap();
    let command: Value = serde_json::from_slice(&q.command(&page).unwrap()).unwrap();
    let row = tab();
    assert_eq!(
        command,
        json!({"sessionTabAction":{"action":"preview","link":row["link"],
            "tabId":row["tabId"],"documentId":row["documentId"]}})
    );
    let answer = q
        .finish(
            page,
            Some(&reply(json!({
                "tab":row,"preview":STANDARD.encode(include_bytes!("browser-report.jpg"))
            }))),
        )
        .unwrap();
    state.finish_panel(&read, Some(Answer::Browser(Box::new(answer))));
    assert!(!state.pending_browser(&read));
}

// spec[verify view.browser.expand]
#[test]
fn expand_browser_tab_and_recover_from_a_changed_page() {
    let (mut state, now, task, _) = pinned();
    let strip = checkpoint(&state, 136, "browser-ready.svg");
    assert!(strip.contains("e expand"), "{strip}");
    preview(&mut state, now, &task);
    let image = checkpoint(&state, 136, "browser-preview.svg");
    for text in [
        "https://example.invalid",
        "Local preview",
        "z zoom",
        "Esc back",
    ] {
        assert!(image.contains(text), "{image}");
    }
    state.handle_key(Char('z'));
    state.handle_key(KeyCode::Right);
    state.handle_key(KeyCode::Down);
    let zoomed = support::sized_surface(42, 16, "browser-zoom.svg", |f| ui::draw_frame(f, &state));
    assert!(zoomed.contains("example.invalid"), "{zoomed}");
    for cols in [1, 2, 8, 12, 26, 40, 80, 240] {
        for rows in [1, 2, 6, 18] {
            let _ = screen(&state, cols, rows);
        }
    }
    let refresh = begin(&mut state, now, 'r');
    let Request::Browser(q) = &*refresh else {
        panic!()
    };
    let mut next = tab();
    next["documentId"] = json!("BD154BBC-209A-4811-BDD3-F8960A09EBC4");
    assert!(
        q.resolve(std::slice::from_ref(&task), &reply(json!([next])))
            .is_none()
    );
    state.finish_panel(&refresh, None);
    let stale = checkpoint(&state, 80, "browser-changed.svg");
    assert!(
        stale.contains("Tab unavailable or changed") && !stale.contains("example.invalid"),
        "{stale}"
    );
    state.handle_key(Char('o'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Esc);
    let returned = checkpoint(&state, 136, "browser-return.svg");
    assert_eq!(returned, strip);
}

#[test]
fn rechecking_a_preview_never_recaptures_and_withdrawal_clears_the_picture() {
    let (mut state, now, task, _) = pinned();
    preview(&mut state, now, &task);
    // Each successful reply stamps the visit when it arrives. Start the
    // next interval there, even if decoding took longer than a recheck.
    let interval = Duration::from_secs(2);
    let due = Instant::now() + interval;
    let visible = screen(&state, 96, 28);
    let check = state.panel_request(due, true).unwrap();
    let Request::Browser(q) = &*check else {
        panic!()
    };
    let page = q
        .resolve(std::slice::from_ref(&task), &reply(json!([tab()])))
        .unwrap();
    assert!(q.command(&page).is_none());
    let answer = q.finish(page, None).unwrap();
    state.finish_panel(&check, Some(Answer::Browser(Box::new(answer))));
    let next = due.max(Instant::now()) + interval;
    assert_eq!(screen(&state, 96, 28), visible);
    let check = state.panel_request(next, true).unwrap();
    let Request::Browser(q) = &*check else {
        panic!()
    };
    let mut blocked = tab();
    blocked["canPreview"] = json!(false);
    blocked["canPick"] = json!(false);
    let page = q
        .resolve(std::slice::from_ref(&task), &reply(json!([blocked])))
        .unwrap();
    assert!(q.command(&page).is_none() && q.finish(page, None).is_none());
    state.finish_panel(&check, None);
    let text = screen(&state, 96, 28);
    assert!(!text.contains("example.invalid") && text.contains("Tab unavailable"));
}

#[test]
fn delayed_preview_cannot_return_after_the_person_has_left() {
    let (mut state, now, task, _) = pinned();
    let read = begin(&mut state, now, 'e');
    let _ = state.panel_request(Instant::now() + Duration::from_secs(31), true);
    assert!(!state.pending_browser(&read));
    finish_preview(&mut state, read, &task);
    let text = screen(&state, 96, 28);
    assert!(text.contains("Preview expired") && !text.contains("example.invalid"));
}

#[test]
fn browser_clicks_follow_the_displayed_pin_and_preview_controls() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let click = |s: &mut TuiState, label: &str| {
        let text = screen(s, 136, 22);
        let (row, column) = text
            .lines()
            .enumerate()
            .find_map(|(y, line)| line.find(label).map(|x| (y, line[..x].chars().count())))
            .unwrap_or_else(|| panic!("Missing {label} in {text}"));
        let event = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::empty(),
        };
        assert_eq!(s.handle_mouse(event), None);
        event
    };
    let (mut state, now, task, _) = pinned();
    // True color changes only the foreground and background of a block.
    // Compare the shaded glyphs in monochrome so a failed pan is observable.
    state.no_color = true;
    let trigger = click(&mut state, "e Expand tab here");
    let read = state.panel_request(now, true).unwrap();
    assert!(state.pending_browser(&read));
    finish_preview(&mut state, read, &task);
    click(&mut state, "z zoom");
    click(&mut state, "→ right");
    let before = screen(&state, 136, 22);
    click(&mut state, "↓ down");
    assert_ne!(screen(&state, 136, 22), before);
    click(&mut state, "Esc back");
    assert!(screen(&state, 136, 22).contains("e expand"));
    let mut other = task;
    other.pid = Some(90);
    state.update_tasks(vec![other]);
    state.handle_mouse(trigger);
    assert!(state.panel_request(now, true).is_none());
}

#[test]
fn browser_visit_releases_the_graphics_overlay_on_expiry_and_dismissal() {
    let area = ratatui::layout::Rect::new(0, 0, 96, 28);
    for expired in [false, true] {
        let (mut state, now, task, panel) = pinned();
        state.graphics_mode = GraphicsMode::KittyGraphics;
        preview(&mut state, now, &task);
        let _ = screen(&state, 96, 28);
        let image = ui::render_kitty_overlay(&state, area).unwrap();
        assert!(image.contains("a=T,f=100") && !image.contains(",x="));
        state.handle_key(Char('z'));
        state.handle_key(KeyCode::Right);
        let _ = screen(&state, 96, 28);
        let crop = ui::render_kitty_overlay(&state, area).unwrap();
        assert!(crop.contains(",x=") && crop.contains(",w=") && !crop.contains(",x=0,"));
        if expired {
            let at = Instant::now() + Duration::from_secs(31);
            let read = state.panel_request(at, true).unwrap();
            state.finish_panel(&read, Some(Answer::Panel(panel)));
            let text = screen(&state, 96, 28);
            assert!(
                text.contains("Preview expired") && !text.contains("example.invalid"),
                "{text}"
            );
            state.handle_key(Char('r'));
            assert!(state.panel_request(at, true).is_none());
        } else {
            state.handle_key(Esc);
            let _ = screen(&state, 96, 28);
        }
        assert!(ui::render_kitty_overlay(&state, area).is_none_or(|s| !s.contains("a=T,f=100")));
    }
}

#[test]
fn browser_tab_requires_a_unique_live_owner_and_a_current_pin() {
    let (mut state, now, task, mut panel) = pinned();
    let read = begin(&mut state, now, 'e');
    let Request::Browser(q) = &*read else {
        panic!()
    };
    let good = reply(json!([tab()]));
    assert!(q.still_pinned(&panel));
    panel.revision += 1;
    assert!(!q.still_pinned(&panel));
    panel.revision -= 1;
    panel.tabs[2].pinned = false;
    assert!(!q.still_pinned(&panel));
    let tasks = std::slice::from_ref(&task);
    for rows in [
        vec![],
        vec![host_session("studio")],
        vec![host_session("garage")],
        vec![task.clone(), task.clone()],
    ] {
        assert!(q.resolve(&rows, &good).is_none());
    }
    for bytes in [
        reply(json!([])),
        reply(json!([tab(), tab()])),
        vec![b' '; 768 * 1024 + 1],
    ] {
        assert!(q.resolve(tasks, &bytes).is_none());
    }
    for (field, value) in [
        ("tabId", json!("tab_18")),
        ("documentId", json!(null)),
        ("origin", json!("https://user@example.invalid/secret")),
        ("origin", json!("Private tab")),
        ("origin", json!("https://x\u{1b}[2J")),
        ("requestId", json!("invalid")),
        ("link", json!({})),
        (
            "link",
            json!({"sessionId":"wrapper","taskId":"replacement"}),
        ),
        ("link", json!({"sessionId":"other","taskId":"shared"})),
    ] {
        let mut bad = tab();
        bad[field] = value;
        assert!(q.resolve(tasks, &reply(json!([bad]))).is_none(), "{field}");
    }
    let page = q.resolve(tasks, &good).unwrap();
    let mut mismatched = tab();
    mismatched["tabId"] = json!("tab_18");
    assert!(
        q.finish(page.clone(), Some(&reply(json!({"tab":mismatched}))))
            .is_none()
    );
    for image in [
        String::from("!"),
        STANDARD.encode([0; 32]),
        STANDARD.encode(vec![0; 256 * 1024 + 1]),
    ] {
        assert!(
            q.finish(
                page.clone(),
                Some(&reply(json!({"tab":tab(),"preview":image})))
            )
            .is_none()
        );
    }
    let mut replaced = task.clone();
    replaced.pid = Some(78);
    assert!(q.resolve(std::slice::from_ref(&replaced), &good).is_none());
    state.update_tasks(vec![replaced]);
    assert!(!state.pending_browser(&read));
    state.finish_panel(&read, None);
    assert!(!screen(&state, 100, 18).contains("Tab unavailable"));
}

#[test]
fn browser_tab_focus_and_selection_are_bound_to_the_visible_document() {
    for (key, action) in [('o', "focus"), ('c', "point")] {
        let (mut state, now, task, _) = pinned();
        preview(&mut state, now, &task);
        let request = begin(&mut state, now, key);
        state.handle_key(Char(key));
        assert!(state.panel_request(now, true).is_none());
        let Request::Browser(q) = &*request else {
            panic!()
        };
        let tasks = std::slice::from_ref(&task);
        let page = q.resolve(tasks, &reply(json!([tab()]))).unwrap();
        let command: Value = serde_json::from_slice(&q.command(&page).unwrap()).unwrap();
        let mut row = tab();
        assert_eq!(
            command["sessionTabAction"],
            json!({"action":action,"tabId":"tab_17",
            "link":row["link"],"documentId":row["documentId"]})
        );
        let response = if key == 'c' {
            row["canPick"] = json!(false);
            row["canPreview"] = json!(false);
            let busy = q.resolve(tasks, &reply(json!([row]))).unwrap();
            assert!(q.command(&busy).is_none() && q.unchanged(&page, &busy));
            assert!(
                q.finish(page.clone(), Some(&reply(json!({"tab":row}))))
                    .is_none()
            );
            reply(json!({"tab":row,"selectionId":"F00974F0-CC48-4551-9D8A-0DFEFE847E11"}))
        } else {
            reply(json!({"tab":row}))
        };
        let result = q.finish(page, Some(&response)).unwrap();
        state.finish_panel(&request, Some(Answer::Browser(Box::new(result))));
        let text = screen(&state, 100, 18);
        assert!(
            text.contains(if key == 'c' {
                "Choose an element"
            } else {
                "Opened the same tab"
            }),
            "{text}"
        );
        state.handle_key(Esc);
        let old = begin(&mut state, now, 'e');
        state.handle_key(Esc);
        let new = begin(&mut state, now, 'e');
        assert!(!state.pending_browser(&old));
        state.finish_panel(&old, None);
        assert!(state.pending_browser(&new));
    }
}
