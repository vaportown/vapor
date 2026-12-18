// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::support::sized_surface;
use crossterm::event::{
    Event, KeyCode as Key, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};
use vapor_tui::directory::{Action, Content, Kind, Page, Request, Response, Row, Viewer};

fn key(viewer: &mut Viewer, key: Key) -> Action {
    viewer.event(Event::Key(key.into()))
}

fn click(viewer: &mut Viewer, row: u16) -> Action {
    viewer.event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row,
        modifiers: KeyModifiers::empty(),
    }))
}

fn ask(action: Action, expected: Request) {
    assert!(matches!(action,Action::Send(req) if req == expected));
}

fn list(handle: &str) -> Request {
    Request::List {
        handle: handle.into(),
        after: None,
    }
}

fn file(id: &str, name: &str, mime: &str) -> Row {
    Row {
        handle: id.into(),
        name: name.into(),
        kind: Kind::File {
            mime: mime.into(),
            bytes: 31,
            sha256: "a".repeat(64),
        },
    }
}

fn root() -> Page {
    Page {
        handle: "root".into(),
        name: "Selected folder".into(),
        parent: None,
        entries: vec![
            Row {
                handle: "sub".into(),
                name: "Drafts".into(),
                kind: Kind::Folder,
            },
            file("png", "sample.png", "image/png"),
        ],
        next: None,
        limited: false,
    }
}

fn drafts() -> Page {
    Page {
        handle: "sub".into(),
        name: "Drafts".into(),
        parent: Some("root".into()),
        entries: vec![file("note", "note.md", "text/markdown")],
        next: None,
        limited: false,
    }
}

fn paint(viewer: &mut Viewer, width: u16) {
    Terminal::new(TestBackend::new(width, 8))
        .unwrap()
        .draw(|f| viewer.draw(f, false))
        .unwrap();
}

fn sample() -> Content {
    let mut pixels = tiny_skia::Pixmap::new(32, 20).unwrap();
    for (index, pixel) in pixels.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((index % 32) as i32, (index / 32) as i32);
        let [r, g, b] = if y >= 9 + (x - 19).abs() / 2 {
            [31, 73, 111]
        } else if y >= 6 + (x - 9).abs() / 2 {
            [88, 138, 168]
        } else if (x - 23).pow(2) + (y - 5).pow(2) <= 12 {
            [247, 149, 73]
        } else {
            [226, 227, 205]
        };
        *pixel = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap();
    }
    Content::decode("image/png", &pixels.encode_png().unwrap()).unwrap()
}

// spec[verify files.preview.directory]
#[test]
fn browse_a_folder_read_a_note_return_to_the_top_and_lose_access() {
    let mut view = Viewer::default();
    ask(view.open(), Request::Open);
    view.receive(Response::Page(root()));
    assert!(matches!(key(&mut view, Key::Enter), Action::None));
    let top = sized_surface(30, 8, "directory-root.svg", |f| view.draw(f, false));
    for word in [
        "Selected folder",
        "Drafts",
        "sample.png",
        "Read only",
        "Enter Open",
        "q Quit",
        "Esc Close",
    ] {
        assert!(top.contains(word), "{top}");
    }
    assert!(matches!(
        view.event(Event::Paste("q\n../".into())),
        Action::None
    ));
    ask(key(&mut view, Key::Enter), list("sub"));
    assert!(matches!(click(&mut view, 2), Action::None));
    view.receive(Response::Page(drafts()));
    let sub = sized_surface(128, 10, "directory-drafts.svg", |f| view.draw(f, false));
    assert!(
        sub.contains("note.md") && sub.contains("text/markdown") && sub.contains("Esc Back"),
        "{sub}"
    );
    ask(key(&mut view, Key::Enter), Request::Preview("note".into()));
    view.receive(Response::Preview {
        handle: "note".into(),
        content: Content::decode("text/markdown", b"# Sample\n\nKeep the blue cover.\n").unwrap(),
    });
    let text = sized_surface(30, 8, "directory-preview.svg", |f| view.draw(f, false));
    assert!(
        text.contains("Keep the blue cover.")
            && text.contains("Esc Back")
            && !text.contains("Enter Open"),
        "{text}"
    );
    ask(key(&mut view, Key::Esc), list("sub"));
    view.receive(Response::Page(drafts()));
    paint(&mut view, 30);
    ask(key(&mut view, Key::Esc), list("root"));
    view.receive(Response::Page(root()));
    paint(&mut view, 30);
    assert!(matches!(key(&mut view, Key::Down), Action::Draw));
    assert!(matches!(click(&mut view, 1), Action::None));
    let back = sized_surface(128, 9, "directory-return.svg", |f| view.draw(f, false));
    assert!(
        back.lines()
            .any(|line| line.starts_with('›') && line.contains("sample.png")),
        "{back}"
    );
    ask(click(&mut view, 2), Request::Preview("png".into()));
    view.receive(Response::Preview {
        handle: "png".into(),
        content: sample(),
    });
    let preview = sized_surface(30, 14, "directory-image.svg", |f| view.draw(f, false));
    assert!(
        preview.contains("sample.png") && preview.contains("▀") && preview.contains("Esc Back"),
        "{preview}"
    );
    view.event(Event::FocusLost);
    let hidden = sized_surface(30, 8, "directory-hidden.svg", |f| view.draw(f, false));
    assert!(
        hidden.contains("Preview hidden") && !hidden.contains("sample") && !hidden.contains("▀")
    );
    ask(view.event(Event::FocusGained), Request::Check("png".into()));
    view.withdraw();
    view.receive(Response::Current("png".into()));
    let ended = sized_surface(30, 8, "directory-ended.svg", |f| view.draw(f, false));
    assert!(
        ended.contains("Folder unavailable")
            && ended.contains("Select the folder again.")
            && !ended.contains("sample")
    );
    assert!(matches!(key(&mut view, Key::Esc), Action::Close));
}

