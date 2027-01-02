// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::pictures::Image;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use vapor_proto::home::{Comparison, Decision};

fn question() -> Need {
    Need {
        decision: Some(Decision {
            comparison: true,
            original: None,
            requested: false,
        }),
        detail: Some("Postgres keeps the count after a restart.".into()),
        ..store()
    }
}

fn compare() -> HomeRequest {
    HomeRequest::Compare {
        need: "store".into(),
        seen: "1".into(),
    }
}

fn images() -> HomeReply {
    images_at((32, 16), (64, 30))
}

fn images_at(before: (u32, u32), after: (u32, u32)) -> HomeReply {
    use crate::theme::Rgb;
    let sample = |size, color| {
        STANDARD.encode(
            Image::paint(size, |x, y| {
                let ink = if x + y < 16.0 { [32, 48, 64] } else { color };
                vec![(Rgb(ink), 1.0)]
            })
            .png(),
        )
    };
    HomeReply::Comparison {
        images: Box::new(Comparison {
            before: sample(before, [178, 192, 212]),
            after: sample(after, [124, 216, 154]),
        }),
    }
}

// [queue.next] [queue.person-answers] Reading an unanswered question
// keeps it expanded. Waiting on the agent must leave room for the person.
#[test]
fn only_an_actionable_decision_pins_its_place_above_the_prompt() {
    let wait = |need: &mut Need| {
        need.decision.as_mut().unwrap().requested = true;
        need.reply = Reply::Pane;
    };
    for (was_waiting, waiting) in [(false, false), (true, true), (false, true)] {
        let mut home = home([question()]);
        if was_waiting {
            wait(&mut home.needs[0]);
        }
        let mut queue = Queue::default();
        let pane = cx(WIDE);
        queue.changed(&home, &pane);
        let tap = queue.head(&home, &pane).unwrap().tap.unwrap();
        assert_eq!(tap.0, format!("rest {}", key(&home.needs[0])));
        if waiting {
            wait(&mut home.needs[0]);
        }
        home.needs
            .insert(0, need("next", "Upload", "When?", Reply::Text));
        queue.changed(&home, &pane);
        let expected = if waiting { "next" } else { "store" };
        let (visible, at) = queue.displayed(&home, &pane);
        assert_eq!(visible[at].id, expected);
        queue.enter(From::Above, &home, &pane);
        assert_eq!(queue.at.as_ref().unwrap().0, expected);
        // A tap from the previous frame can select only the original.
        assert!(!matches!(
            queue.tap(&tap, &home, &pane),
            Did::And(Then::Ask(_))
        ));
        assert_eq!(queue.at.as_ref().unwrap().0, "store");
    }
}

// [queue.changed] [queue.show-all] The user may be looking at a
// comparison while a different question arrives at the top of the list.
#[test]
fn moving_a_decision_down_the_queue_does_not_redirect_its_comparison() {
    let mut home = home([question()]);
    let mut queue = entered(&home);
    let pane = Cx {
        pictures: true,
        ..cx(WIDE)
    };
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        ask(compare())
    );
    home.needs
        .insert(0, need("next", "Upload", "When?", Reply::Text));
    queue.changed(&home, &pane);
    queue.reply_to(&compare(), images(), &home, &pane);
    assert!(drawn(queue.lines(&home, &pane)).contains("32×16"));
    assert!(!matches!(
        press_in(&mut queue, &home, &[Code::Esc], &pane),
        Did::And(Then::Ask(_))
    ));
    assert_eq!(queue.at.as_ref().unwrap().0, "store");
    assert!(drawn(queue.lines(&home, &pane)).contains("[Compare]"));
}

