// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A name after `/model` or `/effort` in front of a draft, while no list is open on it.

use super::draft::{enter, row, search_is_chosen, starts_on, waits};
use super::projects::{ORCHARD, enable};
use super::*;
use crate::keys::Input;
use crate::layout::What;
use crate::link::FromDaemon;
use crate::paint::Canvas;
use crate::screen::{Screen, with_prompt};
use crate::theme::Theme;
use vapor_proto::home::HomeEvent;

/// Types letter by letter, spaces too.
fn write(t: &mut Try, text: &str) {
    for letter in text.chars() {
        let did = t.prompt.key(Key::plain(Code::Char(letter)), &t.home, &t.cx);
        t.note(did);
    }
}

/// Enter sent nothing and asked about this name.
fn asks(t: &Try, draft: &str, name: &str, after: &str) {
    waits(t, draft, after);
    let said = t.line();
    let asks = format!(" doesn't know {name}. Press Enter again to send it anyway.");
    assert!(said.ends_with(&asks), "{after}: {said}");
}

/// Words that are ordinary text, because Esc said so or because somebody sent them.
const TEXTS: [(&str, &str); 7] = [
    ("", "/model esc"),
    ("", "/model space sonnet esc"),
    ("", "/effort space high esc"),
    ("", "@me esc"),
    ("/review", "up"),
    ("/model opus", "up"),
    ("/effort low", "up"),
];

/// A way to write a draft where such words stand.
type Way = fn(&mut Try, &str);

const ON: &str = "letters from where the two differ";
const EDITOR: &str = "the editor";

const WAYS: [(&str, Way); 7] = [
    ("a paste over everything", |t, draft| {
        t.press("ctrl+a ctrl+a");
        t.paste(draft);
    }),
    ("letters over everything", |t, draft| {
        t.press("ctrl+a ctrl+a");
        write(t, draft);
    }),
    ("a paste in front", |t, draft| {
        t.press("home");
        t.paste(&format!("{draft} "));
    }),
    ("letters in front", |t, draft| {
        t.press("home");
        write(t, &format!("{draft} "));
    }),
    (ON, |t, draft| {
        while !draft.starts_with(t.text()) {
            t.press("back");
        }
        let same = t.text().len();
        write(t, &draft[same..]);
    }),
    (EDITOR, |t, draft| {
        let did = t.prompt.edited(format!("{draft}\n"), &t.home, &t.cx);
        t.note(did);
    }),
    // The draft stood there before those words.
    ("undo", |t, draft| {
        let text = t.text().to_owned();
        t.press("ctrl+c");
        t.paste(draft);
        t.press("ctrl+a ctrl+a");
        write(t, &text);
        t.press("esc");
        for _ in 0..text.len() {
            if t.text() != draft {
                t.press("ctrl+z");
            }
        }
    }),
];

// [prompt.names]
#[test]
fn a_command_counts_unless_these_very_words_are_text() {
    for (sent, keys) in TEXTS {
        for (command, wanted) in [
            ("/model sonet", None),
            ("/effort hihg", None),
            ("/model sonnet", Some("Sonnet max")),
            ("/effort high", Some("Opus high")),
        ] {
            for (way, write) in WAYS {
                let mut t = Try::empty();
                if !sent.is_empty() {
                    t.prompt.history.started(sent);
                }
                t.press(keys);
                let text = t.text().to_owned();
                write(&mut t, &format!("{command} fix it"));
                let draft = t.text().to_owned();
                let after = format!("{command} where {text} stood, {way}");
                // These two leave the words in front as they are. After Esc on a command alone,
                // each name behind it is text, but an editor doesn't tell that it was only added.
                let stays = match way {
                    ON => draft.starts_with(&text),
                    EDITOR => draft.starts_with(&text) && text.contains(' '),
                    _ => false,
                };
                if stays {
                    t.press("enter");
                    let starts = t.starts();
                    assert_eq!(starts.len(), 1, "{after}: {}", t.line());
                    assert_eq!((&*starts[0].1, &*starts[0].2), (&*draft, "Opus max"));
                    continue;
                }
                let Some(wanted) = wanted else {
                    assert!(draft.starts_with(command), "{after}: {draft}");
                    t.press("enter");
                    asks(&t, &draft, command.rsplit(' ').next().unwrap(), &after);
                    continue;
                };
                // The list can have taken the name while somebody typed it.
                if let Some(left) = draft.strip_prefix(command) {
                    t.press("enter");
                    waits(&t, left.trim_start(), &after);
                }
                t.press("enter");
                let starts = t.starts();
                assert_eq!(starts.len(), 1, "{after}: {}", t.line());
                assert!(starts[0].1.starts_with("fix it"), "{after}: {starts:?}");
                assert_eq!(starts[0].2, wanted, "{after}");
            }
        }
    }
}

