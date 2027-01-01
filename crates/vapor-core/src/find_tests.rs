// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::cell::Cell;

thread_local! {
    /// Letters of text that were looked at.
    pub(super) static LOOKED: Cell<usize> = const { Cell::new(0) };
}

/// A title, the chapters from the current one back, and what the session did last.
type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);

// [sessions.search] Reusing text must never reuse a rank or a chapter index.
#[test]
fn prepared_rows_follow_edits_visibility_order_and_chapter_boundaries() {
    let mut cache = SearchCache::default();
    let mut rows = vec![("Build", vec![("Now", "Pause"), ("Été", "Review")], "done"); 35];
    type Record<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);
    let mut compare = |rows: &[Record<'_>]| {
        for text in ["b", "build", "été", "review", "now", "done", "build review"] {
            let q = Query::new(text);
            let iter = rows.iter().map(|(t, c, s)| (*t, c.iter().copied(), *s));
            let expected: Vec<_> = iter.clone().map(|(t, c, s)| q.reference(t, c, s)).collect();
            assert_eq!(cache.find_many(&q, iter), expected, "{text}");
        }
        #[cfg(feature = "blood")]
        if !rows.is_empty() {
            assert!(cache.rows.is_some(), "keep the archive for the next edit");
        }
    };
    compare(&rows);
    rows[16].0 = "Moved";
    rows[17].1.reverse();
    rows[34].2 = "Paused";
    rows[0].1.clear();
    compare(&rows);
    rows.remove(1);
    rows.rotate_right(3);
    compare(&rows);
    rows.truncate(16);
    compare(&rows);
    rows[0] = ("Bu", vec![], "ild");
    compare(&rows);
    rows[0] = ("Build", vec![], "");
    compare(&rows);
    compare(&[]);
}

#[cfg(feature = "blood")]
#[test]
fn retain_only_bounded_pages_and_drop_them_when_the_query_is_cleared() {
    let mut cache = SearchCache::default();
    let search = |cache: &mut SearchCache, words: &str, title: &str| {
        cache.find_many(&Query::new(words), once((title, std::iter::empty(), "")))
    };
    assert!(search(&mut cache, "uni", "unique")[0].is_some());
    assert!(cache.rows.is_none(), "title hits need no archive");
    search(&mut cache, "miss", "unique");
    let first = cache.rows.as_ref().unwrap().lines.as_ptr();
    assert!(search(&mut cache, "uni", "unique")[0].is_some());
    assert_eq!(cache.rows.as_ref().unwrap().lines.as_ptr(), first);
    assert!(!format!("{cache:?}").contains("unique"));
    assert!(search(&mut cache, "x", &"x".repeat(900_000))[0].is_some());
    assert!(cache.rows.is_none());
    search(&mut cache, "old", "row");
    search(&mut cache, "", "row");
    assert!(cache.rows.is_none());
}

fn find(words: &str, (title, chapters, summary): Row) -> Option<Found> {
    Query::new(words).find(title, chapters.iter().copied(), summary)
}

const RACE: (&str, &str) = (
    "Fix the race",
    "The retry starts before the lock is released.",
);

// [sessions.search]
#[test]
fn better_matches_come_first() {
    const TEST: (&str, &str) = ("Test it", "");
    let upload = "Fix the upload test";
    let tables: [(&str, &[Row]); 3] = [
        (
            "lock",
            &[
                ("Lock the upload queue", &[], ""),
                ("Unblock the release", &[], ""),
                (upload, &[RACE], ""),
                (upload, &[("Find the deadlock", "")], ""),
                (upload, &[], "Waits for a lock."),
                (upload, &[], "Unblocks the queue."),
                (upload, &[TEST, RACE], ""),
                (upload, &[TEST, ("", "It unblocks the queue.")], ""),
                // The letters stand apart, first in a title and then in one long word.
                ("List old checks", &[], ""),
                (upload, &[("", "Counts the livestock.")], ""),
            ],
        ),
        // A session is as good as the word that fits it worst.
        (
            "fix lock",
            &[
                ("Fix the lock", &[], ""),
                ("Fix the deadlock", &[], ""),
                (upload, &[RACE], ""),
                (upload, &[TEST, RACE], ""),
                ("Fix the list of old checks", &[], ""),
            ],
        ),
        (
            "ft",
            &[
                ("FT", &[], ""),
                ("Look after it", &[], ""),
                ("Fix the race", &[], ""),
            ],
        ),
    ];
    for (words, rows) in tables {
        let ranks: Vec<_> = rows
            .iter()
            .map(|row| find(words, *row).expect(row.0).rank())
            .collect();
        assert!(
            ranks.is_sorted_by(|better, worse| better < worse),
            "{words}: {ranks:?}"
        );
    }
}