// [queue.person-answers] [queue.show-all] Only opening the comparison loads the two PNGs.
#[test]
fn inspect_both_sizes_and_return_to_the_exact_question() {
    for width in [27, PHONE, 56, WIDE] {
        let home = home([question()]);
        let mut queue = entered(&home);
        let pane = Cx {
            pictures: true,
            ..cx(width)
        };
        let original = queue.lines(&home, &pane);
        assert!(drawn(original.clone()).contains("[Compare]"));
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            ask(compare())
        );
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            Did::Done
        );
        queue.reply_to(&compare(), images(), &home, &pane);
        let pair = queue.lines(&home, &pane);
        assert!(pair.len() <= usize::from(pane.rows));
        assert!(drawn(pair.clone()).contains("32×16"));
        assert!(drawn(pair.clone()).contains("64×30"));
        let labels = |name: &str| {
            pair.iter()
                .position(|line| line.text().contains(name))
                .unwrap()
        };
        assert_eq!(labels("32×16") < labels("64×30"), width <= PHONE);
        for label in ["Before", "After", "Both", "Back"] {
            assert!(
                pair.iter().any(|line| line.text().contains(label)),
                "{width} {label}"
            );
        }
        for (code, visible, hidden) in [
            (Code::Left, "32×16", "64×30"),
            (Code::Right, "64×30", "32×16"),
        ] {
            assert_eq!(press_in(&mut queue, &home, &[code], &pane), Did::Done);
            let words = drawn(queue.lines(&home, &pane));
            assert!(
                words.contains(visible) && !words.contains(hidden),
                "{words}"
            );
        }
        press_in(&mut queue, &home, &[Code::Enter], &pane);
        assert_eq!(queue.lines(&home, &pane), pair);
        assert!(!format!("{queue:?}").contains("iVBOR"));
        assert!(!queue.save().to_string().contains("iVBOR"));
        press_in(&mut queue, &home, &[Code::Esc], &pane);
        assert_eq!(queue.lines(&home, &pane), original);
        assert_eq!(
            press_in(
                &mut queue,
                &home,
                &[Code::Right, Code::Right, Code::Enter],
                &pane
            ),
            answer("store", Given::One("0".into()))
        );
    }
}

// [queue.show-all] Without graphics the decision, consequence, and choices stay readable.
#[test]
fn comparison_without_graphics_never_requests_image_bytes() {
    let home = home([question()]);
    let mut queue = entered(&home);
    let original = draw(&queue, &home, PHONE);
    assert_eq!(tap(&mut queue, &home, "Compare"), Did::Done);
    let fallback = draw(&queue, &home, PHONE);
    assert!(
        fallback.contains("Rex") && fallback.contains("Postgres keeps"),
        "{fallback}"
    );
    assert!(foot(&queue, &home, PHONE).contains("Esc"));
    press(&mut queue, &home, &[Code::Esc]);
    assert_eq!(draw(&queue, &home, PHONE), original);
}

// [queue.person-answers] A choice can have the same name as a built-in action.
#[test]
fn numbered_answers_never_replace_controls_or_change_what_is_sent() {
    let mut need = question();
    need.text = "Next step?".into();
    need.detail = Some("Request info defers work.".into());
    let choices = [
        ("0", "Request info"),
        ("1", "Compare"),
        ("2", "Other…"),
        ("3", "Later"),
        ("4", "Open"),
        ("other", "Other…"),
    ];
    need.reply = Reply::One {
        answers: answers(&choices),
    };
    let home = home([need]);
    for width in [27, PHONE, WIDE] {
        let pane = cx(width);
        let mut queue = entered(&home);
        let lines = queue.lines(&home, &pane);
        for (i, &(id, name)) in choices[..5].iter().enumerate() {
            let label = format!("{}. {name}", i + 1);
            assert_eq!(
                tap_in(&mut entered(&home), &home, &lines, &label, &pane),
                answer("store", Given::One(id.into()))
            );
        }
        assert_eq!(
            tap_in(&mut queue, &home, &lines, "Compare", &pane),
            Did::Done
        );
        assert!(draw(&queue, &home, width).contains("Rex"));
        press_in(&mut queue, &home, &[Code::Esc], &pane);
        assert_eq!(
            tap_in(&mut queue, &home, &lines, "Request info", &pane),
            Did::Done
        );
        assert!(queue.has_input(&home, &pane));
        press_in(&mut queue, &home, &[Code::Esc, Code::Right], &pane);
        assert!(draw(&queue, &home, width).contains("[1. Request info]"));
        assert!(foot(&queue, &home, width).contains("1. Request info"));
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            answer("store", Given::One("0".into()))
        );
    }
}

// [queue.person-answers] [screen.widths] A recommendation cannot impersonate the default control.
#[test]
fn a_recommended_request_info_choice_stays_distinct_from_the_editor() {
    let mut need = question();
    need.decision.as_mut().unwrap().comparison = false;
    need.text = "Next step?".into();
    need.detail = Some(
        "Recommendation · Request info\nConsequence · Defers work\nRevision 123456789abc".into(),
    );
    need.reply = Reply::One {
        answers: answers(&[("0", "Request info"), ("1", "Stop"), ("other", "Other…")]),
    };
    for cols in [40, 80] {
        let mut screen = at_the_queue((cols, 32), feed([need.clone()]));
        assert_eq!(lit(screen.frame()).as_deref(), Some("Request info"));
        assert_eq!(answered(&mut screen, pressed(Code::Right), 3_000), NONE);
        assert_eq!(lit(screen.frame()).as_deref(), Some("1. Request info"));
        assert_eq!(
            answered(&mut screen, pressed(Code::Enter), 4_000),
            ["store"]
        );
    }
}

