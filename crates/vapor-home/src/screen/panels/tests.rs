// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::{paint::Canvas, sample, theme::Theme};
use vapor_proto::views::{Document, Row, Submission};

fn document(choices: bool) -> Document {
    let layout = if choices {
        Layout::Choices
    } else {
        Layout::Compare {
            unit: "KiB".into(),
            above: 200,
        }
    };
    let rows = [
        ("guide", "Guide", Some(210)),
        ("home", "首頁 👩‍🚀", Some(0)),
        ("search", "Search", None),
    ]
    .into_iter()
    .map(|(id, label, value)| Row {
        id: id.into(),
        label: label.into(),
        note: "Notes stay in the reader".into(),
        current: if choices { None } else { value },
        previous: (!choices).then_some(103),
    })
    .collect();
    Document {
        version: 1,
        title: "Pages".into(),
        result: "Build 42".into(),
        rows,
        layout,
    }
}

fn item(choices: bool) -> View {
    view(document(choices))
}

fn view(document: Document) -> View {
    let mut v = View::default();
    v.submit(
        "writer",
        Submission {
            base: 0,
            publish: false,
            document,
        },
        sample::NOW,
    )
    .unwrap();
    v
}

fn screen(cols: u16, rows: u16, view: &View) -> Screen {
    let mut s = Screen::new(parts(), None, None);
    let mut home = sample::busy();
    home.views.push(
        view.card(Subject::Mission(home.missions[0].id.clone()))
            .unwrap(),
    );
    s.clock(sample::NOW, 0);
    s.resize(cols, rows);
    s.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 1);
    s.learned(1);
    s.frame();
    s
}

/// A view, open at these notes about one of its rows.
pub(in crate::screen) fn notes(cols: u16, words: &str) -> Screen {
    let mut document = document(false);
    document
        .rows
        .iter_mut()
        .for_each(|row| row.note = words.into());
    let mut view = view(document);
    let mut s = screen(cols, 40, &view);
    open(&mut s, &mut view);
    tap(&mut s, "row/search");
    s
}

fn draw(s: &mut Screen) -> String {
    let rows = s.rows;
    Canvas::new(s.frame(), rows, &Theme::default()).grid.text()
}

fn send(s: &mut Screen, i: Input) {
    s.frame();
    s.input(i, s.ms + HOLD + 2);
    s.frame();
}

fn shortcut(s: &mut Screen) {
    send(
        s,
        Input::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char('t'))
        }),
    );
}

fn spot(s: &mut Screen, name: &str) -> Option<Input> {
    let rows = s.rows;
    let f = s.frame();
    for row in 0..rows {
        for col in 0..f.cols {
            if targets::hit(f, col, row).is_some_and(|h| h.tap.0 == name) {
                return Some(Input::Tap { col, row });
            }
        }
    }
    None
}

fn tap(s: &mut Screen, key: &str) {
    for _ in 0..12 {
        if let Some(input) = spot(s, key) {
            send(s, input);
            return;
        }
        let Some(next) = spot(s, "next") else { break };
        send(s, next);
    }
    let text = draw(s);
    panic!("No {key} at {}x{}\n{text}", s.cols, s.rows);
}

fn request(s: &mut Screen) -> Option<(u64, Option<(u64, Edit)>)> {
    s.effects().into_iter().find_map(|e| match e {
        Effect::Ask(n, HomeRequest::View { subject, edit }) => {
            assert_eq!(subject, s.home.views[0].subject);
            Some((n, edit))
        }
        _ => None,
    })
}

fn respond(s: &mut Screen, v: &mut View) {
    let Some((n, edit)) = request(s) else {
        panic!("No request\n{}", draw(s))
    };
    assert!(s.ephemeral(n));
    if let Some((base, edit)) = edit {
        v.edit(base, edit).unwrap();
    }
    s.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::View {
                item: Box::new(v.clone()),
            },
        ),
        s.ms + 1,
    );
    update(s, v);
    s.frame();
}

fn update(s: &mut Screen, v: &View) {
    let mut h = s.home.clone();
    h.version += 1;
    h.views = v.card(h.views[0].subject.clone()).into_iter().collect();
    s.daemon(FromDaemon::Event(HomeEvent::All(Box::new(h))), s.ms + 1);
    s.frame();
}