// spec[verify files.preview.directory]
#[test]
fn page_cursor_selection_resize_and_wrong_parent_are_bound_to_the_painted_rows() {
    let mut view = Viewer::default();
    let mut page = root();
    page.entries = (1..=16)
        .map(|n| file(&n.to_string(), &format!("Note {n}.txt"), "text/plain"))
        .collect();
    page.next = Some("16".into());
    view.open();
    view.receive(Response::Page(page.clone()));
    paint(&mut view, 30);
    key(&mut view, Key::End);
    paint(&mut view, 30);
    ask(
        key(&mut view, Key::PageDown),
        Request::List {
            handle: "root".into(),
            after: Some("16".into()),
        },
    );
    view.receive(Response::Page(Page {
        entries: vec![file("17", "Note 17.txt", "text/plain")],
        next: None,
        ..root()
    }));
    let later = sized_surface(30, 9, "directory-page.svg", |f| view.draw(f, false));
    assert!(
        later.contains("Note 17.txt") && later.contains("PgUp Back"),
        "{later}"
    );
    ask(key(&mut view, Key::PageUp), list("root"));
    view.receive(Response::Page(page));
    paint(&mut view, 128);
    view.event(Event::Resize(30, 8));
    assert!(matches!(click(&mut view, 1), Action::None));
    paint(&mut view, 30);
    ask(key(&mut view, Key::Enter), Request::Preview("16".into()));
    view.receive(Response::Preview {
        handle: "17".into(),
        content: sample(),
    });
    assert!(matches!(view.check(), Action::None));

    let mut view = Viewer::default();
    view.open();
    view.receive(Response::Page(root()));
    paint(&mut view, 128);
    ask(click(&mut view, 1), list("sub"));
    view.receive(Response::Page(Page {
        parent: Some("elsewhere".into()),
        ..drafts()
    }));
    assert!(matches!(view.check(), Action::None));
}

#[test]
fn background_access_checks_do_not_eat_navigation_or_redisplay_an_old_visit() {
    let mut view = Viewer::default();
    view.open();
    view.receive(Response::Page(root()));
    paint(&mut view, 30);
    ask(view.check(), Request::Check("root".into()));
    ask(key(&mut view, Key::Enter), list("sub"));
    view.receive(Response::Current("root".into()));
    view.receive(Response::Page(drafts()));
    paint(&mut view, 30);
    ask(view.check(), Request::Check("sub".into()));
    view.event(Event::FocusLost);
    view.event(Event::FocusGained);
    view.receive(Response::Current("sub".into()));
    paint(&mut view, 30);
    assert!(matches!(key(&mut view, Key::Enter), Action::None));
    ask(view.check(), Request::Check("sub".into()));
    view.receive(Response::Current("sub".into()));
    paint(&mut view, 30);
    ask(key(&mut view, Key::Enter), Request::Preview("note".into()));
}