// [queue.show-all] [screen.guard] A clipped continuation can appear without the first row.
#[test]
fn each_wrapped_answer_row_identifies_its_choice_and_keeps_its_target() {
    let mut need = question();
    need.reply = Reply::One {
        answers: answers(&[("0", "Defer until tomorrow Request info"), ("1", "Stop")]),
    };
    let home = home([need]);
    let need = &home.needs[0];
    let action = target(Choice::Answer(0), need);
    for width in [9, 16, 23] {
        let pane = cx(width);
        let mut queue = entered(&home);
        let lines = queue.lines(&home, &pane);
        let mut parts = Vec::new();
        for line in &lines {
            for piece in &line.left {
                if let Piece::Text {
                    text,
                    tap: Some(tap),
                    ..
                } = piece
                    && tap.0 == action
                {
                    assert!(piece.width() <= usize::from(under(&pane).width) + 2);
                    let prefix = if parts.is_empty() { "1. " } else { "1↳ " };
                    assert!(text.trim().starts_with(prefix), "{width} {text}");
                    parts.push((line, text.trim()));
                }
            }
        }
        assert!(parts.len() > 1);
        let (line, words) = parts.pop().unwrap();
        assert_eq!(
            tap_in(&mut queue, &home, std::slice::from_ref(line), words, &pane),
            answer("store", Given::One("0".into()))
        );
    }
}

// [queue.person-answers] A question for the agent leaves the person's answer untouched.
#[test]
fn request_info_and_other_have_separate_fields_and_destinations() {
    let mut home = home([question()]);
    let mut queue = entered(&home);
    let pane = cx(PHONE);
    tap(&mut queue, &home, "Other…");
    queue.paste("Use SQLite", &home, &pane);
    press(&mut queue, &home, &[Code::Esc]);
    assert_eq!(tap(&mut queue, &home, "Request info"), Did::Done);
    assert!(queue.has_input(&home, &pane));
    assert!(queue.field().unwrap().is_empty());
    assert_eq!(queue.paste("How much memory?", &home, &pane), Did::Done);
    assert_eq!(press(&mut queue, &home, &[Code::Esc]), Did::Done);
    assert!(draw(&queue, &home, PHONE).contains("Use SQLite"));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert_eq!(queue.field().unwrap().text(), "How much memory?");
    let request = HomeRequest::RequestInfo {
        need: "store".into(),
        seen: "1".into(),
        text: vapor_proto::home::AnswerDraft("How much memory?".into()),
    };
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        ask(request.clone())
    );
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Try again.".into(),
    };
    queue.reply_to(&request, refused, &home, &pane);
    assert_eq!(queue.field().unwrap().text(), "How much memory?");
    assert_eq!(
        tap(&mut queue, &home, "Send question"),
        ask(request.clone())
    );
    queue.reply_to(&request, HomeReply::Done, &home, &pane);
    assert!(!draw(&queue, &home, PHONE).contains("Redis"));
    home.needs[0].decision.as_mut().unwrap().requested = true;
    home.needs[0].reply = Reply::Pane;
    home.needs[0].seen = "2".into();
    queue.changed(&home, &pane);
    let waiting = draw(&queue, &home, PHONE);
    assert!(
        waiting.contains("Waiting") && waiting.contains("Compare"),
        "{waiting}"
    );
    assert!(!waiting.contains("Request info"));
    assert!(!queue.has_input(&home, &pane));
    assert!(queue.sent.is_empty());
}

// [queue.person-answers] [screen.guard] A different revision can never inherit a draft or its tap.
#[test]
fn replacement_drops_comparisons_and_question_targets() {
    let mut home = home([question()]);
    let mut queue = entered(&home);
    let pane = Cx {
        pictures: true,
        ..cx(WIDE)
    };
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        ask(compare())
    );
    home.needs[0].seen = "2".into();
    queue.changed(&home, &pane);
    queue.reply_to(&compare(), images(), &home, &pane);
    assert!(!drawn(queue.lines(&home, &pane)).contains("32×16"));
    assert_eq!(
        press(&mut queue, &home, &[Code::Right, Code::Enter]),
        Did::Done
    );
    queue.paste("Show the query plan", &home, &pane);
    let old = queue.lines(&home, &pane);
    home.needs[0].seen = "3".into();
    queue.changed(&home, &pane);
    assert_eq!(
        tap_in(&mut queue, &home, &old, "Send question", &pane),
        Did::Done
    );
    assert!(!queue.has_input(&home, &pane));
    tap(&mut queue, &home, "Request info");
    assert!(queue.field().unwrap().is_empty());
}

