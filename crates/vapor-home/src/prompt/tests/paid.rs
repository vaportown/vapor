// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::keys::Input;
use crate::link::FromDaemon;
use crate::openrouter::launch::{Charge, Check, Prepare, Preview, Quote, Selection};
use crate::paint::Canvas;
use crate::run::Event;
use crate::screen::{Effect, Screen, with_prompt};
use crate::theme::Theme;
use std::sync::mpsc::{Receiver, channel};
use vapor_proto::home::{HomeEvent, OpenRouterReview};

const FAMILY: Family = Family::Kimi;
const MODEL: &str = "lab/coder";
const WORK: &str = "Check the build";

fn quote(selected: Selection, check: Check) -> Result<Preview, String> {
    assert!(!matches!(check, Check::Resolve(_)));
    Ok(Preview::Ready(Quote {
        review: OpenRouterReview {
            fallback: selected.fallback,
            model: selected.model,
            terms: [13; 32],
            permissions: vapor_proto::session_approval::PermissionMode::Off,
            continue_turns: true,
        },
        input_per_million: "$0.075".into(),
        output_per_million: "$2".into(),
        hold: "$0.004256".into(),
        weekly_left: Some("$12.34".into()),
        strict_zdr: false,
        read_only: false,
        steps: 24,
    }))
}

fn release(home: &mut Home, id: &str) {
    home.models
        .iter_mut()
        .flat_map(|row| &mut row.models)
        .find(|model| model.family == FAMILY)
        .unwrap()
        .release = Some(id.into());
}

fn choose(t: &mut Try) {
    t.press("tab");
    t.tap(FAMILY.name());
}

fn fresh(cols: u16, prepare: Prepare) -> (Screen, Receiver<Event>) {
    let (updates, events) = channel();
    let mut prompt = Prompt::default();
    prompt.openrouter.source = Some((|| Ok(Box::new(super::openrouter::Offers)), updates.clone()));
    prompt.paid.source = Some((prepare, updates));
    prompt.me = None;
    let mut screen = Screen::new(with_prompt(prompt), None, None);
    screen.clock(NOW, 0);
    screen.resize(cols, 24);
    let mut home = sample();
    home.choices.folders = vec!["/src/api".into()];
    crate::sample::name_models(&mut home);
    release(&mut home, MODEL);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
    screen.input(Input::Paste(WORK.into()), 100);
    (screen, events)
}

fn open(cols: u16, prepare: Prepare) -> (Screen, Receiver<Event>) {
    let (mut screen, events) = fresh(cols, prepare);
    screen.input(Input::Key(Key::plain(Code::Tab)), 300);
    // Down visits each visible row. Narrow panes can wrap a client over several rows. The last
    // row names the release of the highlighted model.
    for _ in 0..24 {
        if draw(&mut screen).contains(MODEL) {
            break;
        }
        screen.input(Input::Key(Key::plain(Code::Down)), 300);
    }
    assert!(events.try_recv().is_err());
    let text = draw(&mut screen);
    assert!(text.contains(MODEL) && text.contains("choose"), "{text}");
    screen.input(enter(), 900);
    assert!(starts(&mut screen).is_empty());
    (screen, events)
}

fn enter() -> Input {
    Input::Key(Key::plain(Code::Enter))
}

fn draw(screen: &mut Screen) -> String {
    Canvas::new(screen.frame(), 24, &Theme::default())
        .grid
        .text()
}

fn capture(cols: u16, rows: u16, text: &str) {
    if std::env::var_os("VAPOR_TEST_PAID_FRAMES").is_some() {
        eprintln!("{cols}×{rows}\n{text}");
    }
}

fn wake(events: &Receiver<Event>) {
    assert!(matches!(
        events.recv_timeout(std::time::Duration::from_secs(3)),
        Ok(Event::Learned)
    ));
}

fn learned(screen: &mut Screen, events: &Receiver<Event>, ms: u64) {
    wake(events);
    screen.learned(ms);
}

