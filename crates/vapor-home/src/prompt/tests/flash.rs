// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The short light behind the effort in the heading.

use super::*;
use crate::keys::Input;
use crate::saved::Saved;
use crate::screen::{Effect, Screen, with_prompt};

#[test]
fn it_comes_when_ultra_switches_and_with_a_new_default() {
    let mut t = Try::new();
    for (keys, flashes) in [
        ("x", false),
        ("shift+tab", true),
        ("shift+tab", true),
        // From low to medium, to another model, and into a session.
        ("shift+tab", false),
        ("tab down", false),
        ("U", true),
        ("enter", false),
    ] {
        t.press(keys);
        assert_eq!(t.prompt.flashes(&t.home).is_some(), flashes, "{keys}");
    }
    let mut t = Try::new();
    t.press("tab down ctrl+s");
    assert_eq!(t.prompt.flashes(&t.home), None, "nothing is saved yet");
    t.reply(HomeReply::Done);
    assert!(t.prompt.flashes(&t.home).is_some());
}

#[test]
fn it_stands_behind_the_words_of_the_effort_and_only_once() {
    let saved = Saved::new(Some(crate::sample::busy()), serde_json::Map::new(), None);
    let mut screen = Screen::new(with_prompt(Prompt::default()), Some(saved), None);
    screen.clock(NOW, 0);
    screen.resize(54, 40);
    screen.input(Input::Key(keys("shift+tab")[0]), 1_000);
    let heading = screen.frame().rows[0].clone();
    let effects = screen.effects();
    let [Effect::Flash((x, y), cells)] = effects.as_slice() else {
        panic!("{effects:?}");
    };
    let words = heading.spots.iter().find(|spot| spot.x == *x).unwrap();
    assert_eq!((heading.y, words.width), (*y, *cells));
    assert!(matches!(&words.what, What::Words(text, _) if text.as_str() == "max  Ultra"));

    screen.input(Input::Key(keys("x")[0]), 2_000);
    screen.prepare();
    assert!(screen.effects().is_empty());
}
