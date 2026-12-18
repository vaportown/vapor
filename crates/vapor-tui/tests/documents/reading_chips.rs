// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_proto::panel::Panel;
use vapor_tui::app::panel::{Answer, Request};

const ITEM: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "https://example.org/guide";
const READ: &str = "/v1/links/read";
const SEARCH: &str = "/v1/links/search";

fn open_turn() -> (TuiState, Instant) {
    open_reply(
        vapor_proto::ProviderKind::Codex,
        format!(
            "[Guide]({URL}) and [Map](vapor://library/{ITEM}#page-2).\n\n{}\n\nReturn here.",
            "Evidence. ".repeat(650)
        ),
    )
}

fn open_reply(provider: vapor_proto::ProviderKind, text: String) -> (TuiState, Instant) {
    let mut task = host_session("studio");
    let native = "11111111-1111-1111-1111-111111111111";
    let trail = vapor_app_core::presenter::trail_session_id(provider.as_str(), native).unwrap();
    task.provider = provider;
    task.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        json!({"provider":provider.as_str(),"id":native}),
    );
    let mut state = compact_sessions(vec![task]);
    state.enable_session_input(true);
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    let rows = serde_json::from_value(json!({
        "host_id":"studio","sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":trail,
            "chapter":{"first_turn":1,"last_turn":2,"summary":"Verified the sources."},
            "latest_turn":{"turn":2,"exchange_id":"e_22635b11502532f4bbc60355","summary":"The guide is ready."}
        }]
    })).unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows)));
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Char('i'));
    state.paste_reply("Check the index later");
    state.handle_key(KeyCode::Esc);
    let Some(TuiAction::ReadOriginal(query)) = state.handle_key(KeyCode::Char('x')) else {
        panic!()
    };
    assert_eq!(query.trail_session_id, trail);
    let original = serde_json::from_value(json!({
        "state":"ready","host_id":"studio","task_id":"shared","session_id":"wrapper",
        "trail_session_id":trail,"turn":2,
        "exchange_id":"e_22635b11502532f4bbc60355","source_revision":"a".repeat(64),
        "response":text,"attachments":[]
    }))
    .unwrap();
    state.finish_original(&query, Some(original));
    let now = Instant::now();
    let panel = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*panel else {
        panic!()
    };
    state.finish_panel(
        &panel,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 5,
            focus: None,
            tabs: vec![],
        })),
    );
    (state, now)
}

// spec[verify markdown.client.every-form] spec[verify markdown.text.control]
#[test]
fn each_supported_session_reads_the_same_mixed_reply_without_following_its_links() {
    use vapor_proto::ProviderKind;
    let file = "f_0123456789abcdefghjkmnpqrs";
    let text = format!(
        "## A field guide\n\n1. **Check** the *mix*.\n2. Play `take.wav`.\n\n\
         > Keep both takes.\n\n- [x] Compared $x + y$.\n\n\
         | Mix | Notes |\n| --- | --- |\n| A | [Score](vapor://library/{ITEM}#page-2) |\n\n\
         ```mermaid\nflowchart LR\nA[Listen] --> B[Approve]\n```\n\n\
         [Guide]({URL}) [Jump](#mix) [Local](file:///tmp/mix) [Copy](sandbox:/mnt/data/mix.wav)\n\n\
         ![Cover](https://assets.example.org/cover.png)\n\n\
         {file}\n\n```sh\necho https://example.org/code\n```\n\n\
         [Bad](javascript:run) \u{1b}hidden\u{202e}\n\nEnd of guide."
    );
    for provider in [
        ProviderKind::Codex,
        ProviderKind::Claude,
        ProviderKind::Antigravity,
    ] {
        let (mut state, now) = open_reply(provider, text.clone());
        state.set_terminal_width(82);
        let frame = |state: &TuiState, width, height, name| {
            if provider == ProviderKind::Claude {
                support::sized_surface(width, height, name, |f| ui::draw_frame(f, state))
            } else {
                scrolling::screen(state, width, height)
            }
        };
        let wide = frame(&state, 82, 49, "reply-mixed.svg");
        for expected in [
            "A field guide",
            "Check the mix.",
            "Play take.wav.",
            "Keep both takes.",
            "Compared $x + y$",
            "Score (Links · p2)",
            "│ Listen │──→│ Approve │",
            "A[Listen] --> B[Approve]",
            URL,
            "Jump (#mix)",
            "file:///tmp/mix",
            "sandbox:/mnt/data/mix.wav",
            "Cover (https://assets.example.org/cover.png)",
            file,
            "echo https://example.org/code",
            "javascript:run",
            "⟦U+001B⟧hidden⟦U+202E⟧",
            "End of guide.",
            "F7 1/2",
        ] {
            assert!(
                wide.contains(expected),
                "{provider:?}: missing {expected}\n{wide}"
            );
        }
        assert!(!wide.contains(['\u{1b}', '\u{202e}']));
        assert!(state.panel_request(now, true).is_none());
        state.set_terminal_width(24);
        state.handle_key(KeyCode::End);
        let short = frame(&state, 24, 15, "reply-mixed-end.svg");
        assert!(short.contains("End of guide."), "{short}");
        assert!(state.panel_request(now, true).is_none());
    }
}

