// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod spaces;
use super::*;
use crate::{GraphicsMode, TuiState, ui};
use Key::{Char, Enter, Esc, Right, Tab};
use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use proptest::prelude::*;
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use std::{fs, path::Path};
use vapor_app_core::InputMode;
use vapor_app_core::local_apps::{AppItem, AppValues};

fn folder() -> tempfile::TempDir {
    tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap()
}

fn state() -> TuiState {
    TuiState::new(
        Default::default(),
        GraphicsMode::KittyGraphics,
        "Rex",
        "Local",
    )
}

fn frame(state: &TuiState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui::draw_frame(f, state)).unwrap();
    let mut screen = String::new();
    for row in terminal.backend().buffer().content.chunks(width.into()) {
        for cell in row {
            screen.push_str(cell.symbol());
        }
        screen.push('\n');
    }
    screen
}

fn keys(state: &mut TuiState, keys: &[Key]) {
    for key in keys {
        assert!(state.handle_key(*key).is_none());
        state.wait_for_apps();
    }
}

fn enter(state: &mut TuiState, text: &str) {
    state.apps.as_mut().unwrap().paste(text);
    keys(state, &[Enter]);
}

fn open(folder: &Path, name: &str) -> TuiState {
    let mut state = state().with_local_apps(folder.join(name));
    keys(&mut state, &[Char('6')]);
    state
}

fn app(state: &TuiState) -> &LocalApp {
    state.apps.as_ref().unwrap().current()
}

#[test]
fn opening_apps_leaves_a_responsive_frame_before_accepting_the_reply() {
    let folder = folder();
    let mut state = state().with_local_apps(folder.path().join("local"));
    assert!(state.handle_key(Char('6')).is_none());
    let loading = frame(&state, 30, 12);
    assert!(
        loading.contains("Loading apps") && loading.contains("Esc Back"),
        "{loading}"
    );
    state.handle_key(Char('n'));
    assert!(frame(&state, 30, 12).contains("Loading apps"));
    assert!(state.handle_key(Esc).is_none());
    assert!(state.apps.is_none());
    state.handle_key(Char('6'));
    let mut recorder =
        crate::dictation::VoiceDriver::new(Box::new(|_| panic!("unexpected recorder")));
    let actions = crate::handle_event(
        &mut state,
        &mut recorder,
        Event::Key(crossterm::event::KeyEvent::new(Char('c'), Mods::CONTROL)),
        false,
    );
    assert!(actions.is_empty() && state.should_quit);
    // The test owns a temporary directory. Finish the queued open before drop.
    state.wait_for_apps();
}

#[test]
fn leaving_a_queued_save_discards_its_reply_but_the_next_open_sees_it() {
    let folder = folder();
    let mut state = open(folder.path(), "local");
    keys(&mut state, &[Char('n')]);
    state.apps.as_mut().unwrap().paste("Books");
    assert!(state.handle_key(Enter).is_none());
    let pending = frame(&state, 30, 12);
    assert!(
        pending.contains("Saving changes") && !pending.contains("Books"),
        "{pending}"
    );
    state.handle_key(Esc);
    state.poll_apps();
    assert!(state.apps.is_none());
    keys(&mut state, &[Char('6')]);
    // The old response would take us straight to the app's items.
    assert!(matches!(
        state.apps.as_ref().unwrap().screen,
        Screen::Library
    ));
    assert_eq!(app(&state).view.name, "Books");
}