/// What Esc decided stays with the name as long as only the words behind it change.
// [prompt.names]
#[test]
fn words_behind_a_name_that_is_text_change_nothing() {
    let ways: [(&str, Way); 6] = [
        ("a paste", |t, _| t.paste(" is slow today")),
        ("letters", |t, _| write(t, " is slow today")),
        ("letters and a paste", |t, _| {
            write(t, " is slow");
            t.paste(" today");
        }),
        ("letters, some of them deleted", |t, _| {
            write(t, " is slow todaa");
            t.press("back y");
        }),
        ("a paste over the words behind it", |t, _| {
            write(t, " is fast");
            t.press("shift+left shift+left shift+left shift+left");
            t.paste("slow today");
        }),
        ("the editor", |t, name| {
            write(t, " is slow");
            let did = t
                .prompt
                .edited(format!("{name} is slow today\n"), &t.home, &t.cx);
            t.note(did);
        }),
    ];
    for keys in [
        "/model esc",
        "/model space sonnet esc",
        "/model space sonet esc",
        "/effort space high esc",
    ] {
        for (way, go_on) in ways {
            let mut t = Try::empty();
            t.press(keys);
            let name = t.text().to_owned();
            go_on(&mut t, &name);
            t.press("enter");
            let sent: Vec<_> = t.starts().into_iter().map(|start| start.1).collect();
            let whole = format!("{name} is slow today");
            assert_eq!(sent, [whole], "{keys}, {way}: {}", t.line());
        }
    }
}

// [prompt.names]
#[test]
fn what_esc_said_about_a_name_goes_where_its_letters_go() {
    let ways: [(&str, Way); 6] = [
        ("Ctrl+C and Ctrl+Z", |t, _| {
            t.press("ctrl+c ctrl+z");
        }),
        ("a cut that comes back", |t, _| {
            t.press("ctrl+a ctrl+a ctrl+x ctrl+y");
        }),
        ("a cut that the terminal pastes", |t, whole| {
            t.press("ctrl+a ctrl+a ctrl+x");
            t.paste(whole);
        }),
        ("another word in its place, and Ctrl+Z", |t, _| {
            t.press("ctrl+a ctrl+a x ctrl+z");
        }),
        ("words in front that go away again", |t, _| {
            t.press("home");
            t.paste("Now ");
            t.press("back back back back");
        }),
        ("a new start of Vapor", |t, _| t.restart(None)),
    ];
    for command in ["/model sonnet", "/model sonet", "/effort high"] {
        for (after, move_it) in ways {
            let mut t = Try::empty();
            t.press(&format!("{} esc", command.replace(' ', " space ")));
            write(&mut t, " is slow");
            let whole = format!("{command} is slow");
            move_it(&mut t, &whole);
            waits(&t, &whole, after);
            assert!(t.foot().ends_with("Enter start"), "{after}: {}", t.foot());
            t.press("enter");
            let sent: Vec<_> = t.starts().into_iter().map(|start| start.1).collect();
            assert_eq!(sent, [whole], "{after}: {}", t.line());
        }
    }
}

/// Also when what was cut has a part of a closed request, which is another request elsewhere.
// [prompt.names] [screen.select]
#[test]
fn a_name_that_esc_made_text_is_still_text_in_a_paste_with_a_part_of_a_closed_request() {
    let mut t = Try::empty();
    t.give_back("Fix it", "old");
    t.press("home");
    write(&mut t, "/model sonet ");
    t.press("esc home");
    t.press(&"shift+right ".repeat("/model sonet Fix".len()));
    // Ctrl+U takes what is left and leaves the clipboard alone.
    t.press("ctrl+x right right right ctrl+u");
    assert_eq!(t.text(), "");
    t.paste("/model sonet Fix");
    let now = (t.text(), t.prompt.field.session());
    assert_eq!(now, ("/model sonet Fix", None));
    assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
    t.press("enter");
    assert_eq!(t.starts().len(), 1, "{}", t.line());
}

// [prompt.names]
#[test]
fn esc_takes_the_question_back_and_then_makes_the_name_text() {
    let whole = format!("/model sonet {TEXT}");
    for asked in [false, true] {
        let mut t = Try::empty();
        t.cx.width = 100;
        t.paste(&whole);
        if asked {
            t.press("enter");
            asks(&t, &whole, "sonet", "Enter");
            assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
            // A tall pane has its own row for the question. Esc doesn't make the name text yet.
            t.cx.tall = true;
            assert!(!t.foot().contains("Esc text"), "{}", t.foot());
            t.cx.tall = false;
            t.press("esc");
            assert!(!t.line().contains("doesn't know"), "{}", t.line());
        }
        let row = "Esc text · Enter check name";
        assert!(t.foot().ends_with(row), "{}", t.foot());
        t.press("esc");
        waits(&t, &whole, "Esc");
        assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
        assert!(!t.foot().contains("Esc"), "{}", t.foot());
        t.press("enter");
        assert_eq!(t.starts()[0].1, whole.trim());
    }
}