fn article() -> serde_json::Value {
    json!({"id":ITEM,"url":URL,"title":"Shelf guide","format":"article","summary":"",
        "markdown":"Saved article text","kept":true,"revision":1})
}

// spec[verify library.reader.open] spec[verify library.reader.chip]
#[test]
fn a_session_chip_returns_to_the_same_turn_and_rechecks_the_destination() {
    let (mut state, now) = open_turn();
    state.set_terminal_width(39);
    let opened = checkpoint(&state, 39, "chip-open.svg");
    assert!(
        opened.contains(URL)
            && opened.contains("Map (Links · p2)")
            && !opened.contains("vapor://library"),
        "{opened}"
    );
    state.handle_key(KeyCode::End);
    let before = checkpoint(&state, 39, "chip-turn.svg");
    assert!(
        before.contains("Guide")
            && before.contains("example.org")
            && before.contains("Return here."),
        "{before}"
    );
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &before, "Guide");
    reading_reply(&mut state, now, SEARCH, |q| {
        assert_eq!(q["filter"]["q"], URL);
        assert_eq!(q["semantic"], false);
        Some(
            json!({"hits":[{"item":{"url":"https://example.org/guide-other","id":"other"}},{"item":article()}]}),
        )
    });
    reading_reply(&mut state, now, READ, |q| {
        assert_eq!(q["id"], ITEM);
        Some(article())
    });
    let page = checkpoint(&state, 39, "chip-reader.svg");
    assert!(
        page.contains("Saved article text")
            && page.contains("Esc list")
            && page.matches("b Back").count() == 1
            && page.contains("Space collapse")
            && !page.contains("p pin"),
        "{page}"
    );
    assert!(
        page.contains("i Edit") && !page.contains("? Keys"),
        "{page}"
    );
    let mut direct = state.clone();
    direct.handle_key(KeyCode::Char('?'));
    direct.handle_key(KeyCode::Char('i'));
    assert!(session_frame(&direct).contains("Check the index later"));
    for (width, height) in [(30, 8), (128, 22)] {
        let mut folded = state.clone();
        folded.handle_key(KeyCode::Char(' '));
        folded.set_terminal_width(width);
        let shown = if width == 30 {
            support::sized_surface(width, height, "chip-folded.svg", |f| {
                ui::draw_frame(f, &folded)
            })
        } else {
            scrolling::screen(&folded, width, height)
        };
        assert!(
            shown.contains("b Back") && !shown.contains("Saved article text"),
            "{shown}"
        );
        let mut clicked = folded.clone();
        click_label(&mut clicked, &shown, "b Back");
        let expected = scrolling::screen(&clicked, width, height);
        assert!(!expected.contains("b Back"), "{expected}");
        click_label(&mut folded, &shown, "? Keys");
        let guide = if width == 30 {
            support::sized_surface(width, height, "chip-folded-keys.svg", |f| {
                ui::draw_frame(f, &folded)
            })
        } else {
            scrolling::screen(&folded, width, height)
        };
        assert!(
            guide.contains("b/v return from Links") && !guide.contains("v focus tabs"),
            "{guide}"
        );
        folded.handle_key(KeyCode::Esc);
        folded.handle_key(KeyCode::Char('b'));
        assert!(scrolling::screen(&folded, width, height).contains("b Back"));
        folded.handle_modified_key(KeyCode::Char('b'), crossterm::event::KeyModifiers::CONTROL);
        assert!(scrolling::screen(&folded, width, height).contains("b Back"));
        let mut typing = folded.clone();
        typing.handle_key(KeyCode::Char('i'));
        typing.handle_key(KeyCode::Char('b'));
        let typed = scrolling::screen(&typing, width, height);
        assert!(
            !typed.contains("b Back") && typed.contains("laterb"),
            "{typed}"
        );
        typing.handle_key(KeyCode::Esc);
        assert!(scrolling::screen(&typing, width, height).contains("b Back"));
        folded.handle_key(KeyCode::Char('b'));
        assert_eq!(folded.handle_key(KeyCode::Char('b')), None);
        click_label(&mut folded, &shown, "b Back");
        assert_eq!(scrolling::screen(&folded, width, height), expected);
    }
    click_label(&mut state, &page, "Back");
    assert_eq!(checkpoint(&state, 39, "chip-return.svg"), before);
    state.handle_key(KeyCode::F(7));
    // The map must appear before either a key or a stale click can open it.
    state.handle_key(KeyCode::Char('l'));
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &before, "Guide");
    assert!(state.panel_request(now, true).is_none());
    state.set_terminal_width(132);
    let wide = checkpoint(&state, 132, "chip-wide.svg");
    assert!(wide.contains("Map"), "{wide}");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, READ, |_| None);
    let absent = checkpoint(&state, 132, "chip-offline.svg");
    assert!(
        absent.contains("Unavailable")
            && absent.contains("retry")
            && !absent.contains("Saved article text"),
        "{absent}"
    );
    state.handle_key(KeyCode::Char('r'));
    reading_reply(&mut state, now, READ, |q| {
        assert_eq!(q["id"], ITEM);
        let mut value = article();
        value["format"] = json!("pdf");
        value["markdown"] =
            json!("First page\u{c}# Harbor\n\n**Second page** near the *lighthouse*.");
        Some(value)
    });
    // spec[verify library.reader.markdown]
    let pdf = checkpoint(&state, 132, "chip-pdf.svg");
    assert!(
        pdf.contains("Harbor")
            && pdf.contains("Second page near the lighthouse.")
            && !pdf.contains("**Second page**")
            && !pdf.contains("First page"),
        "{pdf}"
    );
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(json!({"hits":[]}))
    });
    state.handle_key(KeyCode::Char('/'));
    for key in [
        KeyCode::Char('b'),
        KeyCode::Char('v'),
        KeyCode::Char('+'),
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
    ] {
        state.handle_key(key);
    }
    let search = checkpoint(&state, 132, "chip-search.svg");
    assert!(
        search.contains("bv+")
            && search.contains("‹ Back")
            && search.contains("Ctrl+U clear")
            && !search.contains("x Collapse")
            && !search.contains("b Back")
            && !search.contains("p pin")
            && !search.contains("Del close"),
        "{search}"
    );
    state.handle_key(KeyCode::Esc);
    let list = checkpoint(&state, 132, "chip-search-cancelled.svg");
    assert!(!list.contains("bv+") && list.contains("b Back"), "{list}");
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('b'));
    let second = checkpoint(&state, 132, "chip-search-back.svg");
    click_label(&mut state, &second, "Back");
    assert_eq!(checkpoint(&state, 132, "chip-pdf-return.svg"), wide);
    state.handle_key(KeyCode::Char('i'));
    let reopened = checkpoint(&state, 132, "chip-draft.svg");
    assert!(
        reopened.contains("Check the index later")
            && !reopened.contains("x Collapse")
            && !reopened.contains("l ↗")
            && !reopened.contains("F7 "),
        "{reopened}"
    );
}