#[test]
fn layout_groups_and_edits_its_key_even_when_the_design_has_no_fields() {
    let folder = folder();
    let mut state = open(folder.path(), "local");
    keys(&mut state, &[Char('n')]);
    enter(&mut state, "Books");
    let mut library_app = app(&state).clone();
    library_app.view.fields.clear();
    let item = |title: &str, date: &str, tag: &str, favorite| AppItem {
        id: title.to_owned(),
        favorite,
        values: AppValues {
            title: title.to_owned(),
            date: date.to_owned(),
            tag: tag.to_owned(),
            ..Default::default()
        },
    };
    library_app.items = vec![
        item("South", "2026-02-01", "Coast", false),
        item("North", "2026-02-01", "Coast", true),
        item("West", "", "", false),
        item("East", "2026-01-31", "Beach", false),
    ];
    for (layout, group, missing, input, replacement) in [
        (
            AppLayout::Date,
            "2026-02-01",
            "No date",
            "Date",
            "2027-02-01",
        ),
        (AppLayout::Tag, "Coast", "No tag", "Tag", "Mountains"),
        (AppLayout::Author, "You", "", "", ""),
    ] {
        library_app.view.layout = layout;
        let page = state.apps.as_mut().unwrap();
        page.adopt(
            AppsReply {
                revision: 0,
                focus: Some(library_app.id.clone()),
                apps: vec![library_app.clone()],
                file: None,
                review: None,
            },
            false,
        );
        let screen = frame(&state, 50, 20);
        assert!(screen.contains(group), "{screen}");
        let mut form = Form::new(Purpose::Add, Some((app(&state), 0)));
        if layout == AppLayout::Author {
            assert_eq!(form.fields.len(), 1);
            continue;
        }
        assert!(screen.contains(missing), "{screen}");
        let order: Vec<_> = app(&state)
            .items
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(order, ["West", "East", "North", "South"]);
        assert_eq!(form.fields.len(), 2);
        assert_eq!(form.fields[1].0, input);
        form.insert("Sample").unwrap();
        form.select(1);
        form.insert(replacement).unwrap();
        let Command::SaveItem { values, .. } = form.command(Some(app(&state)), 0).unwrap() else {
            panic!("Expected an item");
        };
        assert_eq!(
            if layout == AppLayout::Tag {
                values.tag
            } else {
                values.date
            },
            replacement
        );
        let edit = Form::new(Purpose::EditItem, Some((app(&state), 2)));
        assert_eq!(edit.text(1), group);
    }
}

fn click(state: &mut TuiState, label: &str) {
    let screen = frame(state, 30, 22);
    click_label(state, &screen, label);
}

fn click_label(state: &mut TuiState, screen: &str, label: &str) {
    let (row, column) = screen
        .lines()
        .enumerate()
        .find_map(|(row, text)| {
            let (left, _) = text.split_once(label)?;
            Some((row, unicode_width::UnicodeWidthStr::width(left)))
        })
        .unwrap_or_else(|| panic!("Missing {label} in {screen}"));
    assert!(
        state
            .handle_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: column as u16,
                row: row as u16,
                modifiers: Mods::empty(),
            })
            .is_none()
    );
    state.wait_for_apps();
}

fn wheel(state: &mut TuiState, kind: MouseEventKind) {
    assert!(
        state
            .handle_mouse(MouseEvent {
                kind,
                column: 2,
                row: 4,
                modifiers: Mods::empty(),
            })
            .is_none()
    );
}

#[test]
fn viewport_moves_on_the_first_gesture_and_keeps_card_targets_and_back_positions() {
    let folder = folder();
    let mut t = open(folder.path(), "local");
    keys(&mut t, &[Char('n')]);
    enter(&mut t, "Books");
    keys(&mut t, &[Esc]);
    let base = app(&t).clone();
    let page = t.apps.as_mut().unwrap();
    page.library = (0..40)
        .map(|i| {
            let mut book = base.clone();
            book.id = i.to_string();
            book.view.name = format!("Book {i:02}");
            book
        })
        .collect();
    let book = &mut page.library[2];
    book.view.layout = AppLayout::Cards;
    for i in 0..40 {
        book.items.push(AppItem {
            id: i.to_string(),
            favorite: false,
            values: AppValues {
                title: format!("Item {i:02}"),
                ..Default::default()
            },
        });
        let mut edition = base.view.clone();
        edition.name = format!("Edition {i:02}");
        book.history.push(edition);
    }
    let library = frame(&t, 30, 22);
    keys(&mut t, &[Key::PageDown]);
    let next = frame(&t, 30, 22);
    let overlap = library.matches("Book ").count() - 1;
    assert!(
        next.lines()
            .nth(1)
            .unwrap()
            .contains(&format!("Book {overlap:02}")),
        "{next}"
    );
    keys(&mut t, &[Key::PageUp, Key::Down]);
    assert_eq!(frame(&t, 30, 22), library);
    keys(&mut t, &[Key::Home]);
    wheel(&mut t, MouseEventKind::ScrollDown);
    let scrolled = frame(&t, 30, 22);
    assert!(
        !scrolled.contains("Book 00") && scrolled.contains("Book 01"),
        "{scrolled}"
    );
    click(&mut t, "Book 02");
    let cards = frame(&t, 30, 22);
    let overlap = cards.matches("Item ").count() - 1;
    keys(&mut t, &[Key::PageDown]);
    let next = frame(&t, 30, 22);
    let label = format!("Item {overlap:02}");
    assert!(next.lines().nth(1).unwrap().contains(&label), "{next}");
    click(&mut t, &label);
    keys(&mut t, &[Key::Home, Char('!')]);
    assert!(frame(&t, 30, 22).contains(&format!("!{label}")));
    keys(&mut t, &[Esc, Char('h')]);
    assert!(frame(&t, 30, 22).contains("Edition 00"));
    wheel(&mut t, MouseEventKind::ScrollDown);
    assert!(!frame(&t, 30, 22).contains("Edition 00"));
    keys(&mut t, &[Key::End]);
    assert!(frame(&t, 24, 12).contains("Edition 39"));
    keys(&mut t, &[Esc]);
    assert_eq!(frame(&t, 30, 22), next);
    keys(&mut t, &[Esc]);
    assert_eq!(frame(&t, 30, 22), scrolled);
}