#[test]
fn only_what_fits_is_found() {
    for (words, title, how) in [
        ("LOCK", "Unlock it", Some(How::Middle)),
        ("config", "Read parseConfig", Some(How::Start)),
        ("--env", "Run it with --env staging", Some(How::Start)),
        ("été", "Un ÉTÉ", Some(How::Start)),
        ("鍵", "署名の鍵を回す", Some(How::Middle)),
        // Letters apart begin at the start of a word, and so does each later part of them.
        ("fxrc", "Fix the race", Some(How::Apart)),
        ("fxac", "Fix the race", None),
        ("xrc", "Fix the race", None),
        // They keep their order.
        ("rcfx", "Fix the race", None),
        // Every word has to be there.
        ("fix queue", "Fix the race", None),
        ("", "Fix the race", Some(How::Start)),
    ] {
        let found = find(words, (title, &[], ""));
        assert_eq!(found.map(|found| found.how), how, "{words} in {title}");
    }
    // In a summary they stand in one word, and there are at least four.
    let summary = |words| find(words, ("", &[], RACE.1)).map(|found| found.how);
    assert_eq!(summary("rlsd"), Some(How::Apart));
    assert_eq!(summary("rls"), None);
    assert_eq!(summary("trsb"), None);
}

#[test]
fn the_line_that_explains_the_match_is_named() {
    let chapters = &[
        ("Test it", "The lock holds."),
        ("Read the queue code", "One worker owns the lock."),
        ("Reproduce it", "The worker fails with two uploads."),
    ];
    for (words, at) in [
        ("upload", At::Title),
        ("upload lock", At::Chapter(0)),
        ("released", At::Summary),
        ("queue", At::Chapter(1)),
        // `worker` stands in both older chapters, and only one of them has `fails` too.
        ("fails worker", At::Chapter(2)),
        ("worker fails", At::Chapter(2)),
    ] {
        let found = find(words, ("Fix the upload", chapters, "Released the lock."));
        assert_eq!(found.map(|found| found.at), Some(at), "{words}");
    }
}

#[test]
fn marks_cover_the_letters_that_matched() {
    let text = "Unlock the old lock, été";
    let marks = |words, how| Query::new(words).marks(text, Text::Title, how);
    // The start of a word is a better match than the middle of an earlier one.
    assert_eq!(marks("lock", How::Start).first(), Some(&(15..19)));
    let marked = |words, how| -> Vec<_> {
        let marks = marks(words, how).into_iter();
        marks.map(|mark| &text[mark]).collect()
    };
    assert_eq!(marked("lock old", How::Start), ["old", "lock"]);
    assert_eq!(marked("ÉTÉ", How::Start), ["été"]);
    assert_eq!(marked("unlo nlock", How::Start), ["Unlock"]);
    assert_eq!(marked("uthol", How::Apart), ["U", "th", "ol"]);
    // Scattered letters only distract when the session matched better in another line.
    assert_eq!(marked("uthol", How::Start), [""; 0]);
}

#[test]
fn each_letter_is_looked_at_once_for_each_word() {
    let summary = "The retry starts before the lock is released. ".repeat(5);
    let chapters: Vec<_> = (0..1_500).map(|_| ("Fix the race", &*summary)).collect();
    let looked = |words| {
        LOOKED.set(0);
        let found = Query::new(words).find("Upload test", chapters.iter().copied(), "");
        (found.is_some(), LOOKED.get())
    };
    let chapter = "Fix the race".len() + summary.len();
    let all = "Upload test".len() + chapters.len() * chapter;
    assert_eq!(looked("zebra"), (false, all));
    assert_eq!(looked("zebra lock"), (false, all));
    // The first word is found at the start of a chapter, and the second one nowhere.
    let (found, lock) = looked("lock");
    assert!(found && lock < 100, "{lock}");
    assert_eq!(looked("lock zebra"), (false, lock + all));
    // Nothing can be better than the title, so nothing else is looked at.
    assert_eq!(looked("upload"), (true, "Upload".len()));

    // A page that was pasted into the search costs no more than a few words.
    let page = "zebra ".repeat(100_000);
    assert_eq!(Query::new(&page).0.len(), WORDS);
    assert_eq!(Query::new(&"z".repeat(1_000)).0[0].letters.len(), LETTERS);
}

/// The same rule for one word, written to be read and not to be quick.
fn slowly(word: &str, text: &str, kind: Text) -> Option<How> {
    let word: Vec<_> = word.chars().map(lower).collect();
    let text: Vec<_> = text.chars().collect();
    let starts = |i: usize| {
        i == 0
            || !text[i - 1].is_alphanumeric()
            || (text[i - 1].is_lowercase() && text[i].is_uppercase())
    };
    let together = |from: usize| {
        let letters = text[from..].iter().map(|letter| lower(*letter));
        letters.take(word.len()).eq(word.iter().copied())
    };
    if (0..text.len()).any(|i| starts(i) && together(i)) {
        return Some(How::Start);
    }
    if (0..text.len()).any(together) {
        return Some(How::Middle);
    }
    // Where each letter can stand when they stand apart. One that doesn't follow the last one
    // in the same word has to start a word.
    let mut ends: Vec<Option<usize>> = vec![None];
    for letter in &word {
        let follows = |i: usize, last: Option<usize>| match last {
            Some(last) if i <= last => false,
            Some(last) if !(last + 1..=i).any(starts) => true,
            Some(_) => starts(i) && kind == Text::Title,
            None => starts(i),
        };
        ends = (0..text.len())
            .filter(|i| lower(text[*i]) == *letter)
            .filter(|i| ends.iter().any(|last| follows(*i, *last)))
            .map(Some)
            .collect();
    }
    let enough = kind == Text::Title || word.len() >= 4;
    (enough && !ends.is_empty()).then_some(How::Apart)
}