// [prompt.names]
#[test]
fn a_command_counts_in_any_case() {
    let mut t = Try::empty();
    t.paste("/Model sonet fix it");
    t.press("enter");
    asks(&t, "/Model sonet fix it", "sonet", "a wrong name");
    for (pasted, wanted) in [
        ("/MODEL Sonnet fix it", "Sonnet max"),
        ("/Effort HIGH fix it", "Opus high"),
    ] {
        let mut t = Try::empty();
        t.paste(pasted);
        t.press("enter");
        waits(&t, "fix it", pasted);
        t.press("enter");
        let starts = t.starts();
        assert_eq!((&*starts[0].1, &*starts[0].2), ("fix it", wanted));
    }
    // The list opens for it, too. A space after a typed command writes it as Vapor does.
    for (pasted, name, wanted) in [("/Model ", "son", "Sonnet"), ("/EFFORT ", "hi", "high")] {
        let mut t = Try::empty();
        t.paste(pasted);
        t.press(name);
        assert!(matches!(t.prompt.under, Under::Names { .. }), "{pasted}");
        t.press("enter");
        waits(&t, "", pasted);
        assert!(t.head().contains(wanted), "{}", t.head());
    }
    // Esc on the command alone counts for the name after it.
    let mut t = Try::empty();
    t.press("/Model esc");
    write(&mut t, " sonet fix it");
    t.press("enter");
    assert_eq!(t.starts()[0].1, "/Model sonet fix it");
}

// [screen.foot] [screen.tap] [prompt.names]
#[test]
fn every_width_says_that_enter_checks_the_name_and_a_tap_there_does_it() {
    for cols in [30, 40, 60, 80, 120] {
        let mut screen = Screen::new(with_prompt(Prompt::default()), None, None);
        screen.clock(NOW, 0);
        screen.resize(cols, 24);
        let home = HomeEvent::All(Box::new(sample()));
        screen.daemon(FromDaemon::Event(home), 0);
        screen.input(Input::Paste("/model sonet fix it".into()), 500);
        let rows = &screen.frame().rows;
        let row = rows.iter().rfind(|row| row.key == "foot").unwrap();
        let enter = row.spots.iter().find(|spot| {
            matches!(&spot.what, What::Words(words, _) if words.as_str().ends_with("check name"))
        });
        let enter = enter.unwrap_or_else(|| panic!("{cols}: {row:?}"));
        assert!(enter.tap.is_some(), "{cols}");
        let (col, row) = (enter.x, row.y);
        screen.input(Input::Tap { col, row }, 2_000);
        let shown = Canvas::new(screen.frame(), 24, &Theme::default())
            .grid
            .text();
        let shown: Vec<_> = shown.split_whitespace().collect();
        let shown = shown.join(" ");
        let asks = "/model doesn't know sonet. Press Enter again to send it anyway.";
        assert!(shown.contains(asks), "{cols}: {shown}");
    }
}

// [prompt.names] [prompt.models]
#[test]
fn the_question_promises_a_start_only_when_enter_gives_one() {
    let draft = "/model sonet fix it";
    let asked = |t: &mut Try| {
        t.paste(draft);
        t.press("enter");
        asks(t, draft, "sonet", "Enter");
    };
    let only_says_it = |t: &mut Try| {
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(t.line(), "/model doesn't know sonet.");
        t.press("enter");
        waits(t, draft, "another Enter");
    };
    // The model runs out of room while somebody reads the question.
    let mut t = drawing();
    let full = t.home.clone();
    for model in &mut t.home.models[2].models {
        model.room = Room::Ready;
    }
    t.press("esc ctrl+c @neon space");
    asked(&mut t);
    t.home = full;
    only_says_it(&mut t);
    assert!(t.line().contains("back at 6pm"), "{}", t.line());
    // The team requires a connection.
    let mut t = Try::empty();
    asked(&mut t);
    t.home = crate::sample::connections();
    only_says_it(&mut t);
    assert!(matches!(t.prompt.under, Under::Models(_)));
}

// [prompt.names]
#[test]
fn the_question_takes_the_place_of_what_was_said_before() {
    let mut t = Try::empty();
    let draft = "/model sonet fix it";
    t.paste(draft);
    let why = "The microphone stopped.";
    t.prompt.say(Tone::Text, why, t.cx.now + READ);
    assert_eq!(t.line(), why);
    t.press("enter");
    asks(&t, draft, "sonet", "Enter");
}

// [prompt.names]
#[test]
fn enter_answers_the_question_only_while_it_is_in_view() {
    let draft = "/model sonet fix it";
    type Cover = fn(&mut Try);
    let covers: [(&str, &str, Cover); 4] = [
        ("Ctrl+S on the default", "", |t| {
            t.press("ctrl+s");
        }),
        ("the answer to a Ctrl+S before it", "@astra space", |t| {
            t.reply(HomeReply::Done)
        }),
        ("a refused Ctrl+S before it", "@astra space", |t| {
            t.refuse("Rex isn't running.")
        }),
        (
            "an earlier prompt that didn't start",
            "earlier enter",
            |t| t.refuse("Rex isn't running."),
        ),
    ];
    let mut wrong = Vec::new();
    for (tall, foot) in [(false, true), (true, true), (false, false)] {
        for (what, first, cover) in covers {
            let mut t = Try::empty();
            (t.cx.tall, t.cx.foot) = (tall, foot);
            t.press(first);
            t.paste(draft);
            if first == "@astra space" {
                t.press("ctrl+s");
            }
            t.press("enter");
            assert!(
                t.line().contains("doesn't know sonet"),
                "{what}: {}",
                t.line()
            );
            cover(&mut t);
            let (line, foot_says) = (t.line(), t.foot());
            let (seen, starts) = (line.contains("doesn't know"), t.starts().len());
            t.press("enter");
            let sent = t.starts().len() > starts || t.text() != draft;
            if sent && !seen {
                wrong.push(format!(
                    "tall: {tall}, foot: {foot}, {what}: {line:?}, last row {foot_says:?}"
                ));
            }
            // The next Enter sends it after all.
            if !sent {
                assert!(
                    t.line().contains("Press Enter again"),
                    "{what}: {}",
                    t.line()
                );
            }
        }
    }
    let all = wrong.join("\n");
    assert!(wrong.is_empty(), "{} times:\n{all}", wrong.len());
}