// [queue.changed] [queue.person-answers] An edit below the client has its
// own version for copying. The evidence and follow-up stay on the decision.
#[test]
fn pane_edits_do_not_replace_the_decision_or_the_question_for_the_agent() {
    let mut home = home([question()]);
    let pane = Cx {
        pictures: true,
        ..cx(WIDE)
    };
    let mut queue = entered(&home);
    let offered = |nonce| {
        let mut need = question();
        need.seen = vapor_proto::below::pane_version(nonce, &need);
        need.decision = Some(
            serde_json::from_value(serde_json::json!({
                "comparison": true, "requested": false, "original": "1"
            }))
            .unwrap(),
        );
        let Reply::One { answers } = &mut need.reply else {
            unreachable!()
        };
        let write = answers.last_mut().unwrap();
        write.id = vapor_proto::home::EDIT_DRAFT.into();
        write.label = "Edit draft…".into();
        need
    };
    let mut alerts = crate::run::needs::RexNeeds::default();
    assert!(alerts.update(&home.needs, 0).is_some());
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        ask(compare())
    );
    home.needs[0] = offered(7);
    queue.changed(&home, &pane);
    queue.reply_to(&compare(), images(), &home, &pane);
    assert!(drawn(queue.lines(&home, &pane)).contains("32×16"));
    assert!(alerts.update(&home.needs, 500).is_none());
    press_in(&mut queue, &home, &[Code::Esc], &pane);
    let view = drawn(queue.lines(&home, &pane));
    for label in ["Compare", "Request info", "Edit draft…", "Postgres"] {
        assert!(view.contains(label), "{view}");
    }
    tap(&mut queue, &home, "Request info");
    queue.paste("What about reads?", &home, &pane);
    for next in [offered(8), question(), offered(9)] {
        home.needs[0] = next;
        queue.changed(&home, &pane);
        assert_eq!(queue.field().unwrap().text(), "What about reads?");
        assert!(alerts.update(&home.needs, 1200).is_none());
    }
    let request = HomeRequest::RequestInfo {
        need: "store".into(),
        seen: "1".into(),
        text: vapor_proto::home::AnswerDraft("What about reads?".into()),
    };
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        ask(request.clone())
    );
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Try again.".into(),
    };
    queue.reply_to(&request, refused, &home, &pane);
    assert_eq!(queue.field().unwrap().text(), "What about reads?");
    press_in(&mut queue, &home, &[Code::Esc], &pane);
    let read = HomeRequest::ReadAnswer {
        need: "store".into(),
        seen: home.needs[0].seen.clone(),
    };
    assert_eq!(tap(&mut queue, &home, "Edit draft…"), ask(read));
    home.needs[0] = question();
    home.needs[0].seen = "2".into();
    queue.changed(&home, &pane);
    assert!(alerts.update(&home.needs, 1800).is_some());
    tap(&mut queue, &home, "Request info");
    assert!(queue.field().unwrap().is_empty());
}

// [queue.person-answers] Permission and native requests keep their original controls.
#[test]
fn ordinary_questions_only_and_no_default_answer_below_a_session() {
    let mut guarded = question();
    guarded.kind = NeedKind::Permission;
    let mut native = question();
    native.unchecked = true;
    let mut care = question();
    care.care = true;
    for need in [store(), guarded, native, care] {
        let home = home([need]);
        let words = draw(&entered(&home), &home, WIDE);
        assert!(!words.contains("Request info") && !words.contains("Compare"));
    }
    let home = home([question()]);
    let mut queue = Queue {
        below: true,
        ..Queue::default()
    };
    queue.enter(From::Above, &home, &cx(WIDE));
    let words = draw(&queue, &home, WIDE);
    assert!(!words.contains("Request info") && !words.contains("Compare"));
    assert!(!matches!(
        press(&mut queue, &home, &[Code::Enter]),
        Did::And(Then::Ask(_))
    ));
}

fn comparison_theme() -> crate::theme::Theme {
    use crate::theme::{Colors, Rgb, Theme};
    Theme {
        pictures: true,
        colors: Some(Colors {
            ink: Rgb([20; 3]),
            paper: Rgb([255; 3]),
        }),
        ..Theme::default()
    }
}

