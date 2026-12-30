// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::openrouter::{Catalog, Matches, Model};
use std::sync::{Arc, OnceLock};

#[derive(Debug)]
pub(super) struct Offers;

impl Catalog for Offers {
    fn search(&self, query: &str, all: bool) -> Matches {
        let mut found = Matches::default();
        for id in ["lab/first", "lab/coder", "lab/coder-pro", "lab/extra"] {
            if !id.contains(query) {
                continue;
            }
            if !all && id == "lab/extra" {
                if query != id {
                    found.hidden += 1;
                    continue;
                }
                found.exact_notice = Some("Exact match exceeds the default price filter.");
            }
            found.models.push(Model {
                id: id.to_owned().try_into().unwrap(),
                price: "$1/$2/M".into(),
            });
        }
        found
    }
}

// [prompt.models] [prompt.choice] Search has its own cursor, even with an unsent prompt.
#[test]
fn choosing_openrouter_opens_search_before_sending_any_work() {
    for mut t in [Try::empty(), Try::new()] {
        crate::sample::name_models(&mut t.home);
        let draft = t.text().to_owned();
        let before = t.head();
        let answer = Arc::default();
        t.prompt.openrouter.pending = Arc::downgrade(&answer);
        t.press("tab down down down right right right");
        assert!(t.head().contains("Search OpenRouter"), "{}", t.drawn(54));
        t.press("enter");
        assert!(t.sent.is_empty(), "{:?}", t.sent);
        assert!(
            t.lines()
                .iter()
                .any(|line| line.text().contains("Find a model")),
            "{}",
            t.drawn(54)
        );
        t.press("qwen enter");
        t.paste(" coder");
        assert!(t.drawn(54).contains("qwen coder"));
        assert_eq!(t.text(), draft);
        assert!(t.sent.is_empty());
        t.press("esc esc");
        assert_eq!(t.head(), before);
        assert_eq!(t.text(), draft);
    }
}

// [screen.widths] [screen.tap] [screen.restart] [prompt.start]
#[test]
fn openrouter_search_filters_the_catalog_and_keeps_the_draft_until_enter() {
    for width in [40, 54, 60, 80, 120] {
        let mut t = Try::new();
        t.cx.width = Margins::of(width).width;
        crate::sample::name_models(&mut t.home);
        let answer = Arc::new(OnceLock::new());
        t.prompt.openrouter.pending = Arc::downgrade(&answer);
        t.press("tab");
        t.tap("Search OpenRouter");
        assert!(t.drawn(width).contains("Loading OpenRouter"));
        assert!(t.drawn(width).contains("effort:high"), "{}", t.drawn(width));
        if width >= 54 {
            assert!(t.drawn(width).contains("persistent"), "{}", t.drawn(width));
        }
        t.paste("code");
        t.press("r enter");
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
        answer.set(Ok(Box::new(Offers))).unwrap();
        t.prompt.changed(&t.home, &t.cx);
        let drawn = t.drawn(width);
        assert!(
            drawn.contains("[lab/coder]") && !drawn.contains("lab/first"),
            "{drawn}"
        );
        assert!(
            drawn.contains("choose") && drawn.contains("Esc back"),
            "{drawn}"
        );
        if width == 54 {
            t.tap("lab/coder-pro");
        } else {
            t.press("down enter");
        }
        assert!(t.head().contains("lab/coder-pro"), "{}", t.drawn(width));
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
        t.restart(None);
        assert!(t.head().contains("lab/coder-pro"));
        t.press("tab enter");
        assert!(t.sent.is_empty(), "reopening search submitted the draft");
        assert!(t.drawn(width).contains("Find a model"));
        t.press("esc esc");
        assert!(t.head().contains("lab/coder-pro"));
        t.press("enter");
        let [HomeRequest::Start { choice, prompt, .. }] = &t.sent[..] else {
            panic!("{:?}", t.sent);
        };
        assert_eq!(choice.target, Target::Model(Family::OpenRouter));
        assert_eq!(
            choice.openrouter_model.as_ref().unwrap().as_str(),
            "lab/coder-pro"
        );
        assert_eq!(prompt, TEXT.trim_end());
        assert!(!t.head().contains("lab/coder-pro"));
        t.refuse("Try again.");
        assert_eq!(t.text(), TEXT);
        assert!(t.head().contains("lab/coder-pro"));
        t.press("tab up enter enter");
        assert!(
            matches!(t.sent.last(), Some(HomeRequest::Start { choice, .. })
            if choice.openrouter_model.is_none() && choice.target != Target::Model(Family::OpenRouter))
        );
    }
}