fn starts(screen: &mut Screen) -> Vec<(u64, HomeRequest)> {
    screen
        .effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Ask(
                number,
                request @ (HomeRequest::Start { .. }
                | HomeRequest::StartInProject { .. }
                | HomeRequest::StartOpenRouter { .. }),
            ) => Some((number, request)),
            _ => None,
        })
        .collect()
}

fn tap(screen: &mut Screen, word: &str) -> Input {
    screen
        .frame()
        .rows
        .iter()
        .find_map(|row| {
            row.spots.iter().find_map(|s| match &s.what {
                What::Words(t, _) if t.as_str().contains(word) && s.tap.is_some() => {
                    Some(Input::Tap {
                        col: s.x,
                        row: row.y,
                    })
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("Missing {word}"))
}

// [limit.other-client] [prompt.start] A paid substitute uses the paid review path.
#[test]
fn paid_fallback_keeps_a_draft_when_a_subscription_recovers() {
    for recovered in [false, true] {
        let (updates, events) = channel();
        let mut prompt = Prompt::default();
        prompt.paid.source = Some((quote, updates));
        let mut screen = Screen::new(with_prompt(prompt), None, None);
        screen.clock(NOW, 0);
        screen.resize(92, 24);
        let mut home = sample();
        home.choices.folders = vec!["/src/api".into()];
        crate::sample::name_models(&mut home);
        home.models
            .iter_mut()
            .flat_map(|r| &mut r.models)
            .find(|m| m.family == Family::Mistral)
            .unwrap()
            .release = Some("mistralai/mistral-5-flash".into());
        let mut choice = home.choices.default.clone();
        choice.target = Target::Model(Family::Mistral);
        choice.effort = None;
        choice.ultra = false;
        home.choices.instead = Some(vapor_proto::home::Instead {
            choice,
            why: "Subscriptions are full".into(),
        });
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))), 0);
        screen.input(Input::Paste(WORK.into()), 100);
        learned(&mut screen, &events, 500);
        let text = draw(&mut screen);
        assert!(text.contains("start paid"), "{text}");
        if recovered {
            home.choices.instead = None;
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 800);
            draw(&mut screen);
        }
        screen.input(enter(), 1_500);
        let requests = starts(&mut screen);
        if recovered {
            assert!(requests.is_empty(), "{requests:?}");
            assert!(draw(&mut screen).contains(WORK));
        } else {
            assert!(
                matches!(requests.as_slice(), [(_, HomeRequest::StartOpenRouter {review:Some(review),..})] if review.fallback),
                "{requests:?}"
            );
        }
    }
}

// [screen.guard] [screen.widths] [screen.tap] [prompt.start]
#[test]
fn paid_start_requires_the_visible_quote_at_the_time_of_the_key_or_tap() {
    for (cols, rows) in [
        (40, 12),
        (40, 24),
        (54, 24),
        (60, 24),
        (80, 24),
        (92, 24),
        (120, 24),
        (219, 24),
    ] {
        let (mut screen, events) = open(cols, quote);
        screen.resize(cols, rows);
        screen.input(enter(), 1_500);
        assert!(starts(&mut screen).is_empty());
        learned(&mut screen, &events, 2_000);
        screen.input_at(enter(), 2_600, 1_980);
        assert!(starts(&mut screen).is_empty());
        let text = Canvas::new(screen.frame(), rows, &Theme::default())
            .grid
            .text();
        capture(cols, rows, &text);
        for required in [
            WORK,
            MODEL,
            "/src/api",
            "$0.075",
            "$2",
            "$0.004256",
            "hold/request",
            "$12.34 left this week",
            "Linked",
            "ZDR",
            "safety",
            "Review",
            "24",
            "retry may cost extra",
            "start paid",
        ] {
            assert!(text.contains(required), "{cols} {required}\n{text}");
        }
        assert_eq!(text.matches(MODEL).count(), 1, "{text}");
        let button = tap(&mut screen, "start paid");
        screen.input_at(button.clone(), 2_900, 2_800);
        assert!(starts(&mut screen).is_empty());
        let action = if cols == 40 { button } else { enter() };
        screen.input(action, 3_500);
        screen.input(enter(), 3_600);
        assert!(matches!(starts(&mut screen).as_slice(),
            [(_, HomeRequest::StartOpenRouter { choice, prompt, review: Some(review), .. })]
                if prompt == WORK && review.model.as_str() == MODEL && choice.folder.as_deref() == Some("/src/api")
                && choice.target == Target::Model(FAMILY)));
    }
}