// [prompt.names]
#[test]
fn a_command_with_a_letter_typed_anew_counts_again() {
    for (at, letter) in [(0, "/"), (3, "d"), (5, "l")] {
        let mut t = Try::empty();
        let draft = "/model sonet fix it";
        t.paste(draft);
        t.press("esc home");
        for _ in 0..=at {
            t.press("right");
        }
        let did = t.prompt.key(Key::plain(Code::Backspace), &t.home, &t.cx);
        t.note(did);
        write(&mut t, letter);
        t.press("enter");
        asks(&t, draft, "sonet", letter);
    }
}

// [prompt.names]
#[test]
fn a_name_at_the_end_of_a_prompt_that_comes_back_is_text() {
    let mut t = Try::empty();
    t.prompt.history.started("ask @sonne");
    t.press("up");
    write(&mut t, "t");
    assert!(matches!(t.prompt.under, Under::Nothing));
    t.press("enter");
    let starts = t.starts();
    assert_eq!((&*starts[0].1, &*starts[0].2), ("ask @sonnet", "Opus max"));
}

// [prompt.names]
#[test]
fn esc_marks_each_name_with_its_own_letters() {
    let mut t = Try::empty();
    t.paste("/model sonet ask ");
    t.press("@sonn esc");
    let kept = t.prompt.field.kept().map(|(_, name)| name);
    assert_eq!(kept.collect::<Vec<_>>(), ["@sonn"]);
    // The command still counts.
    t.press("enter");
    asks(&t, "/model sonet ask @sonn", "sonet", "Esc on another name");
}

// [prompt.names]
#[test]
fn a_list_that_opens_later_hides_the_question() {
    // The files of the folder were read after it.
    let mut t = in_folder(&[]);
    let draft = "/model sonet see @READ";
    write(&mut t, draft);
    t.press("enter");
    asks(&t, draft, "sonet", "Enter");
    let files = t.prompt.files.as_mut().unwrap();
    (files.files, files.fresh) = (Files::named(&PATHS), true);
    t.prompt.changed(&t.home, &t.cx);
    assert!(matches!(t.prompt.under, Under::Names { .. }));
    assert!(!t.line().contains("doesn't know"), "{}", t.line());
    let said = row(&t);
    assert_eq!(enter(&mut t, &said), said, "{}", t.line());
}

// [prompt.names]
#[test]
fn the_heading_shows_the_highlighted_name_and_not_the_one_after_a_command() {
    let mut t = Try::empty();
    t.paste("/model sonnet Fix it");
    t.press("space @as");
    assert!(t.head().contains("Astra"), "{}", t.head());
    t.press("enter");
    assert!(t.head().contains("Astra"), "{}", t.head());
    assert_eq!(t.text(), "Fix it ");
}

// [prompt.names] [prompt.choice]
#[test]
fn esc_makes_the_name_text_before_it_gives_the_folder_back() {
    let mut t = Try::empty();
    enable(&mut t);
    let folder = |t: &Try| t.prompt.pick.choice(&t.home).folder.unwrap();
    let draft = "/model sonnet fix orchard.test";
    t.paste(draft);
    assert!(t.foot().contains("Esc text"), "{}", t.foot());
    assert_eq!(folder(&t), ORCHARD);
    t.press("esc");
    assert_eq!(folder(&t), ORCHARD);
    assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
    t.press("esc");
    assert_ne!(folder(&t), ORCHARD);
    assert_eq!(t.text(), draft);
}

// [prompt.names]
#[test]
fn a_corrected_name_counts_in_a_prompt_that_was_sent_with_the_wrong_one() {
    for (sent, letters, wanted) in [
        ("/model son Fix it", "net", "Sonnet max"),
        ("/model sonet Fix it", "n", "Sonnet max"),
        ("/effort hi Fix it", "gh", "Opus high"),
    ] {
        let mut t = Try::empty();
        t.prompt.history.started(sent);
        t.press("up home");
        for _ in 0.."/model son".len() {
            t.press("right");
        }
        write(&mut t, letters);
        t.press("enter");
        waits(&t, "Fix it", sent);
        t.press("enter");
        assert_eq!(t.starts()[0].2, wanted, "{sent}");
    }
}