// [screen.widths] [prompt.models]
#[test]
fn an_exact_match_explains_the_price_filter_until_the_query_changes() {
    for width in [36, 54, 120] {
        let mut t = Try::new();
        t.cx.width = Margins::of(width).width;
        let answer = Arc::new(OnceLock::new());
        t.prompt.openrouter.pending = Arc::downgrade(&answer);
        t.press("@openrouter enter");
        t.paste("lab/extra");
        answer.set(Ok(Box::new(Offers))).unwrap();
        t.prompt.changed(&t.home, &t.cx);
        let drawn = t.drawn(width);
        assert!(
            drawn.contains("Exact match") && drawn.contains("[lab/extra]"),
            "{drawn}"
        );
        t.press("x enter");
        let drawn = t.drawn(width);
        assert!(
            drawn.contains("No matches") && !drawn.contains("Exact match"),
            "{drawn}"
        );
        assert!(t.sent.is_empty());
        assert_eq!(t.text(), TEXT);
    }
}

#[test]
fn openrouter_keeps_the_folder_chosen_in_the_model_list() {
    let mut t = Try::new();
    t.cx.tall = true;
    crate::sample::name_models(&mut t.home);
    let answer = Arc::new(OnceLock::new());
    t.prompt.openrouter.pending = Arc::downgrade(&answer);
    t.press("tab");
    t.tap("~/src/api");
    t.tap("~/src/site");
    assert_eq!(folder(&t), SITE);
    t.tap("Search OpenRouter");
    answer.set(Ok(Box::new(Offers))).unwrap();
    t.prompt.changed(&t.home, &t.cx);
    t.press("coder enter enter");
    let [HomeRequest::Start { choice, .. }] = &t.sent[..] else {
        panic!("{:?}", t.sent);
    };
    assert_eq!(choice.folder.as_deref(), Some(SITE));
}

#[test]
fn a_second_terminal_cannot_redirect_the_openrouter_query_into_an_empty_prompt() {
    let mut t = Try::empty();
    t.press("@openrouter enter lab");
    t.typed_in(SITE, 1);
    t.press("coder enter");
    assert!(t.text().is_empty());
    assert!(t.sent.is_empty());
    assert_eq!(folder(&t), API);
    assert!(t.drawn(54).contains("labcoder"));
}

#[test]
fn openrouter_retries_with_the_query_and_never_selects_a_hidden_or_stale_row() {
    let mut t = Try::new();
    let failed = Arc::new(OnceLock::new());
    t.prompt.openrouter.pending = Arc::downgrade(&failed);
    t.press("@openrouter enter");
    assert!(t.drawn(60).contains("Loading OpenRouter"));
    failed.set(Err("Connection lost.".into())).unwrap();
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.foot().contains("retry"));
    t.press("extra");
    let answer = Arc::new(OnceLock::new());
    t.prompt.openrouter.pending = Arc::downgrade(&answer);
    t.press("enter");
    answer.set(Ok(Box::new(Offers))).unwrap();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    let drawn = t.drawn(60);
    assert!(
        drawn.contains("No matches") && drawn.contains("show all"),
        "{drawn}"
    );
    t.tap("* all");
    assert!(t.drawn(60).contains("[lab/extra]"));
    let tap = Tap(Hit::OpenRouter("lab/extra".to_owned().try_into().unwrap()).tap());
    t.press("x");
    t.prompt.tap(&tap, &t.home, &t.cx);
    t.press("enter");
    assert!(t.drawn(60).contains("No matches"));
    assert!(t.sent.is_empty());
    t.press("ctrl+c");
    assert_eq!(t.text(), TEXT);
    assert!(!t.head().contains("OpenRouter"));
}