// [screen.select] [screen.guard] [prompt.start]
#[test]
fn paid_action_stays_beside_its_price_while_text_is_selected() {
    for cols in [40, 80, 120] {
        let (mut screen, events) = open(cols, quote);
        screen.input(enter(), 1_500);
        learned(&mut screen, &events, 2_000);
        screen.input(Input::Key(Key::plain(Code::All)), 2_600);
        let text = draw(&mut screen);
        assert!(
            text.contains("start paid") && text.contains(MODEL),
            "{text}"
        );
        assert!(!text.contains("selected"), "{text}");
        let copy = Key {
            ctrl: true,
            ..Key::plain(Code::Char('c'))
        };
        screen.input(Input::Key(copy), 3_000);
        assert!(
            screen
                .effects()
                .iter()
                .any(|e| matches!(e, Effect::Copy(text) if text == WORK))
        );
        let text = draw(&mut screen);
        assert!(text.contains("start paid") && text.contains(WORK), "{text}");
        screen.input(enter(), 3_900);
        assert_eq!(starts(&mut screen).len(), 1, "{text}");
    }
}

// [screen.guard] [screen.restart] [prompt.start]
#[test]
fn paid_start_preserves_the_key_but_never_saves_permission() {
    let (mut screen, events) = open(40, quote);
    learned(&mut screen, &events, 1_000);
    screen.resize(40, 8);
    let small = Canvas::new(screen.frame(), 8, &Theme::default())
        .grid
        .text();
    assert!(
        !small.contains("start paid") && small.contains("Enlarge"),
        "{small}"
    );
    screen.input(enter(), 1_700);
    assert!(starts(&mut screen).is_empty());
    screen.resize(40, 24);
    draw(&mut screen);
    screen.input(enter(), 2_500);
    let (number, HomeRequest::StartOpenRouter { key, .. }) = starts(&mut screen).pop().unwrap()
    else {
        panic!()
    };
    let saved = screen.save(None);
    let draft = &saved.parts["prompt"];
    assert!(draft.get("pending").is_none() && draft.get("project_queue").is_none());
    assert!(!draft.to_string().contains("terms"));
    let mut restored = Screen::new(with_prompt(Prompt::default()), Some(saved), None);
    assert!(matches!(restored.effects().as_slice(),
        [Effect::Ask(_, HomeRequest::StartOpenRouter { key: other, review: None, .. })] if &key == other
    ));
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Refused {
                why: Refusal::Rex,
                say: "Try again.".into(),
            },
        ),
        3_000,
    );
    screen.settle(3_000);
    learned(&mut screen, &events, 3_500);
    assert!(draw(&mut screen).contains(WORK));
    screen.input(enter(), 4_100);
    let (
        number,
        HomeRequest::StartOpenRouter {
            key: retry,
            review: Some(_),
            ..
        },
    ) = starts(&mut screen).pop().unwrap()
    else {
        panic!()
    };
    assert_eq!(key, retry);
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Refused {
                why: Refusal::Changed,
                say: "Check the new price.".into(),
            },
        ),
        4_600,
    );
    screen.settle(4_600);
    assert!(!draw(&mut screen).contains("start paid"));
    learned(&mut screen, &events, 5_100);
    assert!(draw(&mut screen).contains(WORK));
    screen.input(enter(), 5_800);
    assert!(
        matches!(starts(&mut screen).as_slice(), [(_, HomeRequest::StartOpenRouter { key: next, review: Some(_), .. })] if &key != next)
    );
}