// [prompt.names] [prompt.start]
#[test]
fn a_command_that_was_ordinary_text_stays_that_when_the_prompt_comes_back() {
    for keys in [
        "/model space sonnet esc space is space short",
        "/effort space high esc , space it space is space fine",
    ] {
        let mut t = Try::empty();
        t.press(keys);
        let draft = t.text().to_owned();
        t.press("enter");
        assert_eq!(t.starts().len(), 1, "{keys}");
        t.refuse("Rex isn't running.");
        assert_eq!(t.text(), draft, "{keys}");
        assert!(t.foot().ends_with("Enter start"), "{keys}: {}", t.foot());
        t.press("enter");
        let starts = t.starts().into_iter().map(|start| (start.1, start.2));
        let whole = (draft.clone(), "Opus max".to_owned());
        assert_eq!(starts.collect::<Vec<_>>(), [whole.clone(), whole.clone()]);
        // So does a screen that starts again before Enter.
        let mut t = Try::empty();
        t.press(keys);
        t.restart(None);
        assert!(t.foot().ends_with("Enter start"), "{keys}: {}", t.foot());
        t.press("enter");
        let starts = t.starts().into_iter().map(|start| (start.1, start.2));
        assert_eq!(starts.collect::<Vec<_>>(), [whole]);
    }
}

// [prompt.names]
#[test]
fn text_that_esc_made_is_forgotten_with_its_prompt() {
    let ways: [(&str, Way); 5] = [
        ("a start", |t, _| {
            write(t, " is short");
            t.press("enter");
            assert_eq!(t.starts().len(), 1);
            t.sent.clear();
        }),
        ("Ctrl+C", |t, _| {
            t.press("ctrl+c");
        }),
        ("a prompt without a letter", |t, _| {
            t.press("ctrl+a ctrl+a back");
        }),
        ("an older prompt", |t, command| {
            t.press("ctrl+a ctrl+a back");
            t.prompt.history.started("/review");
            t.prompt.history.started(command);
            t.press("up up ctrl+a ctrl+a");
        }),
        ("a word in its place", |t, _| {
            t.press("ctrl+a ctrl+a x ctrl+a ctrl+a");
        }),
    ];
    for command in ["/model sonnet", "/effort high"] {
        let keys = format!("{} esc", command.replace(' ', " space "));
        for (after, forget) in ways {
            let mut t = Try::empty();
            t.press(&keys);
            assert!(t.prompt.asked(&t.home).is_none(), "{after}");
            forget(&mut t, command);
            t.paste(&format!("{command} fix it"));
            t.press("enter");
            waits(&t, "fix it", after);
        }
    }
}

// [prompt.names]
#[test]
fn a_folded_paste_right_behind_a_name_keeps_all_of_its_text() {
    let page = " and one more line\n".repeat(20);
    let mut t = Try::empty();
    t.press("/model space sonnet");
    t.paste(&page);
    assert!(t.prompt.field.folded("/model sonnet".len()), "{}", t.text());
    t.press("enter");
    waits(&t, &page, "a folded paste");
    assert_eq!(
        t.prompt.pick.choice(&t.home).target,
        Target::Model(Family::Sonnet)
    );
}

// [prompt.names]
#[test]
fn a_folder_that_changes_asks_no_second_time() {
    let mut t = Try::empty();
    t.paste("/model sonet fix it");
    t.press("enter");
    asks(&t, "/model sonet fix it", "sonet", "the first Enter");
    let before = t.prompt.pick.wanted(&t.home);
    t.prompt.pick.pin("/work/other".into());
    let after = t.prompt.pick.wanted(&t.home);
    assert!(before != after && choice::same(&before, &after));
    t.press("enter");
    assert_eq!(t.starts().len(), 1);
}

// [prompt.names]
#[test]
fn a_known_name_without_its_list_is_in_the_heading_and_esc_makes_it_text() {
    let whole = format!("/model sonnet {TEXT}");
    // It was pasted, or the cursor went away from it and back.
    let ways: [Way; 2] = [
        |t, whole| t.paste(whole),
        |t, _| {
            t.press("/model space sonnet left right");
            write(t, &format!(" {TEXT}"));
        },
    ];
    for write in ways {
        let mut t = Try::empty();
        write(&mut t, &whole);
        assert!(t.head().contains("Sonnet"), "{}", t.head());
        assert!(
            t.foot().ends_with("Esc text · Enter choose"),
            "{}",
            t.foot()
        );
        t.press("esc");
        waits(&t, &whole, "Esc");
        assert!(t.head().contains("Opus"), "{}", t.head());
        assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
        assert!(!t.foot().contains("Esc"), "{}", t.foot());
        t.press("enter");
        let starts = t.starts();
        assert_eq!((&*starts[0].1, &*starts[0].2), (whole.trim(), "Opus max"));
    }
    // Nobody has this one, so there is nothing to choose, and Enter doesn't start yet.
    let mut t = Try::empty();
    t.paste(&format!("/model sonet {TEXT}"));
    assert!(t.head().contains("Opus"), "{}", t.head());
    assert!(t.foot().ends_with("Enter check name"), "{}", t.foot());
}