fn open(s: &mut Screen, v: &mut View) {
    let id = s.home.views[0].subject.key();
    shortcut(s);
    tap(s, &format!("open/{id}"));
    respond(s, v);
}

// [screen.widths]
#[test]
fn views_work_by_touch_across_a_resize_without_changing_a_draft() {
    for (cols, rows) in [
        (27, 12),
        (40, 24),
        (50, 18),
        (58, 30),
        (80, 24),
        (92, 30),
        (108, 35),
        (144, 40),
        (219, 44),
    ] {
        let mut view = item(false);
        let mut s = screen(cols, rows, &view);
        send(&mut s, Input::Paste("keep this draft".into()));
        let draft = s.saved_parts()["prompt"].clone();
        assert!(draft.to_string().contains("keep this draft"));
        let id = s.home.views[0].subject.key();
        if cols <= 50 {
            tap(&mut s, "usage");
            tap(&mut s, "views.list");
            tap(&mut s, &format!("open/{id}"));
            respond(&mut s, &mut view);
        } else {
            open(&mut s, &mut view);
        }
        if cols == 27 {
            let text = draw(&mut s);
            assert!(
                text.contains("1 >200 KiB · 1 missing") && text.contains("4 need you"),
                "{text}"
            );
        }
        tap(&mut s, "accept");
        respond(&mut s, &mut view);
        assert!(view.active.is_some());
        tap(&mut s, "pin");
        respond(&mut s, &mut view);
        assert!(view.pinned);
        tap(&mut s, "edit");
        tap(&mut s, "more");
        s.resize(88, 22);
        assert!(draw(&mut s).contains("201"));
        tap(&mut s, "save");
        respond(&mut s, &mut view);
        assert_eq!(view.prefs.above, Some(201));
        tap(&mut s, "undo");
        respond(&mut s, &mut view);
        assert_eq!(view.prefs.above, Some(200));
        tap(&mut s, "row/search");
        assert!(draw(&mut s).contains("missing"));
        assert!(draw(&mut s).contains("Notes stay"));
        tap(&mut s, "back");
        tap(&mut s, "back");
        tap(&mut s, "back");
        assert!(s.panel.is_none());
        assert_eq!(s.saved_parts()["prompt"], draft);
        assert!(s.save(None).home.unwrap().views.is_empty());
    }
}

#[test]
fn choice_and_focus_survive_a_refresh_and_an_old_reply_cannot_open_a_page() {
    let mut v = item(true);
    v.edit(1, Edit::Accept).unwrap();
    let mut s = screen(58, 30, &v);
    shortcut(&mut s);
    send(&mut s, Input::Key(Key::plain(Code::Enter)));
    let (late, _) = request(&mut s).unwrap();
    shortcut(&mut s);
    open(&mut s, &mut v);
    tap(&mut s, "row/home");
    tap(&mut s, "keep");
    respond(&mut s, &mut v);
    let mut next = document(true);
    next.rows.reverse();
    next.rows[1].label = "Updated".into();
    v.submit(
        "writer",
        Submission {
            base: v.revision,
            publish: true,
            document: next,
        },
        sample::NOW + 1,
    )
    .unwrap();
    update(&mut s, &v);
    respond(&mut s, &mut v);
    s.daemon(
        FromDaemon::Reply(
            late,
            HomeReply::View {
                item: Box::default(),
            },
        ),
        s.ms + 1,
    );
    let text = draw(&mut s);
    assert!(
        text.contains("Updated") && text.contains("Unmark choice"),
        "{text}"
    );
    tap(&mut s, "back");
    assert_eq!(s.panel.as_ref().unwrap().selected, "row/home");
    tap(&mut s, "remove");
    tap(&mut s, "back");
    assert!(request(&mut s).is_none());
    tap(&mut s, "remove");
    tap(&mut s, "confirm");
    respond(&mut s, &mut v);
    assert!(draw(&mut s).contains("No views"));
}