fn missing<const PRIOR: bool>(selected: Selection, check: Check) -> Result<Preview, String> {
    if check == Check::Resolve([5; 32]) {
        return quote(selected, Check::Refresh);
    }
    Ok(Preview::Resolve {
        charge: Charge::MissingReceipt {
            model: MODEL.into(),
            hold: "$0.123".into(),
            prior_week: PRIOR,
        },
        revision: [5; 32],
    })
}

// [screen.guard] [prompt.start]
#[test]
fn paid_review_of_a_previous_charge_never_starts_the_draft() {
    for (prepare, expected) in [
        (missing::<true> as Prepare, "an earlier week"),
        (missing::<false>, "this week"),
        (
            |selected, check| {
                if check == Check::Resolve([7; 32]) {
                    return quote(selected, Check::Refresh);
                }
                Ok(Preview::Resolve {
                    charge: Charge::Overrun {
                        model: MODEL.into(),
                        charge: "$1.123".into(),
                    },
                    revision: [7; 32],
                })
            },
            "$1.123",
        ),
    ] {
        let (mut screen, events) = open(40, prepare);
        learned(&mut screen, &events, 1_500);
        let text = draw(&mut screen);
        capture(40, 24, &text);
        assert!(
            text.contains("Ctrl+R")
                && text.contains(expected)
                && text.contains("openrouter.ai/activity")
                && text.contains("payment"),
            "{text}"
        );
        let resolve = Input::Key(keys("ctrl+r")[0]);
        for ms in [1_600, 1_800, 2_000, 2_200] {
            screen.input(resolve.clone(), ms);
            assert!(draw(&mut screen).contains("Ctrl+R"));
        }
        screen.input(resolve, 2_700);
        learned(&mut screen, &events, 2_800);
        let text = draw(&mut screen);
        assert!(text.contains(WORK) && text.contains("start paid"), "{text}");
        assert!(starts(&mut screen).is_empty());
        screen.input(enter(), 3_500);
        assert_eq!(starts(&mut screen).len(), 1);
    }
}

// [prompt.start] [prompt.choice] [screen.tap]
#[test]
fn paid_search_keeps_the_selected_id_until_a_reviewed_enter() {
    for cols in [40, 80] {
        let (mut screen, events) = fresh(cols, unlock);
        screen.input(Input::Key(Key::plain(Code::Tab)), 400);
        let search = tap(&mut screen, "Search OpenRouter");
        screen.input(search, 1_000);
        learned(&mut screen, &events, 1_500);
        screen.input(Input::Paste("coder".into()), 2_000);
        let action = tap(&mut screen, if cols == 40 { "choose" } else { MODEL });
        screen.input(action, 2_500);
        learned(&mut screen, &events, 2_800);
        let text = draw(&mut screen);
        capture(cols, 24, &text);
        assert!(
            text.contains(MODEL) && text.contains(WORK) && text.contains("start paid"),
            "{text}"
        );
        assert!(starts(&mut screen).is_empty());
        screen.input(enter(), 3_600);
        assert!(matches!(starts(&mut screen).as_slice(),
            [(_, HomeRequest::StartOpenRouter { choice, review: Some(review), .. })]
                if choice.openrouter_model.as_ref() == Some(&review.model)
                   && review.model.as_str() == MODEL));
    }
}

// [prompt.models] [prompt.choice]
#[test]
fn a_tap_that_leaves_the_search_asks_for_the_price_in_the_new_folder() {
    let mut t = Try::new();
    t.cx.tall = true;
    crate::sample::name_models(&mut t.home);
    release(&mut t.home, MODEL);
    t.home.choices.folders = vec!["/src/api".into(), "/src/site".into()];
    let (updates, events) = channel();
    t.prompt.paid.source = Some((quote, updates));
    let answer = std::sync::Arc::default();
    t.prompt.openrouter.pending = std::sync::Arc::downgrade(&answer);
    t.press("tab");
    t.tap("Kimi K3.1 Pro");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("start paid"), "{}", t.drawn(80));
    t.press("tab");
    t.tap("/src/api");
    t.press("down enter");
    t.tap("Search OpenRouter");
    assert!(matches!(t.prompt.under, Under::OpenRouter(..)));
    let mut lines = t.lines().into_iter();
    let draft = lines.find(|line| line.key == "prompt").unwrap();
    t.prompt.tap_at(&draft.tap.unwrap(), 4, &t.home, &t.cx);
    assert_eq!(folder(&t), "/src/site");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("start paid"), "{}", t.drawn(80));
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
}

