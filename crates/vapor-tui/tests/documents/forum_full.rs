// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    GraphicsMode, Instant, KeyCode as Key, TuiState, checkpoint, click_label, reading_panel,
    reading_reply, support, ui,
};
use vapor_proto::{ThreadPostNode, ViewNode, panel::App};
use vapor_tui::app::panel::Answer;

pub(super) const SKETCH: &str = r#"```vapor-sketch
{"layout":"sketch","id":"meeting","width":740,"height":218,"ariaLabel":"Review the draft before saving it to a session.",
"items":[{"kind":"box","x":44,"y":54,"width":214,"height":90,"copies":2,"text":"Draft"},
{"kind":"arrow","points":[[284,99],[430,99]]},
{"kind":"label","x":356,"y":58,"size":26,"text":"Review"},
{"kind":"pill","x":462,"y":54,"width":245,"height":90,"color":"purple","text":"Notes"}]}
```"#;

fn illustrated() -> (TuiState, Instant) {
    let (mut state, now) = reading_panel(App::Forum);
    load(&mut state, now, SKETCH);
    (state, now)
}

fn load(state: &mut TuiState, now: Instant, body: &str) {
    load_thread(state, now, body, "meeting", "Meeting review");
}

fn load_thread(state: &mut TuiState, now: Instant, body: &str, id: &str, title: &str) {
    let index = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &index,
        Some(Answer::Forum(ViewNode::SectionList {
            sections: vec![
                serde_json::from_value(serde_json::json!({
                    "id":"threads","title":"Threads","items":[{"id":id,"title":title}]
                }))
                .unwrap(),
            ],
        })),
    );
    state.handle_key(Key::Enter);
    let page = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &page,
        Some(Answer::Forum(ViewNode::ThreadView {
            thread_id: id.into(),
            title: title.into(),
            status: "open".into(),
            next: None,
            start: None,
            posts: vec![ThreadPostNode {
                id: "illustration".into(),
                author: "Guide".into(),
                body: body.into(),
                created_at_secs: 1,
                badge: None,
            }],
        })),
    );
}

// spec[verify forum.page.diagrams] spec[verify ui.terminal.reflow]
#[test]
fn inspect_a_sketch_without_leaving_or_editing_the_session() {
    let (mut state, now) = illustrated();
    state.set_terminal_width(30);
    state.draft = "Saved draft".into();
    let original = checkpoint(&state, 30, "forum-full-start.svg");
    assert!(
        original.contains("f Full") && original.contains("Meeting review"),
        "{original}"
    );
    state.handle_key(Key::Char('f'));
    let compact = checkpoint(&state, 30, "forum-full-description.svg");
    assert!(
        compact.contains("Review the draft")
            && compact.contains("Tab Source")
            && compact.contains("Esc Back")
            && compact.contains("q Quit")
            && !compact.contains("items"),
        "{compact}"
    );
    for key in [
        Key::Char('i'),
        Key::Char('x'),
        Key::F(2),
        Key::Char('/'),
        Key::Char('v'),
        Key::Enter,
    ] {
        assert!(state.handle_key(key).is_none());
    }
    state.paste_reading("Never insert this");
    state.set_terminal_width(128);
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let picture = support::sized_surface(128, 38, "forum-full-picture.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        picture.contains("Draft")
            && picture.contains("Notes")
            && picture.contains('→')
            && !picture.contains("Reply to session"),
        "{picture}"
    );
    assert!(ui::render_kitty_overlay(&state, ratatui::layout::Rect::new(0, 0, 128, 38)).is_none());
    state.handle_key(Key::Tab);
    let code = checkpoint(&state, 128, "forum-full-source.svg");
    assert!(
        code.contains("vapor-sketch") && code.contains("items") && code.contains("Tab View"),
        "{code}"
    );
    state.set_terminal_width(30);
    state.graphics_mode = GraphicsMode::UnicodeTruecolor;
    let top = support::sized_surface(30, 13, "forum-full-source-top.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        top.contains("Meeting review") && top.contains("↑↓") && !top.contains("Notes"),
        "{top}"
    );
    state.handle_key(Key::End);
    let end = support::sized_surface(30, 13, "forum-full-end.svg", |f| ui::draw_frame(f, &state));
    assert!(
        end.contains("Notes") && !end.contains("Meeting review"),
        "{end}"
    );
    click_label(&mut state, &end, "Tab View");
    assert_eq!(checkpoint(&state, 30, "forum-full-reading.svg"), compact);
    state.handle_key(Key::Esc);
    assert_eq!(checkpoint(&state, 30, "forum-full-back.svg"), original);
    assert_eq!(state.draft, "Saved draft");
    assert!(state.panel_request(now, true).is_none());
}

#[test]
fn a_button_belongs_to_one_visible_page_and_withdrawal_closes_the_reader() {
    let (mut state, now) = illustrated();
    state.set_terminal_width(128);
    let original = checkpoint(&state, 128, "forum-full-pinned.svg");
    assert!(
        original.contains("f Full")
            && original.contains("Meeting review")
            && !original.contains("Notes"),
        "{original}"
    );
    state.handle_key(Key::Esc);
    load(&mut state, now, SKETCH);
    click_label(&mut state, &original, "f Full");
    assert_eq!(checkpoint(&state, 128, "forum-full-replaced.svg"), original);
    click_label(&mut state, &original, "f Full");
    let opened = checkpoint(&state, 128, "forum-full-reopened.svg");
    assert!(
        opened.contains("Tab Source") && !opened.contains("Reply to session"),
        "{opened}"
    );
    assert!(state.panel_request(now, false).is_none());
    click_label(&mut state, &opened, "Tab Source");
    let closed = checkpoint(&state, 128, "forum-full-withdrawn.svg");
    assert!(
        closed.contains("Reply to session")
            && !closed.contains("Tab Source")
            && !closed.contains("Meeting review")
            && !closed.contains("vapor-sketch"),
        "{closed}"
    );
}

// spec[verify library.reader.open] spec[verify library.reader.chip]
#[test]
fn full_page_citations_follow_only_the_current_reading_and_survive_a_lost_read() {
    let (mut state, now) = reading_panel(App::Forum);
    state.set_terminal_width(30);
    let body = format!(
        "{SKETCH}\n\n[Trip](vapor://library/11111111111111111111111111111111) [Guide](vapor://library/22222222222222222222222222222222)"
    );
    load(&mut state, now, &body);
    let pinned = checkpoint(&state, 30, "forum-links-pinned.svg");
    click_label(&mut state, &pinned, "f Full");
    let first = checkpoint(&state, 30, "forum-links-first.svg");
    assert!(
        first.contains("l Links · Trip")
            && first.contains("F7 next")
            && first.contains("Review the draft"),
        "{first}"
    );
    state.handle_key(Key::F(7));
    click_label(&mut state, &first, "l Links");
    assert!(state.panel_request(now, true).is_none());
    let next = checkpoint(&state, 30, "forum-links-next.svg");
    assert!(next.contains("l Links · Guide"), "{next}");
    state.handle_key(Key::Tab);
    click_label(&mut state, &next, "l Links");
    let code = checkpoint(&state, 30, "forum-links-code.svg");
    assert!(
        code.contains("Tab View") && !code.contains("l Links") && !code.contains("F7 next"),
        "{code}"
    );
    state.handle_key(Key::F(7));
    state.handle_key(Key::Char('l'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Key::Tab);
    state.set_terminal_width(128);
    let wide = checkpoint(&state, 128, "forum-links-wide.svg");
    assert!(
        wide.contains("l Links · Guide") && wide.contains("Draft") && wide.contains("Notes"),
        "{wide}"
    );
    click_label(&mut state, &wide, "l Links");
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "22222222222222222222222222222222");
        Some(serde_json::json!({
            "id":"11111111111111111111111111111111","url":"https://example.org/trip",
            "title":"Unrelated article","format":"article","markdown":"Private contents",
            "summary":"","kept":true,"revision":1
        }))
    });
    assert!(super::chapter_frame_at(&state, 128).contains("b Back"));
    for c in ['i', 'x'] {
        assert_eq!(state.handle_key(Key::Char(c)), None);
    }
    let missing = checkpoint(&state, 128, "forum-links-missing.svg");
    assert!(
        missing.contains("Unavailable")
            && missing.contains("b Back")
            && !missing.contains("i Reply")
            && !missing.contains("Private contents"),
        "{missing}"
    );
    click_label(&mut state, &missing, "b Back");
    assert_eq!(checkpoint(&state, 128, "forum-links-return.svg"), wide);
    state.handle_key(Key::Char('l'));
    let pending = state.panel_request(now, true).unwrap();
    let vapor_tui::app::panel::Request::Reader(q) = &*pending else {
        panic!()
    };
    let old = q
        .answer(
            &serde_json::to_vec(&serde_json::json!({
                "id":"22222222222222222222222222222222", "url":"https://example.org/guide",
                "title":"Guide","format":"article","markdown":"Private contents",
                "summary":"","kept":true,"revision":1
            }))
            .unwrap(),
        )
        .unwrap();
    assert!(state.panel_request(now, false).is_none());
    state.finish_panel(&pending, Some(Answer::Reader(old)));
    let withdrawn = checkpoint(&state, 128, "forum-links-withdrawn.svg");
    assert!(
        withdrawn.contains("Reply to session")
            && !withdrawn.contains("Private contents")
            && !withdrawn.contains("Meeting review")
            && !withdrawn.contains("b Back"),
        "{withdrawn}"
    );
}

const IMAGE: &str = r#"```vapor-image
{"file":"f_g2qcmbzc248wrna0vt0x58xjnn","sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93","mime":"image/png","bytes":69,"alt":"A red square marks the quiet cove."}
```"#;

#[test]
fn approving_a_painted_image_cannot_follow_a_new_wrapper_or_account() {
    use vapor_tui::app::panel::Request;

    for replace in [
        "host", "provider", "wrapper", "account", "started", "native",
    ] {
        let (mut state, now) = reading_panel(App::Forum);
        load_thread(&mut state, now, IMAGE, "harbor", "Harbor walk");
        assert!(super::chapter_frame_at(&state, 128).contains("f Full"));
        state.handle_key(Key::Char('f'));
        assert!(super::chapter_frame_at(&state, 128).contains("i Image"));
        state.handle_key(Key::Char('i'));
        assert!(super::chapter_frame_at(&state, 128).contains("Enter Read PNG"));
        let mut task = state.selected_task().unwrap().clone();
        match replace {
            "host" => task.host_id = Some(vapor_proto::HostId("other".into())),
            "provider" => task.provider = vapor_proto::ProviderKind::Claude,
            "wrapper" => task.session_id = Some(vapor_proto::SessionId("new".into())),
            "account" => task.account_id = Some(vapor_proto::AccountId("new".into())),
            "started" => task.created_at_secs += 1,
            _ => {
                task.facets
                    .insert(vapor_proto::NATIVE_SESSION_FACET.into(), "other".into());
            }
        }
        state.update_tasks(vec![task]);
        state.handle_key(Key::Enter);
        assert!(
            !matches!(
                state.panel_request(now, true).as_deref(),
                Some(Request::ForumImage(_))
            ),
            "{replace}"
        );
        assert!(
            !super::chapter_frame_at(&state, 128).contains("Enter Read PNG"),
            "{replace}"
        );
    }
}

// spec[verify forum.page.rich] spec[verify library.reader.markdown]
#[test]
fn review_only_the_selected_forum_image_and_return_to_the_same_saved_passage() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use vapor_tui::app::panel::Request;

    fn narrow(state: &TuiState) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 22)).unwrap();
        terminal.draw(|frame| ui::draw_frame(frame, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(30)
            .map(|row| {
                let mut text = row.iter().map(|c| c.symbol()).collect::<String>();
                text.push('\n');
                text
            })
            .collect()
    }
    let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4zyAIAAMSARFS3YtOAAAAAElFTkSuQmCC").unwrap();
    let first = IMAGE
        .replace("f_g2q", "f_02q")
        .replace("A red square marks the quiet cove.", "Trail marker.");
    let map = SKETCH
        .replace(
            "Review the draft before saving it to a session.",
            "Take the footpath from Camp to Cove.",
        )
        .replace("meeting", "harbor")
        .replace("Draft", "Camp")
        .replace("Review", "Walk")
        .replace("Notes", "Cove");
    let body = format!(
        "# Quiet cove\n\n**Low tide** at the *harbor*.\n\n{map}\n\n{first}\n\n{IMAGE}\n\n[Guide](vapor://library/22222222222222222222222222222222)"
    );
    let (mut state, now) = reading_panel(App::Forum);
    state.draft = "Keep this message".into();
    state.set_terminal_width(30);
    load_thread(&mut state, now, &body, "harbor", "Harbor walk");
    let pinned = narrow(&state);
    click_label(&mut state, &pinned, "f Full");
    let page = checkpoint(&state, 30, "forum-image-page.svg");
    assert!(
        page.contains("i Image 1/2")
            && page.contains("F8 next")
            && page.contains("Low tide")
            && page.contains("Drawing")
            && page.contains("footpath")
            && page.contains("Trail marker")
            && page.contains("l Links · Guide")
            && !page.contains("sha256"),
        "{page}"
    );
    assert!(state.panel_request(now, true).is_none());
    let wide = support::sized_surface(110, 34, "forum-image-sketch.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        wide.contains("Camp")
            && wide.contains("Walk")
            && wide.contains("Cove")
            && wide.contains('→')
            && wide.contains("×2")
            && wide.contains("Tab Source")
            && wide.contains("i Image 1/2")
            && !wide.contains("ariaLabel"),
        "{wide}"
    );
    assert_eq!(narrow(&state), page);
    state.handle_key(Key::F(8));
    click_label(&mut state, &page, "i Image");
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    let selected = checkpoint(&state, 30, "forum-image-selected.svg");
    assert!(selected.contains("i Image 2/2"), "{selected}");
    state.handle_key(Key::Tab);
    let code = narrow(&state);
    assert!(code.contains("Tab View") && !code.contains("i Image"));
    state.handle_key(Key::Char('i'));
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Key::Tab);
    assert_eq!(narrow(&state), selected);
    state.handle_key(Key::Char('i'));
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    let tiny = support::sized_surface(19, 5, "forum-image-tiny.svg", |f| ui::draw_frame(f, &state));
    assert!(tiny.contains("Enlarge to review") && !tiny.contains("Enter"));
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    let short = support::sized_surface(30, 7, "forum-image-digest.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        short.contains("SHA256") && short.contains("↓ Review details") && !short.contains("Enter"),
        "{short}"
    );
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Key::End);
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    let review = checkpoint(&state, 30, "forum-image-review.svg");
    assert!(
        review
            .split_whitespace()
            .collect::<String>()
            .contains("cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93"),
        "{review}"
    );
    assert!(
        review.contains("Image 2/2")
            && review.contains("PNG · 69 bytes")
            && review.contains("f_g2qcmbzc248wrna0vt0x58xjnn")
            && review
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains("quiet cove")
            && review.contains("Enter Read PNG"),
        "{review}"
    );
    state.handle_key(Key::Esc);
    click_label(&mut state, &review, "Enter Read PNG");
    assert!(state.panel_request(now, true).is_none());
    assert_eq!(narrow(&state), selected);
    state.handle_key(Key::Char('i'));
    assert_eq!(narrow(&state), review);
    click_label(&mut state, &review, "Enter Read PNG");
    let old = state.panel_request(now, true).unwrap();
    let Request::ForumImage(q) = &*old else {
        panic!()
    };
    let mut expected = serde_json::json!({
        "host": "studio", "task": "shared", "session": "wrapper", "provider":"codex",
        "created_at_secs":12, "file":"f_g2qcmbzc248wrna0vt0x58xjnn",
        "sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93",
        "mime":"image/png", "bytes":69
    });
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&q.post(None).unwrap()).unwrap(),
        expected
    );
    expected["index"] = 0.into();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&q.post(Some(0)).unwrap()).unwrap(),
        expected
    );
    let mut changed = png.clone();
    changed[45] ^= 1;
    assert!(q.answer(&changed).is_none() && q.answer(&png[1..]).is_none());
    let waiting = checkpoint(&state, 30, "forum-image-loading.svg");
    assert!(waiting.contains("Reading image") && !waiting.contains("Enter"));
    state.handle_key(Key::Esc);
    assert_eq!(narrow(&state), selected);
    state.handle_key(Key::Char('i'));
    assert_eq!(narrow(&state), review);
    state.handle_key(Key::Enter);
    let later = state.panel_request(now, true).unwrap();
    assert_ne!(old, later);
    state.finish_panel(&old, Some(Answer::ForumImage(q.answer(&png).unwrap())));
    assert_eq!(narrow(&state), waiting);
    state.finish_panel(&later, Some(Answer::ForumImage(q.answer(&png).unwrap())));
    let failed = checkpoint(&state, 30, "forum-image-denied.svg");
    assert!(
        failed.contains("Image unavailable") && failed.contains("r Review"),
        "{failed}"
    );
    state.handle_key(Key::Char('r'));
    state.handle_key(Key::Enter);
    assert!(state.panel_request(now, true).is_none());
    assert_eq!(narrow(&state), review);
    state.handle_key(Key::Enter);
    let current = state.panel_request(now, true).unwrap();
    let Request::ForumImage(q) = &*current else {
        panic!()
    };
    state.finish_panel(&current, Some(Answer::ForumImage(q.answer(&png).unwrap())));
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let picture = checkpoint(&state, 30, "forum-image-open.svg");
    let area = ratatui::layout::Rect::new(0, 0, 30, 22);
    assert!(
        picture.contains("A red square") && ui::render_kitty_overlay(&state, area).is_some(),
        "{picture}"
    );
    state.handle_key(Key::Esc);
    assert_eq!(checkpoint(&state, 30, "forum-image-return.svg"), selected);
    assert!(ui::render_kitty_overlay(&state, area).is_none());
    state.handle_key(Key::Char('l'));
    reading_reply(&mut state, now, "/v1/links/read", |request| {
        assert_eq!(request["id"], "22222222222222222222222222222222");
        Some(serde_json::json!({
            "id":request["id"],"url":"https://example.org/guide",
            "title":"Guide","format":"article","markdown":"## Low tide\n\n**Walk** to the *quiet cove*.",
            "summary":"","kept":true,"revision":1
        }))
    });
    let article = checkpoint(&state, 30, "forum-image-link.svg");
    assert!(
        article.contains("Low tide")
            && article.contains("quiet cove")
            && !article.contains("**Walk**"),
        "{article}"
    );
    state.handle_key(Key::Char('b'));
    assert_eq!(narrow(&state), selected);
    state.handle_key(Key::Char('i'));
    assert_eq!(narrow(&state), review);
    state.handle_key(Key::Enter);
    let lost = state.panel_request(now, true).unwrap();
    let Request::ForumImage(q) = &*lost else {
        panic!()
    };
    assert!(state.panel_request(now, false).is_none());
    state.finish_panel(&lost, Some(Answer::ForumImage(q.answer(&png).unwrap())));
    let closed = checkpoint(&state, 30, "forum-image-closed.svg");
    assert!(
        !closed.contains("Image 2/2")
            && !closed.contains("quiet cove")
            && ui::render_kitty_overlay(&state, area).is_none()
    );
    assert_eq!(state.draft, "Keep this message");
}