// spec[verify library.reader.open]
#[test]
fn a_chip_never_guesses_or_displays_another_article_on_mismatch() {
    let (mut state, now) = open_turn();
    let _ = checkpoint(&state, 54, "chip-start.svg");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, SEARCH, |_| {
        Some(json!({"hits":[{"item":article()}]}))
    });
    reading_reply(&mut state, now, READ, |_| {
        let mut wrong = article();
        wrong["url"] = json!("https://example.org/guide-other");
        Some(wrong)
    });
    let rejected = checkpoint(&state, 54, "chip-refused.svg");
    assert!(
        !rejected.contains("Saved article text") && rejected.contains("Unavailable"),
        "{rejected}"
    );
    state.handle_key(KeyCode::Char('b'));
    state.handle_key(KeyCode::Char('l'));
    assert!(state.panel_request(now, true).is_none());
    let back = checkpoint(&state, 54, "chip-refused-return.svg");
    assert!(
        back.contains("Guide") && !back.contains("Unavailable"),
        "{back}"
    );
    state.handle_key(KeyCode::Char('l'));
    let late = state.panel_request(now, true).unwrap();
    state.update_tasks(vec![host_session("studio-b")]);
    state.finish_panel(&late, None);
    let changed = checkpoint(&state, 54, "chip-changed.svg");
    assert!(
        !changed.contains("Guide")
            && !changed.contains("example.org")
            && !changed.contains("Saved article text"),
        "{changed}"
    );
}