// [screen.widths] [queue.show-all] The same landscape pair grows across the pane on resize.
#[test]
fn comparison_grows_with_the_terminal_and_escape_restores_home() {
    use crate::paint::Canvas;
    use crate::pictures::Picture;

    let theme = comparison_theme();
    let mut need = question();
    need.text = "Show the range?
The line shows median latency in both versions. The busiest minute can have a low median and a high maximum.
Recommendation · Show the range
Consequence · A shaded band makes spikes visible.
Revision 123456789abc".into();
    let mut home = sample::busy();
    home.needs = vec![need];
    let rows = 32;
    let mut screen = at_the_queue(
        (140, rows),
        FromDaemon::Event(HomeEvent::All(Box::new(home))),
    );
    screen.show_pictures(true);
    let layout = |frame: &Frame| {
        frame
            .rows
            .iter()
            .map(|r| (r.which, r.region, r.margins, r.y))
            .collect::<Vec<_>>()
    };
    let original = layout(screen.frame());
    assert!(original.iter().any(|row| row.0 == Which::Sessions));
    screen.input(pressed(Code::Enter), 3_000);
    let number = screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(n, req) if req == compare() => Some(n),
            _ => None,
        })
        .unwrap();
    screen.daemon(
        FromDaemon::Reply(number, images_at((84, 38), (84, 38))),
        3_100,
    );
    let size = |screen: &mut Screen, cols, rows| {
        screen.resize(cols, rows);
        let frame = screen.frame();
        assert!(frame.rows.iter().all(|r| r.which == Which::Queue));
        for label in ["Before", "After", "Revision 123456789abc", "Back"] {
            assert!(in_queue(frame, label).is_some(), "{cols} {label}");
        }
        let pair = Canvas::new(frame, rows, &theme)
            .pictures
            .into_iter()
            .filter(|p| matches!(p.picture, Picture::Preview { .. }))
            .map(|p| p.placement((10, 20)))
            .collect::<Vec<_>>();
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].1, pair[1].1);
        for &((x, y), (w, h)) in &pair {
            assert!(
                w >= 24 && h >= 5 && x + w <= cols && y + h < rows,
                "{cols} {pair:?}"
            );
        }
        pair
    };
    size(&mut screen, 40, 20);
    size(&mut screen, 40, rows);
    size(&mut screen, 60, rows);
    let regular = size(&mut screen, 80, rows)[0].1;
    let wide = size(&mut screen, 140, rows);
    let ((x, y), (w, h)) = wide[1];
    assert!(
        w >= 62 && h > regular.1 && w > regular.0,
        "{regular:?} {wide:?}"
    );
    // [screen.guard] Search and taps in the gutter cannot reach the hidden session grid.
    screen.input(
        Input::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char('f'))
        }),
        4_000,
    );
    screen.input(
        Input::Tap {
            col: 0,
            row: rows - 2,
        },
        4_500,
    );
    assert_eq!(lit(screen.frame()).as_deref(), Some("Both"));
    screen.input(
        Input::Tap {
            col: x + w / 2,
            row: y + h / 2,
        },
        5_000,
    );
    assert_eq!(lit(screen.frame()).as_deref(), Some("After"));
    screen.input(pressed(Code::Esc), 6_000);
    assert_eq!(layout(screen.frame()), original);
    assert_eq!(lit(screen.frame()).as_deref(), Some("Compare"));
    assert!(
        !asked(&mut screen)
            .iter()
            .any(|r| matches!(r, HomeRequest::Answer { .. } | HomeRequest::Compare { .. }))
    );
}

// [queue.show-all] [screen.guard] Use the shipping key handler, layout and Kitty writer.
#[test]
fn screen_loads_two_images_once_and_releases_them_on_escape() {
    use crate::paint::{Canvas, Painter};
    use crate::pictures::Picture;

    let theme = comparison_theme();
    let rows = 32;
    for cols in [40, 60, 80, 140] {
        let mut screen = at_the_queue((cols, rows), feed([question()]));
        screen.show_pictures(true);
        assert_eq!(lit(screen.frame()).as_deref(), Some("Compare"));
        screen.input(pressed(Code::Enter), 3_000);
        let number = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, req) if req == compare() => Some(n),
                Effect::Ask(_, HomeRequest::Answer { .. }) => panic!("unexpected answer"),
                _ => None,
            })
            .expect("only an explicit comparison fetches images");
        let reply = images();
        let HomeReply::Comparison { images } = &reply else {
            unreachable!()
        };
        let png = images.before.clone();
        screen.daemon(FromDaemon::Reply(number, reply), 3_100);
        let previews = |screen: &mut Screen| {
            Canvas::new(screen.frame(), rows, &theme)
                .pictures
                .into_iter()
                .filter_map(|p| {
                    let ((x, y), (w, h)) = p.placement((10, 20));
                    let Picture::Preview { cells, rows, .. } = p.picture else {
                        return None;
                    };
                    assert!(cells > 0 && rows > 0 && p.x + cells <= cols && p.y + rows <= 32);
                    assert!(x >= p.x && y >= p.y && x + w <= p.x + cells && y + h <= p.y + rows);
                    Some((p.x, p.y, w))
                })
                .collect::<Vec<_>>()
        };
        let pair = previews(&mut screen);
        assert_eq!(
            pair.len(),
            2,
            "{cols} columns, {:?}",
            on_screen(screen.frame())
        );
        // The 64-pixel After image must be twice as wide as Before,
        // within Kitty's one-cell rounding error, in either layout.
        assert!(
            pair[1].2.abs_diff(pair[0].2 * 2) <= 1,
            "{cols} columns, {pair:?}"
        );
        if cols == 40 {
            assert!(pair[0].1 < pair[1].1 && pair[0].0 == pair[1].0);
        } else if cols == 80 {
            assert!(pair[0].0 < pair[1].0 && pair[0].1 == pair[1].1);
        }
        let mut painter = Painter::new(theme);
        let first = painter.draw(screen.frame(), rows, 3_100);
        assert_eq!(first.matches(&png).count(), 1);
        assert!(painter.draw(screen.frame(), rows, 3_100).is_empty());
        for (ms, code, count) in [
            (4_000, Code::Right, 1),
            (5_000, Code::Left, 1),
            (6_000, Code::Enter, 2),
        ] {
            screen.input(pressed(code), ms);
            assert_eq!(
                previews(&mut screen).len(),
                count,
                "{cols} columns, {code:?}"
            );
            assert!(!painter.draw(screen.frame(), rows, ms).contains(&png));
        }
        screen.input(pressed(Code::Esc), 7_000);
        assert!(previews(&mut screen).is_empty());
        assert!(
            painter
                .draw(screen.frame(), rows, 7_000)
                .matches("d=I,")
                .count()
                >= 2
        );
        assert!(
            !asked(&mut screen)
                .iter()
                .any(|r| matches!(r, HomeRequest::Answer { .. }))
        );
    }
}