// [prompt.names] [prompt.models]
#[test]
fn a_later_choice_wins_over_the_name_after_a_command() {
    for (later, wanted) in [
        ("tab enter", "Sonnet max"),
        ("tab esc", "Sonnet max"),
        ("tab 2 enter", "Fable max"),
        ("ctrl+e @astra space", "Astra persistent"),
        ("ctrl+e @as enter", "Astra persistent"),
        ("ctrl+e @low space", "Sonnet low"),
        ("ctrl+e PASTE", "Astra persistent"),
    ] {
        let mut t = Try::empty();
        t.paste(&format!("/model sonnet {TEXT}"));
        if let Some(keys) = later.strip_suffix(" PASTE") {
            t.press(keys);
            t.paste("@astra ");
        } else {
            t.press(later);
        }
        waits(&t, TEXT, later);
        starts_on(&mut t, wanted, later);
    }
    let codex = |t: &Try| {
        let mut logins = t.home.usage.logins.iter();
        let codex = logins.find(|login| login.client == Client::Codex);
        Tap(Hit::Login(codex.unwrap().id.clone()).tap())
    };
    let taps: [(&str, Tap); 3] = [
        ("a login", codex(&Try::empty())),
        ("the effort", Tap(Hit::Raise.tap())),
        ("a name", Tap(Hit::Pick(Word::Effort(Effort::Low)).tap())),
    ];
    for (what, tap) in taps {
        let mut t = Try::empty();
        t.paste(&format!("/model sonnet {TEXT}"));
        let did = t.prompt.tap(&tap, &t.home, &t.cx);
        t.note(did);
        waits(&t, TEXT, what);
        let wanted = names::words(&t.prompt.pick.choice(&t.home));
        assert_eq!(what != "a login", wanted.starts_with("Sonnet"), "{wanted}");
        starts_on(&mut t, &wanted, what);
    }
    // The keys beside the list do the same.
    for keys in ["shift+tab", "ctrl+s"] {
        let mut t = Try::empty();
        t.paste(&format!("/model sonnet {TEXT}"));
        t.press(keys);
        assert_eq!(t.text(), TEXT, "{keys}");
        let choice = t.prompt.pick.choice(&t.home);
        assert_eq!(choice.target, Target::Model(Family::Sonnet), "{keys}");
    }
}

/// No list is open on a pasted command, so only the last row says where Enter leads.
// [prompt.names] [prompt.models]
#[test]
fn enter_on_a_pasted_command_opens_the_search_as_the_last_row_says() {
    let mut t = Try::empty();
    crate::sample::name_models(&mut t.home);
    t.paste(&format!("/model openrouter {TEXT}"));
    assert!(matches!(t.prompt.under, Under::Nothing));
    assert!(t.foot().ends_with("Enter search"), "{}", t.foot());
    t.press("enter");
    assert!(matches!(t.prompt.under, Under::OpenRouter(..)));
    waits(&t, TEXT, "the search");
}

// [prompt.names] [prompt.models]
#[test]
fn a_reason_and_a_list_come_before_the_question_about_a_name() {
    let draft = format!("/model sonet {TEXT}");
    let mut t = drawing();
    t.press("esc @neon space home space left /model space sonet enter");
    waits(&t, &draft, "a model without room");
    let said = t.line();
    assert!(said.contains("back at 6pm"), "{said}");
    assert!(!said.contains("again"), "{said}");
    assert!(!t.foot().contains("check name"), "{}", t.foot());

    let mut t = Try::new();
    search_is_chosen(&mut t);
    t.press("home space left /model space sonet");
    assert!(t.foot().ends_with("Enter search"), "{}", t.foot());
    t.press("enter");
    waits(&t, &draft, "Search OpenRouter");
    assert!(matches!(t.prompt.under, Under::OpenRouter(..)));

    // A paid model without an ID, or without a folder.
    for folder in [true, false] {
        let mut t = Try::new();
        crate::sample::name_models(&mut t.home);
        let (updates, _) = std::sync::mpsc::channel();
        t.prompt.paid.source = Some((|_, _| Err("No price.".into()), updates));
        let models = t.home.models.iter_mut().flat_map(|row| &mut row.models);
        for model in models.filter(|model| model.family == Family::Kimi) {
            model.release = (!folder).then(|| "lab/coder".into());
        }
        if !folder {
            t.home.choices.folders = vec!["src/api".into()];
        }
        t.press("@kimi space home space left /model space sonet");
        t.press("enter");
        waits(&t, &draft, "a paid model");
        assert!(!t.line().contains("again"), "{folder}: {}", t.line());
        assert!(!matches!(t.prompt.under, Under::Nothing), "{folder}");
    }
}

// [prompt.names]
#[test]
fn two_commands_at_the_start_count_together() {
    for text in [
        "/model sonnet /effort high fix it",
        "/effort high /model sonnet fix it",
    ] {
        let mut t = Try::empty();
        t.paste(text);
        assert!(t.head().contains("Sonnet · high"), "{text}: {}", t.head());
        t.press("enter");
        waits(&t, "fix it", text);
        t.press("enter");
        assert_eq!(t.starts()[0].2, "Sonnet high", "{text}");
    }
}

// [prompt.names]
#[test]
fn a_name_without_room_says_so_when_enter_takes_it() {
    let mut t = drawing();
    t.press("esc home space left /model space neon right");
    t.press("enter");
    waits(&t, TEXT, "a model without room");
    assert!(t.prompt.said.is_some() && t.line().contains("back at 6pm"));
}