#[test]
fn stale_review_and_offline_input_cannot_commit_or_leak_to_the_prompt() {
    let mut v = item(false);
    v.edit(1, Edit::Accept).unwrap();
    let mut s = screen(40, 24, &v);
    open(&mut s, &mut v);
    tap(&mut s, "edit");
    send(&mut s, Input::Key(Key::plain(Code::Char('4'))));
    let mut next = document(false);
    next.result = "Build 43".into();
    v.submit(
        "writer",
        Submission {
            base: v.revision,
            publish: true,
            document: next,
        },
        sample::NOW + 1,
    )
    .unwrap();
    let save = spot(&mut s, "save").unwrap();
    update(&mut s, &v);
    s.input(save, s.ms + 1);
    assert!(draw(&mut s).contains("changed"));
    assert!(request(&mut s).is_none());
    tap(&mut s, "reload");
    respond(&mut s, &mut v);
    let refreshed = draw(&mut s);
    assert!(
        refreshed.contains("Build 43") && refreshed.contains("Limit  4"),
        "{refreshed}"
    );
    assert_eq!(v.prefs.above, Some(200));
    tap(&mut s, "back");
    s.daemon(
        FromDaemon::Offline {
            words: "back soon".into(),
            stuck: true,
        },
        s.ms + 2,
    );
    tap(&mut s, "pin");
    assert!(request(&mut s).is_none());
    assert!(draw(&mut s).contains("Offline"));
}

#[test]
fn author_preview_uses_the_allocated_column_and_text_for_every_value() {
    for cols in [1, 27, 40, 51, 58, 80, 91, 92, 108, 144, 218, 219, 240] {
        let preview = crate::views::preview(&document(false), cols, 30);
        let c = Columns::of(cols);
        assert_eq!(preview.panel_width, c.side.unwrap_or(c.main).width);
        if cols >= 92 {
            assert!(
                preview.text.contains("missing")
                    && preview.text.contains("210")
                    && preview.text.contains("→ 0"),
                "{}",
                preview.text
            );
        }
        assert!(!preview.text.contains("Notes stay"));
        let detail = crate::views::conversation_preview(&document(false), cols, 30);
        assert_eq!(detail.panel_width, c.side.unwrap_or(c.main).width);
        if cols >= 27 {
            assert_eq!(detail.inline_items, 3);
            assert!(detail.text.contains("missing"));
        }
    }
}

#[test]
fn the_same_reader_handles_split_terminal_taps_and_kitty_bars() {
    use crate::{
        keys::Parser,
        theme::{Colors, Rgb},
    };
    let mut view = item(false);
    view.edit(1, Edit::Accept).unwrap();
    let mut screen = screen(40, 24, &view);
    let mut parser = Parser::default();
    let mut keys = Vec::new();
    parser.feed(b"\x14", &mut keys);
    for key in keys.drain(..) {
        send(&mut screen, key);
    }
    let id = screen.home.views[0].subject.key();
    let Some(Input::Tap { col, row }) = spot(&mut screen, &format!("open/{id}")) else {
        panic!("{}", draw(&mut screen))
    };
    // The blank line below a narrow row belongs to the same finger target.
    let (x, y) = (col + 1, row + 2);
    let bytes = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
    for b in bytes.bytes() {
        parser.feed(&[b], &mut keys);
    }
    assert_eq!(keys.len(), 2, "the button goes down and up");
    for key in keys.drain(..) {
        send(&mut screen, key);
    }
    respond(&mut screen, &mut view);
    let rich = Theme {
        pictures: true,
        colors: Some(Colors {
            ink: Rgb([230, 230, 230]),
            paper: Rgb([20, 20, 20]),
        }),
        ..Theme::default()
    };
    for (w, h) in [
        (40, 24),
        (91, 30),
        (92, 30),
        (58, 30),
        (144, 40),
        (218, 33),
        (219, 33),
        (40, 24),
    ] {
        screen.resize(w, h);
        let frame = screen.frame();
        let fallback = Canvas::new(frame, h, &Theme::default());
        let kitty = Canvas::new(frame, h, &rich);
        if w >= 80 {
            assert!(!kitty.pictures.is_empty());
        }
        for canvas in [fallback, kitty] {
            let t = canvas.grid.text();
            assert!(
                t.contains("missing") && t.contains("210") && t.contains("KiB"),
                "{t}"
            );
        }
    }
}

