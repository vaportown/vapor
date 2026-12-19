// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Each packaged host must reproduce these projections in test-turn-system-mission.py.
use super::{
    KeyCode as Key, TuiAction, activate_label, checkpoint, compact_sessions, start_chapters, task,
};
use serde_json::{from_str, from_value, json};
use std::sync::Arc;
use vapor_proto::{HostId, NATIVE_SESSION_FACET, ProviderKind, SessionId};

fn automatic_task(state: &str) -> vapor_proto::TaskRecord {
    let mut item = task("session-automatic", "Sample", state);
    item.provider = ProviderKind::Claude;
    item.host_id = Some(HostId("workstation".into()));
    item.session_id = Some(SessionId("automatic".into()));
    item.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({"provider":"claude","id":"00000000-0000-4000-8000-000000000022"}),
    );
    item
}

#[test]
fn a_single_result_still_opens_both_the_chapter_and_the_original() {
    let result = "Drafted the café announcement.";
    let mut replies: serde_json::Value = from_str(include_str!("generated-summary.json")).unwrap();
    let summary = &mut replies["compact"]["sessions"][0];
    summary["chapter"]["summary"] = json!(result);
    summary["latest_turn"]["summary"] = json!(result);
    let mut item = automatic_task("idle");
    item.headline = result.into();
    let mut state = compact_sessions(vec![item]);
    state.enable_session_input(true);
    let request = state
        .summary_query("workstation", &["session-automatic".into()])
        .unwrap();
    assert!(state.apply_session_summaries(
        &request,
        Some(from_value(replies["compact"].clone()).unwrap())
    ));
    state.handle_key(Key::Enter);
    let screen = checkpoint(&state, 54, "generated-single.svg");
    assert_eq!(screen.matches(result).count(), 1, "{screen}");
    assert!(
        screen
            .split_once(result)
            .unwrap()
            .1
            .contains("i Reply to session"),
        "{screen}"
    );
    assert!(matches!(
        activate_label(&mut state.clone(), &screen, "i Reply"),
        Some(TuiAction::SessionInput(_))
    ));
    assert!(
        screen.contains("Ready") && screen.contains("Latest turn"),
        "{screen}"
    );
    let mut narrow = state.clone();
    narrow.set_terminal_width(24);
    let wrapped = super::scrolling::screen(&narrow, 24, 28);
    for (view, frame) in [(&state, &screen), (&narrow, &wrapped)] {
        assert_eq!(
            activate_label(&mut view.clone(), frame, "Chapter"),
            Some(TuiAction::ReadChapters),
            "{frame}"
        );
        assert!(
            matches!(
                activate_label(&mut view.clone(), frame, "Latest turn"),
                Some(TuiAction::ReadOriginal(turn)) if turn.turn == 3
            ),
            "{frame}"
        );
    }
    assert!(matches!(
        activate_label(&mut state.clone(), &screen, result),
        Some(TuiAction::ReadOriginal(turn)) if turn.turn == 3
    ));

    // The earlier combined heading must never open a newer exchange.
    let summary = &mut replies["compact"]["sessions"][0];
    let next = "e_0042ee928acc8a4efeef0004";
    summary["pending_from"] = json!(4);
    summary["pending_turn"] = json!({
        "turn":4, "exchange_id":next, "request":"Say hello.", "response":"Say hello."
    });
    let request = state
        .summary_query("workstation", &["session-automatic".into()])
        .unwrap();
    assert!(state.apply_session_summaries(
        &request,
        Some(from_value(replies["compact"].take()).unwrap())
    ));
    let pending = super::scrolling::screen(&state, 54, 28);
    assert_eq!(pending.matches("Say hello.").count(), 2, "{pending}");
    assert!(!matches!(
        activate_label(&mut state.clone(), &pending, "Latest turn"),
        Some(TuiAction::ReadOriginal(_))
    ));
    assert!(
        matches!(
            activate_label(&mut state, &pending, "Response"),
            Some(TuiAction::ReadOriginal(turn)) if turn.turn == 4 && turn.exchange_id == next
        ),
        "{pending}"
    );
}