// [prompt.choice] [screen.guard]
#[test]
fn paid_late_answer_cannot_change_the_active_project_or_auto_start() {
    let mut t = Try::empty();
    super::projects::enable(&mut t);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((unlock, updates));
    release(&mut t.home, MODEL);
    t.paste("fix orchard.test");
    choose(&mut t);
    assert_eq!(folder(&t), super::projects::ORCHARD);
    // The first answer is on its way. Cancel the project before its wake.
    t.press("esc enter");
    assert_eq!(folder(&t), API);
    for ready in [false, true] {
        wake(&events);
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(t.foot().contains("retry"), ready, "{}", t.drawn(80));
    }
    assert!(t.sent.is_empty());
    assert_eq!(folder(&t), API);
    assert!(t.drawn(80).contains("Unlock"));
    t.tap("Enter retry");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("start paid"));
    assert!(t.sent.is_empty());
}

// [prompt.choice] [prompt.names]
#[test]
fn the_row_below_a_price_offers_esc_only_where_it_undoes_the_folder() {
    let mut t = Try::empty();
    super::projects::enable(&mut t);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((quote, updates));
    release(&mut t.home, MODEL);
    t.paste("/model sonet fix orchard.test");
    choose(&mut t);
    t.press("enter");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("start paid"), "{}", t.foot());
    // Esc takes the question back, makes the name text, and then undoes the folder.
    for undoes in [false, false, true] {
        let foot = t.foot();
        assert_eq!(foot.contains("Esc undo"), undoes, "{foot}");
        assert_eq!(folder(&t), super::projects::ORCHARD);
        t.press("esc");
    }
    assert_eq!(folder(&t), API);
    assert!(t.sent.is_empty());
}

fn unlock(selected: Selection, check: Check) -> Result<Preview, String> {
    match check {
        Check::Preview => Err("Unlock OpenRouter to check the price.".into()),
        Check::Refresh => quote(selected, check),
        Check::Resolve(_) => unreachable!(),
    }
}

// [prompt.names] [prompt.start]
#[test]
fn enter_on_a_name_after_a_command_checks_the_price_as_in_the_list() {
    let mut t = Try::empty();
    crate::sample::name_models(&mut t.home);
    release(&mut t.home, MODEL);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((unlock, updates));
    t.paste(&format!("/model {} {WORK}", FAMILY.name().to_lowercase()));
    t.press("enter");
    assert_eq!((t.text(), t.sent.len()), (WORK, 0));
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("start paid"), "{}", t.foot());
}

// [prompt.names] [prompt.start]
#[test]
fn a_name_after_a_command_comes_before_the_payment() {
    for (command, says, left) in [
        ("/model sonnet ", "Enter choose", WORK.to_owned()),
        ("/effort high ", "Enter choose", WORK.to_owned()),
        (
            "/model sonet ",
            "Enter check name",
            format!("/model sonet {WORK}"),
        ),
    ] {
        let (mut screen, events) = open(80, quote);
        screen.input(enter(), 9_000);
        learned(&mut screen, &events, 9_500);
        assert!(draw(&mut screen).contains("start paid"));
        screen.input(Input::Key(Key::plain(Code::Home)), 10_000);
        screen.input(Input::Paste(command.into()), 10_100);
        let shown = draw(&mut screen);
        assert!(!shown.contains("start paid"), "{command}: {shown}");
        assert!(shown.contains(says), "{command}: {shown}");
        screen.input(enter(), 11_000);
        assert!(starts(&mut screen).is_empty(), "{command}");
        assert!(draw(&mut screen).contains(&left), "{command}");
    }
}