// [prompt.names]
#[test]
fn a_corrected_name_gets_its_list_again() {
    for (keys, name) in [
        ("/model space sonet esc back back", "/model son"),
        ("/model space sonet esc back back back back", "/model s"),
        ("/effort space hihg esc back back g", "/effort hig"),
    ] {
        let mut t = Try::empty();
        t.press(keys);
        assert_eq!(t.text(), name);
        assert!(t.foot().ends_with("Enter choose"), "{name}: {}", t.foot());
    }
    // Text in one place says nothing about a name in another.
    let mut t = Try::empty();
    t.press("@as esc space or space @as");
    assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
    // Whoever goes on with the same name still means text.
    for keys in [
        "/model space son esc n",
        "@son esc n",
        "@sonnet esc back",
        "/ esc mo",
    ] {
        let mut t = Try::empty();
        t.press(keys);
        assert!(
            matches!(t.prompt.under, Under::Nothing),
            "{keys}: {}",
            t.foot()
        );
    }
}

// [screen.foot]
#[test]
fn a_mission_in_a_narrow_pane_leaves_room_for_what_enter_does() {
    for (tall, cols) in [false, true]
        .into_iter()
        .flat_map(|tall| (32..=100).map(move |n| (tall, n)))
    {
        for (text, enter) in [
            ("/model sonet Fix it", "check name"),
            ("/effort high Fix it", "choose"),
        ] {
            let mut t = Try::empty();
            (t.cx.width, t.cx.tall) = (Margins::of(cols).width, tall);
            t.press("@mission space");
            t.paste(text);
            assert!(
                t.foot().ends_with(enter),
                "{cols} columns, {text}: {}",
                t.foot()
            );
        }
    }
}

// [prompt.names]
#[test]
fn a_list_of_files_says_what_esc_does_first() {
    let mut t = in_folder(&PATHS);
    t.paste("/model sonnet fix ");
    assert!(t.foot().contains("Esc text"), "{}", t.foot());
    t.press("@READ");
    assert!(!t.foot().contains("Esc text"), "{}", t.foot());
    t.press("esc");
    assert!(t.foot().contains("Esc text"), "{}", t.foot());
    waits(&t, "/model sonnet fix @READ", "Esc in the list");
}

// [prompt.names]
#[test]
fn an_answer_about_a_name_counts_for_one_start() {
    let draft = "/model sonet fix it";
    let mut t = Try::empty();
    write(&mut t, draft);
    t.press("enter enter");
    t.reply(HomeReply::Started { id: "s1".into() });
    assert_eq!(t.starts().len(), 1);
    t.sent.clear();
    write(&mut t, draft);
    t.press("enter");
    asks(&t, draft, "sonet", "a start with the same words");
    t.press("ctrl+c");
    waits(&t, "", "Ctrl+C");
    write(&mut t, draft);
    t.press("enter");
    asks(&t, draft, "sonet", "Ctrl+C");
}

// [prompt.names]
#[test]
fn a_sign_right_behind_a_name_belongs_to_the_sentence() {
    for (text, left, wanted) in [
        ("/model sonnet, fix it", "fix it", "Sonnet max"),
        ("/effort high: fix it", "fix it", "Opus high"),
        ("/model `sonnet` fix it", "fix it", "Sonnet max"),
        ("/model (sonet) fix it", "", "sonet"),
        ("/model sonet, fix it", "", "sonet"),
        ("/model\nfix it", "", "fix"),
    ] {
        let mut t = Try::empty();
        t.paste(text);
        t.press("enter");
        if left.is_empty() {
            asks(&t, text, wanted, text);
            continue;
        }
        waits(&t, left, text);
        t.press("enter");
        let starts = t.starts();
        assert_eq!((&*starts[0].1, &*starts[0].2), (left, wanted), "{text}");
    }
}

// [prompt.names]
#[test]
fn the_last_row_reads_the_text_that_a_name_leaves() {
    for (keys, does) in [
        // The name was all that stood behind the command.
        ("/model space space @sol", "start"),
        // Without the name, a command stands at the start.
        ("space /model space sonet space home @sol", "choose"),
        // It was asked before that name.
        ("/model space sonet space @max space enter ctrl+z", "start"),
        // The name in the list and the one after the command count together.
        (
            "/model space sonnet left right space fix space @high",
            "start",
        ),
        ("/model space sonnet left right space @high", "choose"),
    ] {
        let mut t = Try::empty();
        t.press(keys);
        let said = row(&t);
        assert_eq!(said, does, "{keys}: {}", t.foot());
        assert_eq!(enter(&mut t, &said), said, "{keys}");
    }
}

fn any_words() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(vec![
        "/model ",
        "/model ",
        "/effort ",
        "/model",
        "sonnet",
        "sonnet ",
        "sonet ",
        "opus, ",
        "high ",
        "openrouter ",
        "codex ",
        "@sol",
        "@as",
        "@max ",
        "@me",
        "Fix it ",
        " ",
        "\n",
    ])
}

fn any_key() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(vec![
        "home",
        "ctrl+e",
        "left",
        "right",
        "up",
        "down",
        "back",
        "esc",
        "tab",
        "shift+tab",
        "enter",
        "space",
        "ctrl+s",
        "ctrl+z",
        "ctrl+c",
        "ctrl+a",
    ])
}

/// Track the two words in order and in the same draft or start. A choice can
/// stand between them, and the letters at the end of `@sit` belong to a name.
fn work(t: &Try) -> Vec<String> {
    let sent = t.starts().into_iter().map(|start| start.1);
    let mut kept = Vec::new();
    for text in sent.chain([t.text().to_owned()]) {
        let words: Vec<_> = text
            .split_whitespace()
            .filter(|word| matches!(*word, "Fix" | "it"))
            .collect();
        if !words.is_empty() {
            kept.push(words.join(" "));
        }
    }
    kept
}

