// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a click or a drag selects, in a text field and in text to read alike.
//!
//! One click takes a letter, two a word, and three a line. A drag goes on in the same measure,
//! and it includes what lies under the pointer at both ends.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How much of the text one step of the pointer takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Grain {
    #[default]
    Letter,
    Word,
    Line,
}

impl Grain {
    /// After this many clicks at one place. More than three stay with the line.
    pub const fn of_clicks(clicks: u8) -> Self {
        match clicks {
            0 | 1 => Self::Letter,
            2 => Self::Word,
            _ => Self::Line,
        }
    }
}

/// What is selected once the pointer went from what a press took to what is `here` now: all of
/// both, and what lies between them. The second place is the one that moves.
pub fn span<P: Ord + Copy>(press: &Range<P>, here: &Range<P>) -> (P, P) {
    if here.start < press.start {
        (press.end, here.start)
    } else {
        (press.start, here.end.max(press.end))
    }
}

/// Signs that belong to a path, an address, a name, or a flag when no space parts them from it.
const JOINS: &str = "/\\-.~@#%+=&?:_$";

/// The word around the letter at `at`. A path, an address, and a flag count as one word. In
/// writing without spaces, Unicode says where a word ends.
pub fn word_at(text: &str, at: usize) -> Range<usize> {
    let parts: Vec<(usize, &str)> = text.split_word_bound_indices().collect();
    let Some(here) = parts.iter().rposition(|(start, _)| *start <= at) else {
        return 0..0;
    };
    let range = |first: usize, last: usize| {
        let (start, _) = parts[first];
        let (end, part) = parts[last];
        start..end + part.len()
    };
    let is_space = |i: usize| parts[i].1.chars().all(char::is_whitespace);
    let joins = |i: usize| parts[i].1.chars().all(|c| JOINS.contains(c));
    // An ideograph is a word of its own, and so is a picture.
    let is_word = |i: usize| {
        let part = parts[i].1;
        part.chars().any(char::is_alphanumeric) && part.width() <= part.chars().count()
    };
    let run = |fits: &dyn Fn(usize) -> bool| {
        let first = (0..here).rev().take_while(|i| fits(*i)).last();
        let last = (here + 1..parts.len()).take_while(|i| fits(*i)).last();
        (first.unwrap_or(here), last.unwrap_or(here))
    };
    if is_space(here) {
        let (first, last) = run(&|i| is_space(i) && !parts[i].1.contains('\n'));
        return range(first, last);
    }
    if !joins(here) && !is_word(here) {
        return range(here, here);
    }
    let (mut first, mut last) = run(&|i| joins(i) || is_word(i));
    if !(first..=last).any(is_word) {
        return range(first, last);
    }
    // `docs/` keeps its slash, and a sentence keeps its period, its colon, and its question mark.
    while !is_word(last) && parts[last].1 != "/" {
        last -= 1;
    }
    while !is_word(first) && matches!(parts[first].1, ":" | "?" | "=" | "&" | "+" | "%") {
        first += 1;
    }
    let word = range(first, last);
    // The letter under the pointer was a sign at the end, so it stands for itself.
    if word.contains(&at) {
        word
    } else {
        range(here, here)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_double_click_takes_a_word_a_path_or_an_address() {
        // The letter after `|` is under the pointer. Brackets hold what is selected.
        for text in [
            "fix the [up|load] test",
            "fix the [|upload], then go",
            "wait for the [t|est].",
            "is it the [te|st]?",
            "run [src/ma|in.rs] now",
            "run [src|/main.rs] now",
            "in [~/src/va|por/] there",
            "open [https://vapor.t|own/docs?x=1#top], please",
            "cargo test [--a|ll]",
            "ask [@op|us] about it",
            "[real_pty_c|lick] fails",
            "a [|--] b",
            "one[ |  ]two",
            "key[|:] value",
            "([se|e] there)",
            "修[|复]上传",
            "ok [|👩‍💻] fine",
            "[größ|er] als",
        ] {
            let at = text.replace(['[', ']'], "").find('|').unwrap();
            let bare = text.replace(['[', ']', '|'], "");
            let start = text.replace('|', "").find('[').unwrap();
            let end = text.replace(['|', '['], "").find(']').unwrap();
            let word = word_at(&bare, at);
            assert_eq!(&bare[word.clone()], &bare[start..end], "{text}");
            assert_eq!(word, start..end, "{text}");
        }
        assert_eq!(word_at("", 0), 0..0);
    }

    proptest! {
        #[test]
        fn a_word_holds_the_letter_under_the_pointer(text in "\\PC{0,40}", n in 0usize..40) {
            let starts: Vec<_> = text.grapheme_indices(true).map(|(at, _)| at).collect();
            prop_assume!(!starts.is_empty());
            let at = starts[n % starts.len()];
            let word = word_at(&text, at);
            prop_assert!(word.contains(&at), "{word:?} {at}");
            prop_assert!(text.get(word).is_some());
        }
    }
}