// spec[verify summary.reader.disclosure] spec[verify summary.media.render] spec[verify summary.media.context]
#[test]
fn reopen_a_generated_turn_and_its_diagrams_after_a_lost_read() {
    let mut replies: serde_json::Value = from_str(include_str!("generated-summary.json")).unwrap();
    let mut state = compact_sessions(vec![automatic_task("working")]);
    let request = state
        .summary_query("workstation", &["session-automatic".into()])
        .unwrap();
    assert!(state.apply_session_summaries(
        &request,
        Some(from_value(replies["compact"].take()).unwrap())
    ));
    let grid = checkpoint(&state, 54, "generated-grid.svg");
    assert!(grid.contains("Drafted the news."), "{grid}");
    let current = start_chapters(&mut state);
    assert!(state.finish_chapters(&current, Some(replies["ready"].take())));
    let latest = checkpoint(&state, 54, "generated-latest.svg");
    assert!(
        latest.contains("Release announcement") && latest.contains("Drafted the news."),
        "{latest}"
    );
    state.handle_key(Key::Left);
    assert_eq!(state.handle_key(Key::Enter), Some(TuiAction::ReadChapters));
    let prior = state.pending_chapters().unwrap().clone();
    assert_eq!(prior.expand, Some(1));
    assert!(state.finish_chapters(&prior, Some(replies["expanded"].take())));
    state.handle_key(Key::Tab);
    let expanded = checkpoint(&state, 54, "generated-turns.svg");
    assert!(
        expanded.contains("Checked the sample.")
            && expanded.contains("The second sample passed.")
            && !expanded.contains("S01"),
        "{expanded}"
    );

    let Some(TuiAction::ReadOriginal(first)) = state.handle_key(Key::Char('x')) else {
        panic!()
    };
    assert_eq!(first.turn, 2);
    state.finish_original(&first, None);
    state.set_terminal_width(30);
    let lost = checkpoint(&state, 30, "generated-offline.svg");
    assert!(
        lost.contains("unavailable") && lost.contains("r Retry"),
        "{lost}"
    );
    let Some(TuiAction::ReadOriginal(next)) = activate_label(&mut state, &lost, "r Retry") else {
        panic!()
    };
    assert_eq!(first, next);
    assert!(!Arc::ptr_eq(&first, &next));
    assert!(activate_label(&mut state, &lost, "r Retry").is_none());
    assert!(state.handle_key(Key::Char('r')).is_none());
    let full = from_value::<vapor_proto::chapters::TurnReport>(replies["full"].take()).unwrap();
    state.finish_original(&first, Some(full.clone()));
    let pending = checkpoint(&state, 30, "generated-pending.svg");
    assert!(
        pending.contains("Opening original") && !pending.contains("S01"),
        "{pending}"
    );
    let first_diagram = full.attachments[0].id.clone();
    state.finish_original(&next, Some(full.clone()));
    check_original_lifetime(&state, &full);
    let opened = checkpoint(&state, 30, "generated-original.svg");
    let words = opened.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("Reviewed the second sample.")
            && words.contains("S01 response latency by platform across repeated runs")
            && words.contains("s Save")
            && !opened.contains("Private"),
        "{opened}"
    );
    state.handle_key(Key::Char('['));
    state.set_terminal_width(110);
    let last = checkpoint(&state, 110, "generated-last.svg");
    assert!(
        last.contains("32/32")
            && last.contains("S32 response latency by platform across repeated runs")
            && !last.contains("Private"),
        "{last}"
    );
    assert!(last.contains("m Preview"), "{last}");
    let Some(TuiAction::ReadAttachment {
        request: diagram,
        save: false,
    }) = state.handle_key(Key::Char('m'))
    else {
        panic!()
    };
    let media = from_value(replies["media"].clone()).unwrap();
    assert!(diagram.accepts(&media));
    let mut wrong = media.clone();
    wrong.source_revision = "f".repeat(64);
    use vapor_tui::{GraphicsMode, app::original::preview_attachment, ui};
    assert!(preview_attachment(&diagram, &wrong).is_none());
    let mut gone = state.clone();
    gone.handle_key(Key::Char(']'));
    gone.finish_attachment(&diagram, preview_attachment(&diagram, &media).unwrap());
    let retired = checkpoint(&gone, 110, "generated-late-diagram.svg");
    assert!(
        retired.contains("S01") && !retired.contains("Private"),
        "{retired}"
    );
    state.finish_attachment(&diagram, vapor_tui::app::original::Preview::Missing);
    state.set_terminal_width(30);
    let retry = checkpoint(&state, 30, "generated-diagram-retry.svg");
    assert!(
        retry.contains("m Retry") && retry.contains("s Save") && !retry.contains("Retry save"),
        "{retry}"
    );
    let Some(TuiAction::ReadAttachment {
        request: fresh,
        save: false,
    }) = activate_label(&mut state, &retry, "m Retry")
    else {
        panic!()
    };
    assert_eq!(diagram, fresh);
    assert!(!Arc::ptr_eq(&diagram, &fresh));
    assert!(activate_label(&mut state, &retry, "m Retry").is_none());
    state.finish_attachment(&diagram, preview_attachment(&diagram, &media).unwrap());
    let waiting = checkpoint(&state, 30, "generated-diagram-waiting.svg");
    assert!(
        waiting.contains("Opening attachment") && !waiting.contains("Private"),
        "{waiting}"
    );
    state.finish_attachment(&fresh, preview_attachment(&fresh, &media).unwrap());
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let native = checkpoint(&state, 30, "generated-diagram-kitty.svg");
    assert!(
        native.contains("S32")
            && native.contains("Private")
            && native.contains("N32")
            && native.contains("m Back")
            && native.contains("s Save"),
        "{native}"
    );
    let bounds = ratatui::layout::Rect::new(0, 0, 30, 22);
    let commands = ui::render_kitty_overlay(&state, bounds).unwrap();
    assert!(
        commands.contains("a=T,f=100")
            && !commands.contains(&media.base64)
            && !commands.contains("Private")
    );
    // The Kitty stream must carry visible geometry and leave the native
    // text cells clear. Cell-only screenshots cannot catch an opaque raster.
    use base64::Engine;
    let encoded: String = commands
        .split("\x1b_G")
        .skip(1)
        .filter_map(|part| part.split_once(';')?.1.split_once('\x1b').map(|p| p.0))
        .collect();
    let png = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap();
    let chart = tiny_skia::Pixmap::decode_png(&png).unwrap();
    assert_eq!((chart.width(), chart.height()), (210, 60));
    assert!(chart.pixel(40, 10).unwrap().alpha() > 0);
    assert!(chart.pixel(120, 30).unwrap().alpha() > 0);
    assert_eq!(chart.pixel(40, 30).unwrap().alpha(), 0);
    let mut withdrawn = state.clone();
    let due = std::time::Instant::now() + vapor_tui::app::SummaryRead::REFRESH_INTERVAL;
    let check = withdrawn.original_check(due).unwrap();
    withdrawn.finish_original_check(&check, None, due);
    withdrawn.finish_original_check(&check, Some(full), due);
    assert!(ui::render_kitty_overlay(&withdrawn, bounds).is_none());
    withdrawn.finish_attachment(&fresh, preview_attachment(&fresh, &media).unwrap());
    let private = checkpoint(&withdrawn, 30, "generated-diagram-withdrawn.svg");
    assert!(private.contains("Original closed. Reopen."), "{private}");
    assert!(
        !private.contains("S32") && !private.contains("Private") && !private.contains("Mermaid"),
        "{private}"
    );
    // Returning to the session list paints its provider mark. The diagram's
    // image id must be absent even if the late response was valid.
    let image_id = commands
        .split_once(",i=")
        .unwrap()
        .1
        .split(',')
        .next()
        .unwrap();
    let icons = ui::render_kitty_overlay(&withdrawn, bounds).unwrap_or_default();
    assert!(!icons.contains(&format!(",i={image_id},")));
    state.no_color = true;
    let text = checkpoint(&state, 30, "generated-diagram-text.svg");
    assert!(
        text.contains("│ Private │──→│ N32 │")
            && text.contains("Private-->N32")
            && !text.contains("Reviewed the"),
        "{text}"
    );
    assert!(ui::render_kitty_overlay(&state, bounds).is_none());
    state.graphics_mode = GraphicsMode::UnicodeTruecolor;
    state.no_color = false;
    assert_eq!(
        checkpoint(&state, 30, "generated-diagram-unicode.svg"),
        text
    );
    activate_label(&mut state, &text, "m Back");
    state.set_terminal_width(110);
    assert_eq!(
        checkpoint(&state, 110, "generated-diagram-return.svg"),
        last
    );
    let Some(TuiAction::ReadAttachment {
        request,
        save: true,
    }) = state.handle_key(Key::Char('s'))
    else {
        panic!()
    };
    assert!(request.accepts(&from_value(replies["media"].take()).unwrap()));
    state.finish_attachment(&request, vapor_tui::app::original::Preview::Missing);
    state.set_terminal_width(30);
    let missing = checkpoint(&state, 30, "generated-missing.svg");
    assert!(
        missing.contains("s Retry save") && missing.contains("S32") && missing.contains("m View"),
        "{missing}"
    );
    state.handle_key(Key::Char(']'));
    let another = checkpoint(&state, 30, "generated-another.svg");
    assert!(
        another.contains("S01") && !another.contains("Retry"),
        "{another}"
    );
    let Some(TuiAction::ReadAttachment {
        request: other,
        save: true,
    }) = activate_label(&mut state, &another, "s Save")
    else {
        panic!()
    };
    assert_eq!(other.attachment_id, first_diagram);
    assert_eq!(other.expected_revision, request.expected_revision);
    assert_eq!(other.turn_query(), *next);
    state.handle_key(Key::Esc);
    state.set_terminal_width(54);
    let back = checkpoint(&state, 54, "generated-back.svg");
    assert_eq!(expanded, back);
    assert_eq!(
        state.handle_key(Key::Char('x')),
        Some(TuiAction::ReadOriginal(first))
    );
}