// [screen.restart] The upgrade grace period protects a question, including during a disconnect.
#[test]
fn restart_gives_the_person_a_minute_to_finish_requesting_info() {
    let mut screen = at_the_queue((80, 28), feed([question()]));
    screen.input(pressed(Code::Right), 3_000);
    screen.input(pressed(Code::Enter), 3_500);
    let words = "What happens after";
    screen.input(Input::Paste(words.into()), 4_000);
    assert!(in_queue(screen.frame(), "Send question").is_some());
    assert_eq!(screen.restart_at(), 64_000);
    screen.daemon(
        FromDaemon::Offline {
            words: "Away".into(),
            stuck: true,
        },
        5_000,
    );
    screen.frame();
    assert_eq!(screen.restart_at(), 64_000);
    assert!(
        !serde_json::to_string(&screen.save(None))
            .unwrap()
            .contains(words)
    );
}

// [screen.restart] An answer that Home can restore does not hold an upgrade.
#[test]
fn a_saved_answer_does_not_delay_restart() {
    let mut screen = at_the_queue((80, 28), feed([name()]));
    screen.input(Input::Paste("Saved answer".into()), 4_000);
    assert!(
        screen.saved_parts()["queue"]
            .to_string()
            .contains("Saved answer")
    );
    assert_eq!(screen.restart_at(), 0);
}

// [queue.person-answers] [screen.guard] Two presses only ask the agent once.
#[test]
fn screen_requests_information_without_answering_or_saving_the_question() {
    for cols in [40, 60, 80, 140] {
        let mut screen = at_the_queue((cols, 28), feed([question()]));
        screen.input(pressed(Code::Right), 3_000);
        assert_eq!(lit(screen.frame()).as_deref(), Some("Request info"));
        screen.input(pressed(Code::Enter), 3_500);
        let text = "What happens after a restart?";
        screen.input(Input::Paste(text.into()), 4_000);
        assert!(
            in_queue(screen.frame(), "Send question").is_some(),
            "{cols}"
        );
        assert!(
            !serde_json::to_string(&screen.save(None))
                .unwrap()
                .contains(text)
        );
        screen.input(pressed(Code::Enter), 5_000);
        screen.input(pressed(Code::Enter), 5_001);
        let actions: Vec<_> = asked(&mut screen)
            .into_iter()
            .filter(|r| {
                matches!(
                    r,
                    HomeRequest::Answer { .. } | HomeRequest::RequestInfo { .. }
                )
            })
            .collect();
        assert_eq!(
            actions,
            vec![HomeRequest::RequestInfo {
                need: "store".into(),
                seen: "1".into(),
                text: vapor_proto::home::AnswerDraft(text.into())
            }]
        );
    }
}