// [prompt.names] [prompt.start]
#[test]
fn the_question_about_a_name_leaves_the_start_to_the_price_below_it() {
    let (mut screen, events) = fresh(80, unlock);
    for (at, letter) in " @kimi ".chars().enumerate() {
        let key = Input::Key(Key::plain(Code::Char(letter)));
        screen.input(key, 1_000 + 100 * at as u64);
    }
    screen.input(Input::Key(Key::plain(Code::Home)), 2_000);
    screen.input(Input::Paste("/model sonet ".into()), 2_100);
    let shown = |screen: &mut Screen| {
        let shown = draw(screen);
        shown.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    screen.input(enter(), 3_000);
    learned(&mut screen, &events, 3_500);
    // The price needs a key first, and then it has to come.
    let only = |screen: &mut Screen, now: &str| {
        let shown = shown(screen);
        assert!(shown.contains("/model doesn't know sonet."), "{shown}");
        assert!(!shown.contains("Enter again"), "{now}: {shown}");
        shown.contains("start paid")
    };
    assert!(!only(&mut screen, "no price"));
    screen.input(enter(), 4_000);
    assert!(!only(&mut screen, "no price yet"));
    learned(&mut screen, &events, 4_500);
    assert!(only(&mut screen, "the price says it"));
    assert!(starts(&mut screen).is_empty());
    screen.input(enter(), 6_000);
    let sent = starts(&mut screen);
    let [(_, HomeRequest::StartOpenRouter { prompt, .. })] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(prompt.trim(), format!("/model sonet {WORK}"));
}

// [prompt.start] [screen.guard] [screen.restart]
#[test]
fn paid_restore_and_early_enter_cannot_request_an_interactive_check() {
    let (mut screen, events) = open(60, unlock);
    learned(&mut screen, &events, 1_200);
    assert!(draw(&mut screen).contains("start paid"));
    let saved = screen.save(None);
    let (updates, events) = channel();
    let mut prompt = Prompt::default();
    prompt.paid.source = Some((unlock, updates));
    let mut screen = Screen::new(with_prompt(prompt), Some(saved), None);
    screen.learned(1_500);
    screen.input(enter(), 2_000);
    learned(&mut screen, &events, 2_400);
    screen.input_at(enter(), 2_700, 2_200);
    let text = draw(&mut screen);
    assert!(text.contains("retry") && text.contains("Unlock"), "{text}");
    assert!(events.try_recv().is_err());
    screen.input(enter(), 3_400);
    learned(&mut screen, &events, 3_600);
    assert!(draw(&mut screen).contains("start paid"));
    assert!(starts(&mut screen).is_empty());
}

// [prompt.choice] [prompt.models] [screen.restart]
#[test]
fn paid_search_survives_a_required_connection_picker_until_a_new_choice() {
    for restart in [false, true] {
        let mut t = Try::new();
        crate::sample::name_models(&mut t.home);
        t.prompt
            .choose_openrouter(MODEL.to_owned().try_into().unwrap());
        t.home.choices.connection_policy.managed = true;
        t.home.choices.connection_policy.connections_only = true;
        t.prompt.changed(&t.home, &t.cx);
        t.press("enter");
        assert!(matches!(t.prompt.under, Under::Models(_)));
        if restart {
            t.restart(None);
        } else {
            t.press("tab");
        }
        t.home.choices.connection_policy = Default::default();
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
        assert!(t.head().contains(MODEL), "{}", t.drawn(60));
    }
}

// [prompt.choice] [prompt.start]
#[test]
fn paid_draft_skips_retired_models_before_quoting() {
    let mut t = Try::new();
    release(&mut t.home, MODEL);
    choose(&mut t);
    let (updates, _events) = channel();
    t.prompt.paid.source = Some((quote, updates));
    let retired = "deepseek/deepseek-v4.1-flash-1214";
    let mut choice = t.prompt.pick.choice(&t.home);
    choice.folder = Some("/src/api".into());
    assert!(matches!(
        t.prompt.paid_choice(&choice, &t.home),
        Some(super::super::paid::Draft::Selected(_))
    ));
    release(&mut t.home, retired);
    assert!(matches!(
        t.prompt.paid_choice(&choice, &t.home),
        Some(super::super::paid::Draft::NeedsModel)
    ));
    choice.target = Target::Model(Family::OpenRouter);
    choice.openrouter_model = Some(retired.to_owned().try_into().unwrap());
    assert!(t.prompt.paid_choice(&choice, &t.home).is_none());
}

// [prompt.choice] [prompt.start]
#[test]
fn paid_check_cannot_offer_a_start_after_the_team_requires_a_connection() {
    let mut t = Try::new();
    release(&mut t.home, MODEL);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((quote, updates));
    choose(&mut t);
    wake(&events);
    t.home.choices.connection_policy.managed = true;
    t.home.choices.connection_policy.connections_only = true;
    t.prompt.changed(&t.home, &t.cx);
    assert!(!t.foot().contains("start paid"));
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
    assert!(events.try_recv().is_err());
}

// [prompt.voice] [prompt.start]
#[test]
fn paid_dictation_finishes_without_granting_permission() {
    let (updates, events) = channel();
    let voice = crate::voice::Voice::pretend();
    let mut t = Try::new();
    t.prompt.voice = Dictation::new(voice.clone(), true);
    t.prompt.paid.source = Some((quote, updates));
    release(&mut t.home, MODEL);
    choose(&mut t);
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    t.press("f2");
    voice.say(r#"{"is":"listening"}"#);
    assert!(t.foot().contains("finish"), "{}", t.foot());
    t.press("enter");
    voice.say(r#"{"is":"over"}"#);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.prompt.wants(&t.home, &t.cx).is_none() && t.sent.is_empty());
    assert!(t.foot().contains("start paid"), "{}", t.foot());
    assert_eq!(t.text(), TEXT);
}

// [prompt.start] [prompt.choice]
#[test]
fn paid_draft_needs_an_explicit_folder_and_valid_release() {
    for (id, folder, action) in [
        (None, Some("/src/api"), "pick model"),
        (Some("bad model"), Some("/src/api"), "pick model"),
        (Some(MODEL), None, "pick folder"),
        (Some(MODEL), Some("relative"), "pick folder"),
    ] {
        let mut t = Try::new();
        let (updates, events) = channel();
        t.prompt.paid.source = Some((quote, updates));
        if let Some(id) = id {
            release(&mut t.home, id);
        }
        t.home.choices.folders = folder.into_iter().map(str::to_owned).collect();
        choose(&mut t);
        assert!(t.foot().contains(action), "{}", t.drawn(80));
        t.press("enter");
        assert!(matches!(
            t.prompt.under,
            Under::Models(_) | Under::Folders(..)
        ));
        assert!(t.sent.is_empty() && events.try_recv().is_err());
        assert_eq!(t.text(), TEXT);
    }
}

// [sessions.reopen] [prompt.start]
#[test]
fn paid_draft_from_closed_explains_where_to_review_it() {
    let mut t = Try::empty();
    release(&mut t.home, MODEL);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((quote, updates));
    let open = HomeRequest::Open {
        session: "old".into(),
        from: None,
        need: None,
    };
    let draft = HomeReply::Draft {
        prompt: WORK.into(),
        choice: Choice {
            openrouter_model: None,
            target: Target::Model(FAMILY),
            effort: None,
            ultra: false,
            folder: Some(API.into()),
            login: None,
        },
    };
    t.prompt.reply_to(&open, draft, &t.home, &t.cx);
    assert!(
        t.line().contains("review the cost in the pane"),
        "{}",
        t.line()
    );
    assert!(t.sent.is_empty());
    t.press("enter");
    assert!(events.try_recv().is_err());
    assert!(matches!(t.sent.as_slice(),
        [HomeRequest::Start { from: Some(id), .. }] if id == "old"));
}

// [prompt.start] [screen.guard]
#[test]
fn paid_retry_requires_a_new_review_even_if_the_key_is_unchanged() {
    let mut t = Try::new();
    release(&mut t.home, MODEL);
    let (updates, events) = channel();
    t.prompt.paid.source = Some((quote, updates.clone()));
    choose(&mut t);
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    t.tap("Enter start paid");
    let [
        HomeRequest::StartOpenRouter {
            key,
            review: Some(first),
            ..
        },
    ] = &t.sent[..]
    else {
        panic!()
    };
    let (key, first) = (key.clone(), first.clone());
    t.prompt.paid.source = Some((|_, _| Ok(Preview::Busy), updates.clone()));
    t.refuse("Check again.");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("retry"));
    assert_eq!(t.text(), TEXT);
    t.prompt.paid.source = Some((
        |selected, resolve| {
            let Preview::Ready(mut next) = quote(selected, resolve)? else {
                unreachable!()
            };
            next.review.terms = [22; 32];
            next.hold = "$1.12".into();
            next.weekly_left = None;
            next.read_only = true;
            next.review.permissions = vapor_proto::session_approval::PermissionMode::Auto;
            next.review.continue_turns = false;
            next.steps = 2;
            next.strict_zdr = true;
            Ok(Preview::Ready(next))
        },
        updates,
    ));
    t.tap("Enter retry");
    wake(&events);
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(t.sent.len(), 1);
    let text = t.drawn(80);
    assert!(!text.contains("retry may cost extra"), "{text}");
    for word in [
        "$1.12",
        "No weekly limit",
        "read-only",
        "2 steps",
        "continuation off",
        "No upstream",
    ] {
        assert!(text.contains(word), "{text}");
    }
    t.tap("Enter start paid");
    assert!(
        matches!(t.sent.last(), Some(HomeRequest::StartOpenRouter { key: retry, review: Some(second), .. })
        if retry == &key && first.terms != second.terms && second.terms == [22; 32])
    );
}

// [screen.guard] [prompt.start]
#[test]
fn paid_control_in_an_interrupted_paste_cannot_resolve_the_charge() {
    let (mut screen, events) = open(40, missing::<false>);
    learned(&mut screen, &events, 1_500);
    assert!(draw(&mut screen).contains("Ctrl+R"));
    screen.input(Input::PasteStopped(" again".into()), 2_100);
    let stopped = draw(&mut screen);
    assert!(
        stopped.contains("paste stopped") && !stopped.contains("Ctrl+R"),
        "{stopped}"
    );
    screen.input_at(Input::Key(keys("ctrl+r")[0]), 4_200, 3_000);
    screen.input(Input::PasteEnd, 5_000);
    let text = draw(&mut screen);
    assert!(text.contains("Ctrl+R") && text.contains("again"), "{text}");
    assert!(events.try_recv().is_err() && starts(&mut screen).is_empty());
    screen.input(enter(), 5_700);
    learned(&mut screen, &events, 6_000);
    assert!(draw(&mut screen).contains("Ctrl+R"));
    assert!(starts(&mut screen).is_empty());
}

// [screen.guard] [screen.select]
#[test]
fn quick_taps_on_put_back_pay_nothing() {
    for cols in [40, 60, 80, 120, 219] {
        let (mut screen, events) = open(cols, quote);
        screen.input(enter(), 1_500);
        learned(&mut screen, &events, 2_000);
        screen.input(Input::Key(Key::plain(Code::All)), 2_600);
        screen.input(Input::Key(Key::plain(Code::Cut)), 3_000);
        draw(&mut screen);
        screen.shown(3_005);
        starts(&mut screen);
        let Input::Tap { col, row } = tap(&mut screen, "put back") else {
            unreachable!()
        };
        for ms in [4_000, 4_150, 4_300, 4_600] {
            screen.input(Input::Press { col, row }, ms);
            screen.input(Input::Release { col, row }, ms + 40);
            let shown = draw(&mut screen);
            screen.shown(ms + 45);
            assert!(starts(&mut screen).is_empty(), "{cols}\n{shown}");
        }
    }
}