fn check_original_lifetime(state: &vapor_tui::TuiState, reply: &vapor_proto::chapters::TurnReport) {
    use std::time::{Duration, Instant};
    use vapor_tui::app::SummaryRead;
    let now = Instant::now();
    let due = now + SummaryRead::REFRESH_INTERVAL;
    let mut open = state.clone();
    assert!(open.original_check(now).is_none());
    let first = open.original_check(due).unwrap();
    assert!(Arc::ptr_eq(&first, &open.original_check(due).unwrap()));
    open.finish_original_check(&first, Some(reply.clone()), due);
    assert!(open.original_check(due).is_none());
    let later = due + SummaryRead::REFRESH_INTERVAL;
    let second = open.original_check(later).unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    open.finish_original_check(&first, None, later);
    assert!(Arc::ptr_eq(&second, &open.original_check(later).unwrap()));

    // An unchanged summary and exchange are not permission to redisplay
    // a corrected original, caption or attachment.
    for change in 0..5 {
        let mut altered = reply.clone();
        match change {
            0 => altered.source_revision = "b".repeat(64),
            1 => altered.response = "Replacement".into(),
            2 => altered.attachments[0].label = "Replacement".into(),
            3 => altered.attachments.swap(0, 1),
            _ => altered.host_id = "other".into(),
        }
        let mut copy = open.clone();
        copy.finish_original_check(&second, Some(altered), later);
        copy.finish_original_check(&second, Some(reply.clone()), later);
        assert!(copy.original_check(later).is_none());
        assert!(copy.handle_key(Key::Char('x')).is_none());
        assert_eq!(
            copy.status_message.as_deref(),
            Some("Original closed. Reopen.")
        );
    }
    let mut stalled = open.clone();
    let expired = later + Duration::from_secs(4);
    assert!(stalled.original_check(expired).is_none());
    stalled.finish_original_check(&second, Some(reply.clone()), expired);
    assert!(stalled.handle_key(Key::Char('x')).is_none());
    assert!(
        stalled
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Original closed")
    );

    // Collapse with a check in flight. Reopening the same exchange and
    // manually retrying each need fresh authorization.
    open.handle_key(Key::Esc);
    assert!(open.original_check(later).is_none());
    let Some(TuiAction::ReadOriginal(reopened)) = open.handle_key(Key::Char('x')) else {
        panic!()
    };
    assert_eq!(second, reopened);
    assert!(!Arc::ptr_eq(&second, &reopened));
    open.finish_original_check(&second, Some(reply.clone()), later);
    open.finish_original(&reopened, None);
    let Some(TuiAction::ReadOriginal(retry)) = open.handle_key(Key::Char('r')) else {
        panic!()
    };
    assert!(!Arc::ptr_eq(&retry, &reopened));
    open.finish_original_check(&second, Some(reply.clone()), later);
    assert!(open.original_check(later).is_none());
    open.finish_original(&retry, Some(reply.clone()));
    let fresh = open
        .original_check(Instant::now() + SummaryRead::REFRESH_INTERVAL)
        .unwrap();
    open.finish_original_check(&second, None, later);
    assert!(!Arc::ptr_eq(&fresh, &second));
    assert!(Arc::ptr_eq(
        &fresh,
        &open
            .original_check(Instant::now() + SummaryRead::REFRESH_INTERVAL)
            .unwrap()
    ));
}