// [queue.person-answers] [queue.show-all] Errors retain the question and omit the entire pair.
#[test]
fn one_bad_image_or_a_late_reply_never_appears_in_the_queue() {
    let home = home([question()]);
    let pane = Cx {
        pictures: true,
        ..cx(WIDE)
    };
    let mut queue = entered(&home);
    let mut broken = images();
    let HomeReply::Comparison { images: bad } = &mut broken else {
        unreachable!()
    };
    bad.after = "https://example.invalid/secret".into();
    for reply in [
        broken,
        HomeReply::Refused {
            why: Refusal::Gone,
            say: "Changed.".into(),
        },
    ] {
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            ask(compare())
        );
        assert_eq!(queue.reply_to(&compare(), reply, &home, &pane), Did::Done);
        let view = drawn(queue.lines(&home, &pane));
        assert!(
            view.contains("Postgres keeps") && view.contains("Back"),
            "{view}"
        );
        assert!(!view.contains("32×16") && !view.contains("secret"));
        press_in(&mut queue, &home, &[Code::Esc], &pane);
    }
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        ask(compare())
    );
    press_in(&mut queue, &home, &[Code::Esc], &pane);
    queue.reply_to(&compare(), images(), &home, &pane);
    assert!(!queue.open());
    assert!(!drawn(queue.lines(&home, &pane)).contains("32×16"));
}

// [queue.person-answers] Long or empty questions stay in the editor. Neither becomes an answer.
#[test]
fn only_a_deliberate_nonempty_question_can_leave_the_editor() {
    let mut question = question();
    question.decision.as_mut().unwrap().comparison = false;
    let home = home([question]);
    let mut queue = entered(&home);
    for text in [
        "  ",
        &"a".repeat(vapor_proto::home::DECISION_INFO_CHARS + 1),
    ] {
        tap(&mut queue, &home, "Request info");
        assert!(queue.field().unwrap().set(text));
        assert!(matches!(
            press(&mut queue, &home, &[Code::Enter]),
            Did::And(Then::Say(_))
        ));
        assert_eq!(queue.field().unwrap().text(), text);
        press(&mut queue, &home, &[Code::Esc]);
    }
    assert_eq!(tap(&mut queue, &home, "Other…"), Did::Done);
    queue.paste("Keep both", &home, &cx(WIDE));
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        answer("store", Given::Text("Keep both".into()))
    );
}

fn stopped_question() -> Screen {
    let mut screen = at_the_queue((80, 28), feed([question()]));
    screen.input(pressed(Code::Right), 3_000);
    screen.input(pressed(Code::Enter), 3_500);
    assert!(in_queue(screen.frame(), "Send question").is_some());
    screen.input(Input::PasteStopped("first fragment ".into()), 4_000);
    assert!(screen.paste_stopped());
    assert!(in_queue(screen.frame(), "first fragment").is_some());
    screen
}

// [queue.changed] [screen.guard] Both terminal encodings of a delayed paste are private.
#[test]
fn a_stopped_question_never_continues_in_the_prompt_or_another_revision() {
    for offline in [true, false] {
        for tail in [
            pressed(Code::Char('x')),
            Input::Paste("private remainder".into()),
        ] {
            let mut screen = stopped_question();
            let (event, ms) = if offline {
                (
                    FromDaemon::Offline {
                        words: "Away".into(),
                        stuck: true,
                    },
                    4_001,
                )
            } else {
                // A revision waits for the typing pause. A lost feed interrupts immediately.
                let mut changed = question();
                changed.seen = "2".into();
                (feed([changed]), 4_501)
            };
            screen.daemon(event, ms);
            // The rest can arrive before the first disconnected or replaced frame is shown.
            screen.input_at(tail, ms + 1, ms + 1);
            screen.input_at(Input::PasteEnd, ms + 2, ms + 2);
            assert!(!screen.paste_stopped());
            assert_eq!(
                screen.saved_parts()["prompt"]["field"]["text"],
                "",
                "offline {offline}"
            );
            let saved = serde_json::to_string(&screen.save(None)).unwrap();
            assert!(!saved.contains("first fragment") && !saved.contains("private remainder"));
            let frame = screen.frame();
            assert!(in_queue(frame, "Send question").is_none());
            assert!(!asked(&mut screen).iter().any(|request| matches!(
                request,
                HomeRequest::Answer { .. }
                    | HomeRequest::RequestInfo { .. }
                    | HomeRequest::Start { .. }
            )));
        }
    }
}

// [queue.person-answers] A slow paste can finish in the same follow-up editor.
#[test]
fn a_stopped_question_can_finish_in_its_original_editor() {
    let mut screen = stopped_question();
    screen.input(pressed(Code::Char('x')), 4_002);
    screen.input(Input::PasteEnd, 4_003);
    assert!(in_queue(screen.frame(), "first fragment x").is_some());
    assert_eq!(screen.saved_parts()["prompt"]["field"]["text"], "");
}