// [prompt.names] [prompt.models]
#[test]
fn a_name_between_two_words_leaves_both_in_one_start() {
    for (name, choice, complete) in [
        ("@sol", "Sol max", true),
        ("@mission", "Mission", true),
        ("@s", "Sol max", false),
        ("@m", "Mission", false),
    ] {
        let mut t = Try::empty();
        write(&mut t, "Fix it ");
        t.press("home right right right space");
        write(&mut t, name);
        assert_eq!(t.text(), format!("Fix {name} it "));
        assert_eq!(work(&t), ["Fix it"]);
        let said = row(&t);
        assert_eq!(said, if complete { "start" } else { "choose" }, "{name}");
        assert_eq!(enter(&mut t, &said), said, "{name}");
        if !complete {
            waits(&t, "Fix it ", name);
            assert_eq!(work(&t), ["Fix it"]);
            t.press("enter");
        }
        let starts = t.starts();
        assert!(
            matches!(&starts[..], [(_, brief, target)] if brief == "Fix it" && target == choice),
            "{name} started {starts:?}"
        );
        assert!(t.text().is_empty(), "{name}");
        assert_eq!(work(&t), ["Fix it"]);
    }
}

// [prompt.names]
#[test]
fn a_folder_name_can_end_in_the_letters_of_a_word() {
    let mut t = Try::empty();
    write(&mut t, "Fix it ");
    t.press("left left left @sol back back ctrl+e back");
    assert_eq!(t.text(), "Fix @sit");
    assert_eq!(work(&t), ["Fix"]);
    t.press("enter");
    waits(&t, "Fix ", "@sit");
    assert_eq!(work(&t), ["Fix"]);
}

/// A key or words, and whether they are pasted.
type Step = (&'static str, bool);

/// The steps, whether OpenRouter names its models, and whether a team's connections are all there is.
type Walk = (Vec<Step>, bool, bool);

fn any_walk() -> impl Strategy<Value = Walk> {
    let step = prop_oneof![
        2 => any_words().prop_map(|words| (words, false)),
        1 => any_words().prop_map(|words| (words, true)),
        2 => any_key().prop_map(|key| (key, false)),
    ];
    let steps = proptest::collection::vec(step, 1..14);
    (steps, any::<bool>(), proptest::bool::weighted(0.1))
}

fn enter_keeps_its_word((steps, openrouter, connections): Walk) -> Result<(), TestCaseError> {
    let mut t = Try::empty();
    if connections {
        t.home = crate::sample::connections();
    } else if openrouter {
        crate::sample::name_models(&mut t.home);
    }
    t.prompt.changed(&t.home, &t.cx);
    for (step, pasted) in &steps {
        // What was asked so far has its answer, so nothing waits in a row.
        t.prompt.asks.clear();
        let before = work(&t);
        let key = *step == "home" || keys(step).len() == 1 && step.len() > 1;
        if *pasted {
            t.paste(step);
        } else if key {
            t.press(step);
        } else {
            write(&mut t, step);
        }
        // These keys only move, choose, or send.
        let harmless = [
            "home",
            "ctrl+e",
            "ctrl+a",
            "left",
            "right",
            "esc",
            "tab",
            "shift+tab",
            "enter",
            "ctrl+s",
        ];
        if harmless.contains(step) {
            prop_assert_eq!(work(&t), before, "{} in {:?}", step, steps);
        }
        // The next Enter sends an unknown name only while the question stands there.
        let unknown = t.prompt.unknown(&t.prompt.field, &t.prompt.pick, &t.home);
        let sends = matches!(t.prompt.under, Under::Nothing) && t.prompt.review.is_none();
        if sends && matches!(unknown, Some((_, true))) {
            let says = t.line();
            prop_assert!(
                says.contains("doesn't know"),
                "{} in {:?}: {}",
                step,
                steps,
                says
            );
        }
    }
    t.prompt.asks.clear();
    // A prompt without a word has nothing to start, and the search has a row of its own.
    prop_assume!(!t.text().trim().is_empty());
    prop_assume!(!matches!(t.prompt.under, Under::OpenRouter(..)));
    let (said, text, before) = (row(&t), t.text().to_owned(), work(&t));
    let does = enter(&mut t, &said);
    prop_assert_eq!(said, does, "{:?} left {:?}", steps, text);
    prop_assert_eq!(work(&t), before, "{:?} left {:?}", steps, text);
    Ok(())
}

proptest! {
    // [prompt.names] [prompt.models]
    #[test]
    fn enter_does_what_the_last_row_says_and_no_choice_takes_a_word_away(walk in any_walk()) {
        enter_keeps_its_word(walk)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 30_000,
        max_global_rejects: 300_000,
        ..ProptestConfig::default()
    })]
    #[test]
    #[ignore = "It takes too long in a debug build. The speed test's build runs it."]
    fn enter_does_what_the_last_row_says_on_thousands_of_walks(walk in any_walk()) {
        enter_keeps_its_word(walk)?;
    }
}