proptest! {
    #[test]
    fn the_quick_way_finds_what_the_slow_way_finds(
        word in "[abcé-]{1,5}",
        text in "[abcABCéÉ -]{0,14}",
        kind in prop_oneof![Just(Text::Title), Just(Text::Summary)],
    ) {
        let how = Word::new(&word).look(&text, kind);
        prop_assert_eq!(how, slowly(&word, &text, kind));

        // The highlighted letters spell the word.
        let marks = Query::new(&word).marks(&text, kind, how.unwrap_or(How::Start));
        let marked: String = marks.into_iter().map(|mark| &text[mark]).collect();
        let marked: String = marked.chars().map(lower).collect();
        prop_assert_eq!(marked, if how.is_some() { word } else { String::new() });
    }

    #[test]
    fn any_text_is_safe(words in ".{0,40}", text in ".{0,80}") {
        let query = Query::new(&words);
        let _ = query.find(&text, once((&*text, &*text)), &text);
        for how in [How::Start, How::Apart] {
            let mut end = 0;
            for mark in query.marks(&text, Text::Title, how) {
                prop_assert!(mark.start >= end && mark.start < mark.end);
                prop_assert!(text.get(mark.clone()).is_some());
                end = mark.end;
            }
        }
    }
}

// [sessions.search] A refused call may fall back. Compare the exports directly
// too, so even a transient refusal fails this suite instead of masking a bug.
#[cfg(feature = "blood")]
#[test]
fn blood_search_agrees_across_pages_and_unicode_boundaries() {
    let long = "a".repeat(65) + "É";
    let title = format!("x{long} {long}");
    let names = [
        "ab",
        "aB",
        "a b",
        "SFO test",
        "SwapFileOrder",
        "Système État",
        "東京 入口",
        "Δοκιμή",
        "a\u{301}b",
        "🤦🏽‍♀️",
        "重复 text",
        "xßẞ",
        "",
        "Straße",
        &title,
    ];
    let lines = [
        ("Fix the race", "retry lock"),
        ("old", "log"),
        ("ab", &*title),
    ];
    let records: Vec<_> = names
        .iter()
        .cycle()
        .take(55)
        .enumerate()
        .map(|(i, &name)| (name, &lines[..i % 4], names[(i + 4) % names.len()]))
        .collect();
    let repeated = "old ".repeat(40) + "ab";
    for words in names.into_iter().chain([
        "sfo", "ab old", "old ab", "ab ab", "log fix", "å", &repeated, &long,
    ]) {
        let query = Query::new(words);
        let rows = records
            .iter()
            .map(|&(title, chapters, summary)| (title, chapters.iter().copied(), summary));
        let expected: Vec<_> = rows
            .clone()
            .map(|(t, c, s)| query.reference(t, c, s))
            .collect();
        let direct = query
            .1
            .search(rows.clone())
            .expect("valid search was refused");
        assert_eq!(direct, expected, "{words}");
        assert_eq!(query.find_many(rows), expected, "{words}");
        for name in names {
            for kind in [Text::Title, Text::Summary] {
                for how in [How::Start, How::Middle, How::Apart] {
                    let marks = query
                        .1
                        .marks(name, kind, how)
                        .expect("valid marks were refused");
                    assert_eq!(
                        marks,
                        query.reference_marks(name, kind, how),
                        "{words} in {name}"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "blood")]
proptest! {
    #[test]
    fn matching_and_highlights_have_the_same_ordered_ranges(
        words in "[a-cÉα12 -]{0,12}",
        values in proptest::collection::vec("[a-cA-CαΑéÉ你12 -]{0,32}", 4..15)
    ) {
        let q = Query::new(&words);
        let title = &values[0];
        let summary = &values[1];
        let chapters = values[2..].as_chunks::<2>().0.iter().map(|pair| (&*pair[0], &*pair[1]));
        let rows = once((&**title, chapters.clone(), &**summary));
        prop_assert_eq!(q.1.search(rows.clone()).unwrap()[0], q.reference(title, chapters, summary));
        prop_assert_eq!(q.find_many(rows.clone()), q.1.search(rows).unwrap());
        for text in &values {
            for kind in [Text::Title, Text::Summary] {
                for how in [How::Start, How::Apart] {
                    prop_assert_eq!(q.1.marks(text, kind, how).unwrap(), q.reference_marks(text, kind, how));
                }
            }
        }
    }
}