// spec[verify library.reader.open]
#[test]
fn a_withdrawn_turn_closes_its_reader_before_a_late_article_arrives() {
    let (mut state, now) = open_turn();
    let summary = state.summary_query("studio", &["shared".into()]).unwrap();
    let _ = checkpoint(&state, 54, "chip-withdraw-start.svg");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, SEARCH, |_| {
        Some(json!({"hits":[{"item":article()}]}))
    });
    let pending = state.panel_request(now, true).unwrap();
    let Request::Reader(query) = &*pending else {
        panic!()
    };
    assert_eq!(query.post().unwrap().0, READ);
    let bytes = serde_json::to_vec(&article()).unwrap();
    let late = Answer::Reader(query.answer(&bytes).unwrap());
    assert!(!state.apply_session_summaries(&summary, None));
    state.finish_panel(&pending, Some(late));
    let closed = checkpoint(&state, 54, "chip-withdrawn.svg");
    assert!(
        !closed.contains("Saved article text")
            && !closed.contains("b Back")
            && !closed.contains("Guide"),
        "{closed}"
    );
    state.handle_key(KeyCode::Char('i'));
    let reply = checkpoint(&state, 54, "chip-withdraw-draft.svg");
    assert!(reply.contains("Check the index later"), "{reply}");
}