#[test]
fn withdrawing_one_original_preserves_other_headlines_and_rejects_a_late_batch() {
    use std::time::Instant;
    use vapor_tui::app::SummaryRead;
    let mut tasks = Vec::new();
    let mut rows = vapor_proto::chapters::SessionSummaries {
        host_id: "studio".into(),
        sessions: Vec::new(),
    };
    for id in ["north", "south"] {
        let mut sample = task(id, "Original request", "idle");
        super::bind_summary(&mut sample);
        sample.host_id = Some(HostId("studio".into()));
        sample.session_id = Some(SessionId(id.into()));
        tasks.push(sample);
        rows.sessions.push(from_value(json!({
            "task_id":id,"session_id":id,"source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":1,"title":format!("Tablet {id}"),"summary":"Review both sizes."},
            "latest_turn":{"turn":1,"exchange_id":"e_1234567890abcdef12345678","summary":format!("Checked {id}.")}
        })).unwrap());
    }
    let mut state = compact_sessions(tasks);
    state.set_terminal_width(110);
    let visible = ["north".into(), "south".into()];
    let read = state.summary_query("studio", &visible).unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows.clone())));
    let Some(TuiAction::ReadOriginal(query)) = state.handle_key(Key::Char('x')) else {
        panic!()
    };
    let mut reply = serde_json::to_value(&*query).unwrap();
    reply["state"] = json!("ready");
    reply["response"] = json!("Original body");
    reply["attachments"] = json!([]);
    reply["source_revision"] = json!("a".repeat(64));
    state.finish_original(&query, Some(from_value(reply).unwrap()));
    let due = Instant::now() + SummaryRead::REFRESH_INTERVAL;
    let check = state.original_check(due).unwrap();
    state.finish_original_check(&check, None, due);
    assert!(!state.apply_session_summaries(&read, Some(rows)));
    let frame = checkpoint(&state, 110, "generated-withdraw-one.svg");
    let other = if query.task_id == "north" {
        "south"
    } else {
        "north"
    };
    assert!(
        !frame.contains(&format!("Checked {}.", query.task_id))
            && frame.contains(&format!("Checked {other}."))
            && !frame.contains("Original body"),
        "{frame}"
    );
    let current = state.summary_query("studio", &visible).unwrap();
    assert!(!current.same_scope(&read));
    state.clear_session_summaries();
    assert!(!checkpoint(&state, 110, "generated-withdraw-host.svg").contains("Checked "));
}