#[test]
fn a_late_openrouter_catalog_cannot_reopen_a_cancelled_search() {
    let mut t = Try::empty();
    let before = t.head();
    let answer = Arc::new(OnceLock::new());
    t.prompt.openrouter.pending = Arc::downgrade(&answer);
    t.press("@openrouter enter lab esc draft");
    answer.set(Ok(Box::new(Offers))).unwrap();
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(t.text(), "draft");
    assert_eq!(t.head(), before);
    assert!(t.sent.is_empty());
}

#[test]
fn losing_the_model_list_while_searching_keeps_typing_out_of_the_draft() {
    let mut t = Try::new();
    t.press("@openrouter enter lab");
    t.home.models.clear();
    t.prompt.changed(&t.home, &t.cx);
    t.press("coder enter esc");
    assert_eq!(t.text(), TEXT);
    assert!(t.sent.is_empty());
}

// [screen.widths] [screen.tap] Load through the terminal's background reader.
#[test]
fn openrouter_on_a_fresh_screen_accepts_a_tap_then_returns_to_the_prompt() {
    use crate::keys::Input;
    use crate::link::FromDaemon;
    use crate::paint::Canvas;
    use crate::run::Event;
    use crate::screen::{Effect, Screen, with_prompt};
    use crate::theme::Theme;
    use vapor_proto::home::HomeEvent;

    for (cols, draft) in [
        (40, false),
        (54, false),
        (54, true),
        (60, false),
        (80, false),
        (120, false),
    ] {
        let (wake, events) = std::sync::mpsc::channel();
        let mut prompt = Prompt::default();
        prompt.openrouter.source = Some((|| Ok(Box::new(Offers)), wake));
        let mut screen = Screen::new(with_prompt(prompt), None, None);
        screen.clock(NOW, 0);
        screen.resize(cols, 24);
        let mut home = sample();
        crate::sample::name_models(&mut home);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        let frame = |s: &mut Screen| Canvas::new(s.frame(), 24, &Theme::default());
        let tap = |s: &mut Screen, words: &str, ms| {
            let shown = frame(s).grid.text();
            let cell = s.frame().rows.iter().find_map(|row| {
                row.spots.iter().find_map(|spot| match &spot.what {
                    What::Words(text, _) if text.as_str().trim() == words => Some(Input::Tap {
                        col: spot.x + 1,
                        row: row.y,
                    }),
                    _ => None,
                })
            });
            let input = cell.unwrap_or_else(|| panic!("{cols} {words}\n{shown}"));
            s.input(input.clone(), ms);
            input
        };
        let work = "Review the build";
        if draft {
            screen.input(Input::Paste(work.into()), 500);
        }
        screen.input(Input::Key(Key::plain(Code::Tab)), 1_000);
        tap(&mut screen, "Search OpenRouter", 2_000);
        let search = frame(&mut screen);
        assert!(
            search.cursor.is_some() && search.grid.text().contains("Find a model"),
            "{}",
            search.grid.text()
        );
        assert!(matches!(events.recv(), Ok(Event::Learned)));
        screen.learned(3_000);
        screen.input(Input::Paste("coder".into()), 4_000);
        let results = frame(&mut screen).grid.text();
        assert!(
            results.contains("Esc back") && results.contains("choose"),
            "{results}"
        );
        if draft {
            screen.input(Input::Key(Key::plain(Code::Down)), 4_500);
            let again = tap(&mut screen, "↵ choose", 5_000);
            let _ = frame(&mut screen);
            screen.input(again, 5_100);
        } else {
            tap(&mut screen, "lab/coder-pro", 5_000);
        }
        let chosen = frame(&mut screen).grid.text();
        assert!(
            chosen.contains("lab/coder-pro") && chosen.contains(if draft { work } else { HINT }),
            "{chosen}"
        );
        assert!(
            !screen
                .effects()
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Start { .. })))
        );
        if !draft {
            screen.input(Input::Paste(work.into()), 6_000);
        }
        screen.input(Input::Key(Key::plain(Code::Enter)), 7_000);
        assert!(screen.effects().iter().any(|e| matches!(e,
            Effect::Ask(_, HomeRequest::Start { prompt, choice, .. })
                if prompt == work && choice.openrouter_model.as_ref().unwrap().as_str() == "lab/coder-pro")));
    }
}