#[test]
fn only_a_local_person_can_open_apps_and_typing_does_not_send_session_keys() {
    let folder = folder();
    let path = folder.path().join("apps");
    let mut state = state();
    assert!(!frame(&state, 80, 22).contains("6 Apps"));
    keys(&mut state, &[Char('6')]);
    assert!(state.apps.is_none());
    let mut state = state.with_local_apps(path.clone());
    state.handle_modified_key(Char('6'), Mods::CONTROL);
    assert!(state.apps.is_none());
    keys(&mut state, &[Char('n'), Char('6')]);
    assert_eq!(state.editor, InputMode::Composer);
    assert_eq!(state.draft, "6");
    keys(&mut state, &[Esc, Char('1')]);
    for width in [30, 54, 64, 80] {
        let screen = frame(&state, width, 22);
        assert!(screen.contains("6 Apps"), "{screen}");
    }
    assert!(!path.exists());
    click(&mut state, "6 Apps");
    assert!(path.exists());
    assert!(!state.showing_sessions());
    assert!(ui::render_kitty_overlay(&state, Rect::new(0, 0, 80, 24)).is_none());
    assert!(ui::page_hyperlink(&state, Rect::new(0, 0, 80, 24)).is_none());
    click(&mut state, "New app");
    keys(&mut state, &[Char('q'), Char('6'), Char('n')]);
    let mut recorder =
        crate::dictation::VoiceDriver::new(Box::new(|_| panic!("unexpected recorder")));
    let actions = crate::handle_event(
        &mut state,
        &mut recorder,
        Event::Paste(" private text".into()),
        false,
    );
    assert!(actions.is_empty());
    assert!(frame(&state, 30, 10).contains("q6n private text"));
    assert!(!format!("{state:?}").contains("private text"));
    assert!(state.draft.is_empty());
    assert!(!state.should_quit);
    click(&mut state, "Esc Back");
    click(&mut state, "Esc Back");
    assert!(state.showing_sessions());
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn removal_prompts_scroll_without_changing_or_confirming_the_target() {
    let folder = folder();
    let mut t = open(folder.path(), "local");
    keys(&mut t, &[Char('n')]);
    enter(&mut t, &format!("Field {} Z", "界".repeat(72)));
    keys(&mut t, &[Char('n')]);
    enter(&mut t, &format!("Tides {} Z", "潮".repeat(112)));

    for (prefix, suffix, action) in [
        ("Tides", "app?", "y Remove item"),
        ("Field", "device?", "y Remove app"),
    ] {
        let list = frame(&t, 30, 7);
        keys(&mut t, &[Char('d')]);
        let top = frame(&t, 30, 7);
        assert!(top.contains(prefix) && !top.contains('Z'), "{top}");
        assert!(top.contains(action) && top.contains("Esc Back"), "{top}");
        wheel(&mut t, MouseEventKind::ScrollDown);
        let second = frame(&t, 30, 7);
        assert!(!second.contains(prefix), "{second}");
        keys(&mut t, &[Key::Up]);
        assert_eq!(frame(&t, 30, 7), top);
        click_label(&mut t, &top, "Scroll");
        assert_eq!(frame(&t, 30, 7), second);
        keys(&mut t, &[Key::PageDown, Enter]);
        let end = frame(&t, 30, 7);
        assert!(end.contains('Z') && end.contains(suffix), "{end}");
        keys(&mut t, &[Key::Home]);
        assert_eq!(frame(&t, 30, 7), top);
        keys(&mut t, &[Key::End]);
        assert_eq!(frame(&t, 30, 7), end);
        let wide = frame(&t, 80, 18);
        assert!(wide.contains(prefix) && wide.contains(suffix), "{wide}");
        assert!(!wide.contains("Scroll"), "{wide}");
        assert_eq!(frame(&t, 30, 7), top);
        keys(&mut t, &[Key::End, Esc]);
        assert_eq!(frame(&t, 30, 7), list);
        keys(&mut t, &[Char('d')]);
        assert_eq!(frame(&t, 30, 7), top);
        keys(&mut t, &[Key::End]);
        let end = frame(&t, 30, 7);
        click_label(&mut t, &end, action);
        if prefix == "Tides" {
            assert!(app(&t).items.is_empty());
            keys(&mut t, &[Esc]);
        }
    }
    assert!(t.apps.as_ref().unwrap().library.is_empty());
}

#[test]
fn item_edits_preserve_hidden_values_and_removals_need_confirmation() {
    let folder = folder();
    let mut state = open(folder.path(), "local");
    keys(&mut state, &[Char('n')]);
    enter(&mut state, "Books");
    keys(&mut state, &[Char('n')]);
    state.apps.as_mut().unwrap().paste("My title");
    keys(&mut state, &[Tab]);
    enter(&mut state, "Private note");
    click(&mut state, "Favorite");
    assert!(app(&state).items[0].favorite);
    keys(&mut state, &[Char('a'), Tab, Right, Tab, Tab, Right, Enter]);
    assert_eq!(app(&state).view.layout, AppLayout::Cards);
    assert!(!frame(&state, 60, 18).contains("Private note"));
    keys(&mut state, &[Enter]);
    enter(&mut state, " revised");
    assert_eq!(app(&state).items[0].values.note, "Private note");
    assert_eq!(app(&state).items[0].values.title, "My title revised");
    assert!(app(&state).items[0].favorite);
    keys(&mut state, &[Char('h'), Char('r')]);
    assert_eq!(app(&state).view.layout, AppLayout::List);
    assert!(frame(&state, 60, 18).contains("Private note"));
    keys(&mut state, &[Char('d'), Enter, Esc]);
    assert_eq!(app(&state).items.len(), 1);
    keys(&mut state, &[Char('d'), Char('y')]);
    assert!(app(&state).items.is_empty());
    keys(&mut state, &[Esc, Char('d'), Esc]);
    assert_eq!(state.apps.as_ref().unwrap().library.len(), 1);
    keys(&mut state, &[Char('d'), Char('y')]);
    assert!(state.apps.as_ref().unwrap().library.is_empty());
}

#[test]
fn share_rejects_overwrites_even_when_another_writer_wins_the_race() {
    let folder = folder();
    let path = folder.path().join("app.json");
    let name = path.to_str().unwrap();
    assert!(files::Destination::new(folder.path().join("example.sh").to_str().unwrap()).is_err());
    let destination = files::Destination::new(name).unwrap();
    fs::write(&path, "keep me").unwrap();
    assert!(destination.save("new design").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep me");
    let mut state = open(folder.path(), "local");
    keys(&mut state, &[Char('n')]);
    enter(&mut state, "Movies");
    keys(&mut state, &[Char('s'), Enter]);
    enter(&mut state, name);
    assert!(frame(&state, 30, 12).contains("File exists"));
    assert!(app(&state).base.is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep me");
    keys(&mut state, &[Esc, Esc, Esc, Char('o')]);
    enter(&mut state, name);
    assert!(state.apps.as_ref().unwrap().editing());
    assert_eq!(state.apps.as_ref().unwrap().library.len(), 1);
    fs::write(&path, vec![b' '; 8193]).unwrap();
    assert!(files::read(name).is_err());
}

#[test]
fn stale_editor_preserves_the_unsaved_text_and_reload_observes_the_other_writer() {
    let folder = folder();
    let mut first = open(folder.path(), "local");
    keys(&mut first, &[Char('n')]);
    enter(&mut first, "Books");
    keys(&mut first, &[Char('a')]);
    let mut second = open(folder.path(), "local");
    keys(&mut second, &[Enter, Char('a')]);
    enter(&mut second, " by author");
    enter(&mut first, " draft");
    let stale = frame(&first, 30, 14);
    assert!(
        stale.contains("Books draft") && stale.contains("Reload"),
        "{stale}"
    );
    keys(&mut first, &[Esc, Esc, Char('r'), Enter]);
    assert_eq!(app(&first).view.name, "Books by author");
}

// spec[verify app.revision.update]
// spec[verify app.revision.proposal]
#[test]
fn accept_only_reviewed_bytes_and_keep_personal_choices_across_a_round_trip() {
    let temp = folder();
    let first = temp.path().join("first.json");
    let proposal = temp.path().join("proposal.json");
    let update = temp.path().join("update.json");
    let mut owner = open(temp.path(), "owner");
    keys(&mut owner, &[Char('n')]);
    enter(&mut owner, "Books");
    keys(&mut owner, &[Char('s'), Enter]);
    enter(&mut owner, first.to_str().unwrap());

    let mut friend = open(temp.path(), "friend");
    keys(&mut friend, &[Char('o')]);
    enter(&mut friend, first.to_str().unwrap());
    assert!(friend.apps.as_ref().unwrap().library.is_empty());
    fs::write(&first, "replacement").unwrap();
    keys(&mut friend, &[Char('a'), Char('n')]);
    enter(&mut friend, "Private title");
    keys(&mut friend, &[Char('a')]);
    friend.apps.as_mut().unwrap().paste(" at home");
    keys(&mut friend, &[Tab, Right, Enter, Char('s'), Tab]);
    let original = frame(&friend, 80, 30);
    assert!(original.contains("Books") && original.contains("Publisher"));
    assert!(!original.contains("at home") && !original.contains("Private title"));
    keys(&mut friend, &[Esc, Char('p'), Char('1'), Enter]);
    enter(&mut friend, proposal.to_str().unwrap());
    let signed = fs::read_to_string(&proposal).unwrap();
    assert!(
        signed.contains("cards")
            && !signed.contains("at home")
            && !signed.contains("Private title")
    );
    keys(&mut owner, &[Esc, Char('o')]);
    enter(&mut owner, proposal.to_str().unwrap());
    assert_eq!(app(&owner).view.layout, AppLayout::List);
    keys(&mut owner, &[Char('a')]);
    assert_eq!(app(&owner).view.layout, AppLayout::Cards);
    keys(&mut owner, &[Char('a')]);
    enter(&mut owner, " to read");
    keys(&mut owner, &[Char('s'), Enter]);
    enter(&mut owner, update.to_str().unwrap());
    keys(&mut friend, &[Esc, Char('o')]);
    enter(&mut friend, update.to_str().unwrap());
    let review = frame(&friend, 30, 22);
    assert!(
        review.contains("a Apply update") && review.contains("Keep yours"),
        "{review}"
    );
    assert_eq!(app(&friend).base.as_ref().unwrap().version, 1);
    keys(&mut friend, &[Char('a')]);
    assert_eq!(app(&friend).base.as_ref().unwrap().version, 2);
    assert_eq!(app(&friend).view.name, "Books at home");
    assert_eq!(app(&friend).items[0].values.title, "Private title");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    #[test]
    fn editing_and_resizing_never_dispatches_or_writes(
        width in 1u16..90, height in 1u16..26,
        input in proptest::collection::vec(any::<char>(), 1..50),
    ) {
        let mut state = state();
        state.apps = Some(AppsPage {
            screen: Screen::Form(Box::new(Form::new(Purpose::Create, None))),
            ..AppsPage::empty(PathBuf::new())
        });
        for ch in input {
            let key = match (ch as u32) % 10 {
                0 => Key::Left,
                1 => Key::Right,
                2 => Key::Delete,
                3 => Key::Backspace,
                _ => Char(ch),
            };
            prop_assert!(state.handle_key(key).is_none());
        }
        let screen = frame(&state, width, height);
        prop_assert!(!screen.contains('\x1b'));
        prop_assert!(state.apps.is_some() && !state.should_quit);
    }
}

#[test]
fn custom_tab_resolves_only_an_installation_or_a_unique_definition() {
    let folder = folder();
    let mut state = open(folder.path(), "local");
    keys(&mut state, &[Char('n')]);
    enter(&mut state, "Books");
    let page = state.apps.as_mut().unwrap();
    let installation = page.current().id.clone();
    let definition = page.current().view.id.clone();
    page.select_target(&installation).unwrap();
    assert!(matches!(page.screen, Screen::Items));
    page.library[0].id = "installation-a".into();
    page.select_target(&definition).unwrap();
    let mut other = page.current().clone();
    other.id = "installation-b".into();
    page.library.push(other);
    assert!(page.select_target(&definition).is_err());
    assert!(page.select_target("missing").is_err());
    page.select_target("installation-b").unwrap();
    assert_eq!(page.current().id, "installation-b");
    // Imported designs can be named exactly like a missing installation.
    let expired = "abcd1234".repeat(4);
    page.library[0].view.id = expired.clone();
    assert!(page.select_target(&expired).is_err());
    page.library[1].id = expired.clone();
    page.select_target(&expired).unwrap();
    assert_eq!(page.current().id, expired);
}