// spec[verify library.reader.open] spec[verify library.reader.chip]
#[test]
fn a_mission_citation_reads_the_latest_result_and_retires_a_late_read() {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Desk",
        "Local",
    );
    state.handle_key(KeyCode::Char('5'));
    let body = format!(
        "[Guide]({URL}) and [Map](vapor://library/{ITEM}#page-2).\n\n{}\n\nEnd of report.",
        "Evidence. ".repeat(260)
    );
    state.missions.push(serde_json::from_value(json!({
        "id":"review", "host":"studio", "revision":7,"status":"active",
        "brief":{"title":"Review sources","instructions":"Check dates.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":30000000,"goals":[], "last_result":body, "pending_wake":false,
        "last_summary":"Verified the guide and map."
    })).unwrap());
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let subject = subject.clone();
    assert_eq!(
        json!(subject),
        json!({"host_id":"studio","kind":"mission","id":"review"})
    );
    state.finish_panel(
        &read,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 1,
            tabs: vec![],
            focus: None,
        })),
    );
    let panel_read = |state: &mut TuiState, path: &str| {
        let pending = state.panel_request(now, true).unwrap();
        let Request::Reader(query) = &*pending else {
            panic!("unexpected panel write")
        };
        let (request, bytes) = query.post().unwrap();
        assert_eq!(request, path);
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["subject"], json!(subject));
        if path == SEARCH {
            assert_eq!(body["filter"]["q"], URL);
            assert_eq!(body["semantic"], false);
        } else {
            assert_eq!(body["id"], ITEM);
        }
        pending
    };
    let answer = |request: &Request, data: serde_json::Value| {
        let Request::Reader(query) = request else {
            panic!()
        };
        Answer::Reader(query.answer(&serde_json::to_vec(&data).unwrap()).unwrap())
    };
    let summary = checkpoint(&state, 62, "mission-chip-summary.svg");
    assert!(
        summary.contains("Verified the guide")
            && summary.contains("l example.org · Guide")
            && !summary.contains("Evidence."),
        "{summary}"
    );
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('l'));
    let search = panel_read(&mut state, SEARCH);
    state.finish_panel(
        &search,
        Some(answer(&search, json!({"hits":[{"item":article()}]}))),
    );
    let previous = panel_read(&mut state, READ);
    // A corrected result can keep the URL, title, summary and revision.
    let mut corrected = state.missions[0].clone();
    corrected
        .last_result
        .as_mut()
        .unwrap()
        .insert_str(0, "Correction. ");
    state.replace_mission_page(vec![corrected], vec![], false);
    state.finish_panel(&previous, Some(answer(&previous, article())));
    click_label(&mut state, &summary, "l example.org");
    assert!(state.panel_request(now, true).is_none());
    assert_eq!(
        checkpoint(&state, 62, "mission-chip-corrected.svg"),
        summary
    );
    state.handle_key(KeyCode::Char('l'));
    let search = panel_read(&mut state, SEARCH);
    state.finish_panel(
        &search,
        Some(answer(&search, json!({"hits":[{"item":article()}]}))),
    );
    let guide = panel_read(&mut state, READ);
    state.finish_panel(&guide, Some(answer(&guide, article())));
    let ready = checkpoint(&state, 62, "mission-chip-guide.svg");
    assert!(
        ready.contains("Saved article text") && ready.contains("b Back"),
        "{ready}"
    );
    state.handle_key(KeyCode::Char(' '));
    assert!(scrolling::screen(&state, 62, 22).contains("b Back"));
    state.handle_key(KeyCode::Char('b'));
    assert_eq!(
        checkpoint(&state, 62, "mission-chip-summary-return.svg"),
        summary
    );
    state.handle_key(KeyCode::Char('x'));
    state.handle_key(KeyCode::End);
    state.handle_key(KeyCode::F(7));
    state.set_terminal_width(30);
    let at_end = checkpoint(&state, 30, "mission-chip-end.svg");
    assert!(
        at_end.contains("l Links · p2 · Map") && at_end.contains("End of report."),
        "{at_end}"
    );
    click_label(&mut state, &at_end, "l Links");
    let map = panel_read(&mut state, READ);
    let pdf = json!({"id":ITEM,"url":"https://example.org/map.pdf","title":"Map","format":"pdf","summary":"","markdown":"Cover\u{c}Port route","kept":true,"revision":2});
    state.finish_panel(&map, Some(answer(&map, pdf.clone())));
    let opened = checkpoint(&state, 30, "mission-chip-pdf.svg");
    assert!(
        opened.contains("Port route") && !opened.contains("Cover"),
        "{opened}"
    );
    click_label(&mut state, &opened, "Back");
    assert_eq!(checkpoint(&state, 30, "mission-chip-return.svg"), at_end);
    state.handle_key(KeyCode::Char('l'));
    let late = panel_read(&mut state, READ);
    let mut changed = state.missions[0].clone();
    changed.last_result =
        Some("The latest result replaces the map with a message with no address.".into());
    changed.last_summary = Some("See https://example.org/private".into());
    state.replace_mission_page(vec![changed], vec![], false);
    state.finish_panel(&late, Some(answer(&late, pdf)));
    click_label(&mut state, &at_end, "l Links");
    assert!(state.panel_request(now, true).is_none());
    let closed = checkpoint(&state, 54, "mission-chip-withdrawn.svg");
    assert!(
        closed.contains("Review sources")
            && closed.contains("See https://example.org/private")
            && !closed.contains("Port route")
            && !closed.contains("b Back")
            && !closed.contains("l Links")
            && !closed.contains("l example.org"),
        "{closed}"
    );
}