#[test]
fn an_inline_panel_never_occupies_another_target() {
    let mut view = item(false);
    view.edit(1, Edit::Accept).unwrap();
    for (w, quiet) in [27, 40, 58, 60, 80, 91, 92, 144, 218, 219, 315]
        .into_iter()
        .flat_map(|w| [(w, true), (w, false)])
    {
        let mut s = screen(w, 40, &view);
        s.home.needs.clear();
        if quiet {
            s.home.recent.clear();
        }
        s.home.views = s
            .home
            .sessions
            .iter()
            .map(|r| view.card(Subject::Session(r.id.clone())).unwrap())
            .collect();
        s.move_to(Which::Sessions);
        s.stale = true;
        s.frame();
        let mut f = s.frame.clone();
        f.rows.retain(|r| !r.key.starts_with(OPEN));
        if w == 315 && quiet {
            assert!(draw(&mut s).contains("View · Pages"));
            assert_eq!(s.frame.rows.len() - f.rows.len(), 5);
        }
        for row in 0..40 {
            for col in 0..w {
                if let Some(hit) = targets::hit(&f, col, row) {
                    assert_eq!(Some(hit), targets::hit(&s.frame, col, row));
                }
            }
        }
    }
}

#[test]
fn a_pinned_layout_copies_only_display_settings_and_needs_an_explicit_save() {
    let mut original = item(false);
    original.edit(1, Edit::Accept).unwrap();
    original.edit(2, Edit::Pin(true)).unwrap();
    let mut prefs = original.prefs.clone();
    prefs.order = Order::Label;
    prefs.above = Some(150);
    prefs.hide_bars = true;
    original.edit(3, Edit::Set(prefs)).unwrap();
    let card = original.card(Subject::Session("design".into())).unwrap();
    assert!(!card.fits(&Layout::Choices));
    assert!(!card.fits(&Layout::Compare {
        unit: "ms".into(),
        above: 150
    }));
    let mut other = item(false);
    other.edit(1, Edit::Accept).unwrap();
    let mut s = screen(58, 30, &other);
    open(&mut s, &mut other);
    let before = s.home.clone();
    let mut next = before.clone();
    next.views.push(card);
    next.version += 1;
    let change = before.change_to(&next).unwrap();
    s.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(change))),
        s.ms + 1,
    );
    tap(&mut s, "edit");
    tap(&mut s, "copy/4/session/design");
    assert!(request(&mut s).is_none());
    tap(&mut s, "save");
    respond(&mut s, &mut other);
    assert_eq!(other.prefs, original.prefs);
    assert!(!other.pinned);
    assert_eq!(other.revision, 3);
}

// [screen.widths] Open from the pinned conversation, including with no hardware keyboard.
#[test]
fn viewing_a_result_preserves_a_reply_in_the_selected_conversation() {
    for (w, h) in [(27, 12), (40, 24), (58, 30), (144, 40)] {
        let mut v = item(false);
        v.edit(1, Edit::Accept).unwrap();
        let mut s = screen(w, h, &v);
        let id = s.home.sessions[0].id.clone();
        let subject = Subject::Session(id.clone());
        let target = format!("{OPEN}{}", subject.key());
        s.home.views = vec![v.card(subject).unwrap()];
        s.read_session(id.clone());
        send(&mut s, Input::Paste("my reply".into()));
        assert!(draw(&mut s).contains("my reply"));
        let Some(touch) = spot(&mut s, &target) else {
            panic!("{}x{} missing view\n{}", w, h, draw(&mut s));
        };
        send(&mut s, touch);
        respond(&mut s, &mut v);
        assert!(draw(&mut s).contains("Pages"));
        s.resize(50, 18);
        tap(&mut s, "back");
        assert_eq!(s.reading_session(), Some(id.as_str()));
        assert!(draw(&mut s).contains("my reply"));
        shortcut(&mut s);
        respond(&mut s, &mut v);
        shortcut(&mut s);
        assert!(draw(&mut s).contains("my reply"));
    }
}