// [queue.show-all] [screen.guard] A lost feed removes images even during inspection.
#[test]
fn disconnection_ends_inspection_and_keeps_an_unsent_question_local() {
    let offline = || FromDaemon::Offline {
        words: "Disconnected".into(),
        stuck: false,
    };
    for cols in [40, 80] {
        let mut screen = at_the_queue((cols, 28), feed([question()]));
        screen.show_pictures(true);
        screen.frame();
        screen.input(pressed(Code::Enter), 3_000);
        let n = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::Compare { .. }) => Some(n),
                _ => None,
            })
            .unwrap();
        screen.daemon(FromDaemon::Reply(n, images()), 3_100);
        screen.input(pressed(Code::Left), 4_000);
        let preview =
            |screen: &mut Screen| spots(screen.frame()).any(|s| matches!(s.what, What::Preview(_)));
        assert!(preview(&mut screen));
        screen.daemon(offline(), 4_001);
        assert!(!preview(&mut screen));
        screen.daemon(feed([question()]), 5_000);
        assert!(!preview(&mut screen));

        let mut screen = at_the_queue((cols, 28), feed([question()]));
        screen.input(pressed(Code::Right), 3_000);
        screen.input(pressed(Code::Enter), 3_500);
        screen.input(Input::Paste("How much memory?".into()), 4_000);
        screen.daemon(offline(), 4_001);
        assert!(in_queue(screen.frame(), "How much memory?").is_none());
        screen.input(pressed(Code::Enter), 4_800);
        assert!(!asked(&mut screen).iter().any(|req| matches!(
            req,
            HomeRequest::Answer { .. } | HomeRequest::RequestInfo { .. }
        )));
        screen.daemon(feed([question()]), 5_500);
        let (col, row) = in_queue(screen.frame(), "Request info").unwrap();
        screen.input(Input::Tap { col: col + 2, row }, 6_500);
        assert!(in_queue(screen.frame(), "How much memory?").is_some());
    }
}

// [queue.person-answers] A mission result and a pending follow-up both wait for review.
#[test]
fn a_result_and_a_waiting_decision_need_no_answer() {
    let mut waiting = question();
    waiting.decision.as_mut().unwrap().requested = true;
    waiting.reply = Reply::Pane;
    let result = finished_mission("DNS verified.");
    for items in [[result.clone(), waiting.clone()], [waiting, result]] {
        let mut home = home(items);
        let queue = entered(&home);
        for width in [27, PHONE, WIDE] {
            let words = heading(&queue, &home, width);
            assert!(words.contains("Updates") && words.contains('2'), "{words}");
            assert!(!words.contains("Needs you"), "{words}");
        }
        home.needs.push(keys());
        assert!(heading(&entered(&home), &home, WIDE).contains("Needs you"));
    }
}

// [queue.person-answers] The waiting decision carries no default answer on any surface.
#[test]
fn waiting_is_a_review_even_if_the_old_answer_buttons_reappear() {
    let mut need = question();
    need.decision.as_mut().unwrap().requested = true;
    assert!(!stops(&need));
    assert_eq!(kinds(&[&need], false, 2), "1 to look at");
    #[cfg(feature = "desktop")]
    assert!(desktop_form(&need).is_none());
    let home = home([need]);
    for below in [true, false] {
        let mut queue = Queue {
            below,
            ..Queue::default()
        };
        queue.enter(From::Above, &home, &cx(WIDE));
        let words = draw(&queue, &home, WIDE);
        assert!(words.contains("Waiting"), "{words}");
        assert!(!words.contains("Redis") && !words.contains("Request info"));
        assert!(!heading(&queue, &home, WIDE).contains("Needs you"));
        assert!(!queue.has_input(&home, &cx(WIDE)));
    }
}

// [queue.person-answers] A second Enter cannot open a session or put off a waiting decision.
#[test]
fn a_waiting_question_without_images_requires_an_explicit_navigation_choice() {
    let mut need = question();
    need.decision = Some(Decision {
        requested: true,
        comparison: false,
        original: None,
    });
    need.reply = Reply::Pane;
    let home = home([need]);
    let mut queue = entered(&home);
    assert!(!matches!(
        press(&mut queue, &home, &[Code::Enter]),
        Did::And(Then::Ask(_))
    ));
    assert!(matches!(
        press(&mut queue, &home, &[Code::Right, Code::Enter]),
        Did::And(Then::Ask(HomeRequest::Open { .. }))
    ));
}

// [queue.changed] A waiting update disarms the highlight even if the feed reuses its version.
#[test]
fn the_old_answer_does_not_regain_focus_after_a_waiting_update() {
    let mut home = home([question()]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Right, Code::Right]);
    assert!(draw(&queue, &home, WIDE).contains("[1. Redis]"));
    for requested in [true, false] {
        home.needs[0].decision.as_mut().unwrap().requested = requested;
        queue.changed(&home, &cx(WIDE));
        assert!(!draw(&queue, &home, WIDE).contains("[1. Redis]"));
    }
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert!(queue.sent.is_empty());
}
