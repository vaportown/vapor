// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::fit;
use crate::layout::is_blank;
use crate::sample;
use proptest::prelude::*;
use std::collections::BTreeSet;

const FIXED: &str = "VAPOR_AUTO_SWITCH_SLOT turns this off in the Vapor service.";
/// More rows than any list needs.
const TALL: usize = 200;

/// The settings with a change.
fn with(change: impl FnOnce(&mut Settings)) -> Settings {
    let mut settings = sample::quiet().settings;
    change(&mut settings);
    settings
}

fn set(settings: &mut Settings, setting: Setting, on: bool, fixed: Option<&str>) {
    let row = settings.rows.iter_mut().find(|row| row.setting == setting);
    let row = row.unwrap();
    (row.on, row.fixed) = (on, fixed.map(str::to_owned));
}

/// The settings with a change to the row of the quality.
fn quality(change: impl FnOnce(&mut QualityRow)) -> Settings {
    with(|settings| change(settings.quality.as_mut().unwrap()))
}

fn choose(quality: Quality) -> Chosen {
    Chosen {
        quality: Some(quality),
        ..Chosen::default()
    }
}

fn all(settings: &Settings) -> List {
    List::of(&ALL, settings, &Chosen::default())
}

fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 60,
        room: None,
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
        focused: true,
        now: 0,
        utc_offset: 0,
        pictures: false,
    }
}

/// The list as Settings shows it in this much room.
fn rows(list: &List, width: u16, room: usize) -> Rows {
    list.rows(&cx(width), room, true)
}

/// The rows of this item.
fn lines(list: &List, width: u16, what: What) -> Vec<Line> {
    let rows = rows(list, width, TALL).lines.into_iter();
    rows.filter(|line| line.key == what.name()).collect()
}

fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let text = format!("{}{}", " ".repeat(line.indent.into()), line.text());
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// The mark and the name of each item in these rows. `>` has the highlight.
pub(crate) fn listed(rows: &[Line]) -> Vec<String> {
    let named = rows.iter().filter_map(|line| {
        let [
            Piece::Text { text: mark, .. },
            Piece::Text { text: name, .. },
            ..,
        ] = &line.left[..]
        else {
            return None;
        };
        let on = if line.marked { "> " } else { "" };
        if line.key == REVIEW {
            return Some(format!("{on}{mark}"));
        }
        let named = ["(•)", "( )", "[✓]", "[ ]", "N  "].contains(&mark.as_str());
        named.then(|| format!("{on}{mark}{name}"))
    });
    named.collect()
}

/// What the last row of the screen says in a column of this width.
pub(crate) fn foot(foot: Foot, width: u16) -> String {
    let line = fit::line(foot.left, foot.right, width + 2);
    line.text().trim().to_owned()
}

/// The words of these pieces with their tone.
fn words(pieces: &[Piece]) -> Vec<(Tone, &str)> {
    let pieces = pieces.iter().map(|piece| match piece {
        Piece::Text { tone, text, .. } => (*tone, text.as_str()),
        other => panic!("{other:?}"),
    });
    pieces.collect()
}

fn item(list: &List, what: What) -> &Item {
    list.items.iter().find(|item| item.what == what).unwrap()
}

#[test]
fn settings_has_each_of_them_once() {
    assert_eq!(ALL.len(), Setting::ALL.len());
    assert_eq!(BTreeSet::from(ALL), BTreeSet::from(Setting::ALL));
}

// [sessions.open]
#[test]
fn closing_finished_sessions_explains_where_to_read_the_reply() {
    let setting = Setting::CloseFinished;
    let settings = sample::quiet().settings;
    let list = all(&settings);
    let what = What::Switch(setting);
    assert!(!item(&list, what).on);
    for width in [40, 60, 80] {
        let rows = rows(&list, width, 4);
        let visible: Vec<_> = rows
            .lines
            .into_iter()
            .filter(|line| line.key == setting.name())
            .collect();
        let shown = text(&visible)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            shown.contains("one idle minute in a background Rex pane"),
            "{shown}"
        );
        assert!(
            shown.contains("Done shows the same reply from the saved conversation"),
            "{shown}"
        );
        assert!(
            visible
                .iter()
                .all(|line| line.tap == Some(Tap(setting.name().into())))
        );
    }
    let mut chosen = Chosen::default();
    chosen.turn(item(&list, what));
    assert_eq!(chosen.to, [(setting, true)].into());
}

// [missions.reserve] [settings.first-run]
#[test]
fn extra_work_is_visible_and_can_be_declined_in_setup_and_settings() {
    let settings = sample::quiet().settings;
    let setting = Setting::MissionScaling;
    for options in [Setting::FIRST_RUN.as_slice(), ALL.as_slice()] {
        let list = List::of(options, &settings, &Chosen::default());
        let row = item(&list, What::Switch(setting));
        assert!(row.on);
        let mut chosen = Chosen::default();
        chosen.turn(row);
        assert_eq!(chosen.to, [(setting, false)].into());
        for width in [27, 40, 60, 80] {
            let visible: Vec<_> = rows(&list, width, TALL)
                .lines
                .into_iter()
                .filter(|l| l.key == setting.name())
                .collect();
            let spoken = text(&visible)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(spoken.contains("Scale missions"), "{spoken}");
            assert!(spoken.contains("spare weekly quota"), "{spoken}");
            assert!(
                visible
                    .iter()
                    .all(|l| l.tap == Some(Tap(setting.name().into())))
            );
        }
    }
}

#[test]
fn a_sentence_stands_beside_its_name_or_under_it() {
    let settings = with(|settings| set(settings, Setting::ContinueTurns, false, None));
    let list = List::of(&Setting::FIRST_RUN, &settings, &Chosen::default());
    // Approvals, worktree removal, and summary terms have a second row.
    let beside = "\
Default effort for new sessions    Best uses up your limits sooner.
(•) Best                           Opus max, Astra persistent, Neon xhigh.
( ) Balanced                       Opus, Astra, and Neon at medium.

Vapor does these without asking.
[✓] Claim usage resets             Free ones only, never paid ones.
[✓] Approve routine permissions    Pushes and deploys go through. Money,
                                   secrets, and big deletions need you.
[ ] Continue incomplete turns      After errors, limits, or missed work.
[✓] Switch logins at usage limits  The conversation can go to any client.
[✓] Run Vapor Shepherd             Checks health and GitHub PRs every 2h.
                                   Removes merged worktrees after 7 days.
[✓] Scale missions                 Use spare weekly quota for extra work.
[ ] Local question hints           Send question lines to local Ollama.
[✓] Summarize sessions             Session text goes to Claude, Codex, or
                                   Antigravity, at most 20 cents a day.";
    for room in [0, 11, TALL] {
        assert_eq!(text(&rows(&list, 75, room).lines), beside);
    }
    // The models are short, so they still stand beside their words here.
    let under = "\
Default effort for new sessions
Best uses up your limits sooner.
(•) Best   Opus max, Astra persistent, Neon xhigh.
( ) Balanced  Opus, Astra, and Neon at medium.

Vapor does these without asking.
[✓] Claim usage resets
    Free ones only, never paid ones.
[✓] Approve routine permissions
    Pushes and deploys go through. Money,
    secrets, and big deletions need you.
[ ] Continue incomplete turns
    After errors, limits, or missed work.
[✓] Switch logins at usage limits
    The conversation can go to any client.
[✓] Run Vapor Shepherd
    Checks health and GitHub PRs every 2h.
    Removes merged worktrees after 7 days.
[✓] Scale missions
    Use spare weekly quota for extra work.
[ ] Local question hints
    Send question lines to local Ollama.
[✓] Summarize sessions
    Session text goes to Claude, Codex, or
    Antigravity, at most 20 cents a day.";
    assert_eq!(text(&rows(&list, 50, 25).lines), under);
    // On a phone, everything to press has space under it.
    let phone = "\
Default effort for new sessions
Best uses up your limits sooner.

(•) Best
    Opus max, Astra persistent,
    Neon xhigh.

( ) Balanced
    Opus, Astra, and Neon at medium.

Vapor does these without asking.

[✓] Claim usage resets
    Free ones only, never paid ones.

[✓] Approve routine permissions
    Pushes and deploys go through.
    Money, secrets, and big deletions
    need you.
";
    let shown = text(&rows(&list, 37, 0).lines);
    assert!(shown.starts_with(phone), "{shown}");
    // The narrowest one has no room for the longest names in one row.
    let shown = text(&rows(&list, 27, 0).lines);
    let start = "\
Default effort for new
sessions
Best uses up your
limits sooner.

(•) Best
    Opus max, Astra
    persistent, Neon xhigh.
";
    assert!(shown.starts_with(start), "{shown}");
    let wrapped = "
[✓] Switch logins at usage
    limits
    The conversation can go
    to any client.
";
    assert!(shown.contains(wrapped), "{shown}");
}

#[test]
fn a_sentence_has_one_row_from_eighty_columns_on_and_none_ends_with_a_word_alone() {
    let mut settings = sample::quiet().settings;
    for others in [true, false] {
        set(&mut settings, Setting::OtherClients, others, None);
        for saved in [None, Some("Opus high")] {
            settings.quality.as_mut().unwrap().saved = saved.map(str::to_owned);
            let list = all(&settings);
            for width in 27..=140 {
                let Rows { lines, at, .. } = rows(&list, width, TALL);
                for (item, first) in list.items.iter().zip(at) {
                    let own = lines[first..].iter();
                    let own = own.take_while(|line| line.key == item.what.name());
                    let own: Vec<_> = own.collect();
                    let last = own.last().unwrap().text();
                    assert!(last.trim().contains(' '), "{last} at {width}");
                    let most = match item.what {
                        What::Switch(Setting::CloseFinished) => 3,
                        What::Switch(
                            Setting::ApprovePermissions
                            | Setting::Shepherd
                            | Setting::SummarizeSessions,
                        ) => 2,
                        _ => 1,
                    };
                    assert!(width < 75 || own.len() == most, "{last} at {width}");
                }
                let heading = lines.iter().take_while(|line| line.key == "list");
                let heading: Vec<_> = heading.map(Line::text).collect();
                let last = heading.last().unwrap();
                assert!(last.trim().contains(' '), "{last} at {width}");
                assert!(width < 75 || heading.len() <= 2, "{last} at {width}");
            }
        }
    }
}

#[test]
fn shepherd_pr_access_is_visible_in_compact_settings_and_setup() {
    let setting = Setting::Shepherd;
    for on in [false, true] {
        let settings = with(|s| set(s, setting, on, None));
        let setup = List::of(&Setting::FIRST_RUN, &settings, &Chosen::default());
        let list = all(&settings);
        for width in [40, 48, 50, 60, 80] {
            for (menu, first) in [(&list, false), (&setup, true)] {
                let view = menu.rows(&cx(width), 4, true);
                let shown = view
                    .lines
                    .iter()
                    .filter(|line| line.key == setting.name())
                    .map(Line::text)
                    .collect::<Vec<_>>()
                    .join(" ");
                let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    shown.contains("Removes merged worktrees after 7 days."),
                    "{shown} at {width}"
                );
                let row = item(menu, What::Switch(setting)).foot(view.short, &cx(width));
                let action = foot(row, width);
                assert!(
                    action.ends_with(if on { " off" } else { " on" }),
                    "{action} at {width}"
                );
                // Show the disclosure before a tap can enable the check. In
                // compact Settings an enabled check explains itself on focus.
                let notice = if !first && on && view.short {
                    &action
                } else {
                    &shown
                };
                assert!(
                    notice.contains("GitHub PRs every 2h."),
                    "{notice} at {width}"
                );
            }
        }
    }
}

#[test]
fn under_the_names_the_list_uses_the_room_there_is() {
    let settings = sample::quiet().settings;
    let setup = List::of(&Setting::FIRST_RUN, &settings, &Chosen::default());
    let list = all(&settings);
    let blanks = |rows: &Rows| rows.lines.iter().filter(|line| is_blank(line)).count();
    for (room, used, blank, short) in [
        (60, 56, 16, false),
        (56, 56, 16, false),
        (55, 41, 1, false),
        (41, 41, 1, false),
        (40, 30, 1, true),
        (4, 30, 1, true),
    ] {
        let rows = rows(&list, 50, room);
        let shown = (rows.lines.len(), blanks(&rows), rows.short);
        assert_eq!(shown, (used, blank, short), "{room}");
    }
    // When `may` is false, every first-run sentence stays visible.
    for (room, used) in [(33, 33), (32, 25), (25, 25), (4, 25)] {
        let rows = setup.rows(&cx(50), room, false);
        assert_eq!((rows.lines.len(), rows.short), (used, false), "{room}");
    }

    // What nobody may miss has its place in the shortest one, too.
    let shortest = "\
Default effort for new sessions
(•) Best   Opus max, Astra persistent, Neon xhigh.
( ) Balanced  Opus, Astra, and Neon at medium.

Vapor does these without asking.
[✓] Claim usage resets
[✓] Approve routine permissions
    Pushes and deploys go through. Money,
    secrets, and big deletions need you.
[✓] Continue incomplete turns
[✓] Switch logins at usage limits
  [✓] Also switch to another client
[✓] Focus Needs you when idle
[✓] Questions below their session
[✓] Session details in Rex
[✓] Run Vapor Shepherd
    Removes merged worktrees after 7 days.
[✓] Scale missions  Use spare weekly quota.
[ ] Local question hints
    Send question lines to local Ollama.
[ ] Close finished sessions
    After one idle minute in a background Rex
    pane. Done shows the same reply from the
    saved conversation.
[✓] Summarize sessions
    Session text goes to Claude, Codex, or
    Antigravity, at most 20 cents a day.
  [ ] Local session summaries
      Write summaries in local Ollama.
[✓] Renew sign-ins";
    assert_eq!(text(&rows(&list, 50, 0).lines), shortest);
    let told = with(|settings| {
        set(settings, Setting::ClaimResets, false, Some(FIXED));
        settings.quality.as_mut().unwrap().saved = Some("Opus high".into());
    });
    let shown = text(&rows(&all(&told), 50, 0).lines);
    for words in ["You saved Opus high.", "VAPOR_AUTO_SWITCH_SLOT"] {
        assert!(shown.contains(words), "{shown}");
    }
    // Without the quality there is nothing to keep apart.
    let alone = with(|settings| settings.quality = None);
    let list = List::of(&[Setting::ClaimResets], &alone, &Chosen::default());
    let rows = rows(&list, 75, 2);
    assert_eq!((rows.at, rows.lines.len()), (vec![1], 2));
}

#[test]
fn the_last_row_says_what_the_list_leaves_out_and_what_enter_does() {
    let settings = sample::quiet().settings;
    let list = all(&settings);
    let said = |what: What, short: bool, width: u16| {
        foot(item(&list, what).foot(short, &cx(width)), width)
    };
    let of = |setting, short, width| said(What::Switch(setting), short, width);
    // Whatever the list shows, both together have every word about a switch. Where the list has
    // them all, the row has the name.
    for setting in ALL {
        let item = item(&list, What::Switch(setting));
        let says = match item.more.as_str() {
            more if setting == Setting::Shepherd => halves(more).1,
            "" => setting.label(),
            more => more,
        };
        let action = if item.on { "off" } else { "on" };
        for (width, does) in [(50, "↵"), (75, "Enter turn"), (100, "Enter turn")] {
            assert_eq!(
                of(setting, false, width),
                format!("{says}  {does} {action}")
            );
        }
        // A phone has no room for the words. Its list has those that nobody may miss, like every
        // other.
        assert_eq!(
            of(setting, false, 37),
            format!("{}  ↵ {action}", setting.label())
        );
    }
    let turns = Setting::ContinueTurns;
    let stop = "Not when you stop it yourself.";
    assert_eq!(of(turns, false, 75), format!("{stop}  Enter turn off"));
    // The shortest list doesn't have the first sentence.
    let after = "After errors, limits, or missed work.";
    assert_eq!(of(turns, true, 50), format!("{after}  ↵ off"));
    let approve = Setting::ApprovePermissions;
    for width in [37, 50, 75] {
        let shown = lines(&list, width, What::Switch(approve));
        let shown = shown.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(shown.ends_with(approve.says()), "{shown}");
        assert!(of(approve, true, width).starts_with(approve.label()));
    }
    let off = all(&with(|settings| set(settings, approve, false, None)));
    for short in [true, false] {
        let row = item(&off, What::Switch(approve)).foot(short, &cx(50));
        assert_eq!(foot(row, 50), format!("{WAITS}  ↵ on"));
    }

    let [best, balanced] = Quality::ALL.map(What::Quality);
    assert_eq!(
        said(balanced, false, 50),
        "The models think less. Limits last longer.  ↵ choose"
    );
    let chosen = "The models think as long as they can.";
    assert_eq!(said(best, false, 75), chosen);
    // Enter does nothing there.
    assert_eq!(said(best, false, 37), "Best");
}

#[test]
fn the_last_row_never_leaves_an_end_to_the_screen() {
    // The screen fills an empty end from the item, and a dim one has its mark first.
    let fixed = with(|settings| {
        for setting in ALL {
            set(settings, setting, false, Some(FIXED));
        }
    });
    let idle = with(|settings| set(settings, Setting::SwitchLogins, false, None));
    for settings in [sample::quiet().settings, idle, fixed] {
        for item in all(&settings).items {
            for (width, short) in (27..=100).flat_map(|width| [(width, true), (width, false)]) {
                let ends = item.foot(short, &cx(width));
                assert!(!ends.left.is_empty() && !ends.right.is_empty());
                let row = foot(ends, width);
                assert!(row.starts_with(char::is_alphabetic), "{row} at {width}");
                if item.fixed {
                    assert_eq!(row, super::FIXED);
                }
            }
        }
    }
}

#[test]
fn nothing_moves_when_somebody_chooses() {
    let models = [
        (
            "Opus max, Astra persistent, Neon xhigh",
            "Opus, Astra, and Neon at medium",
        ),
        ("Opus max", "Opus at medium"),
        ("", ""),
    ];
    let unknown = "This Vapor doesn't know the saved word, so it uses Best.";
    for (best, balanced) in models {
        for (saved, note) in [
            (None, None),
            (Some("Opus high"), None),
            (None, Some(unknown)),
        ] {
            let settings = quality(|row| {
                (row.best, row.balanced) = (best.into(), balanced.into());
                (row.saved, row.note) = (saved.map(str::to_owned), note.map(str::to_owned));
            });
            for (width, room) in (27..=140).flat_map(|width| [(width, TALL), (width, 21)]) {
                let at = |chosen: &Chosen| rows(&List::of(&ALL, &settings, chosen), width, room).at;
                let before = at(&Chosen::default());
                for quality in Quality::ALL {
                    let now = at(&choose(quality));
                    assert_eq!(now, before, "{saved:?} {note:?} at {width}");
                }
            }
        }
    }
}

#[test]
fn a_tap_on_any_row_of_an_item_is_for_that_item() {
    let list = all(&sample::quiet().settings);
    for width in [27, 37, 57, 75] {
        let Rows { lines, at, .. } = rows(&list, width, TALL);
        let first: Vec<_> = at.iter().map(|at| lines[*at].key.as_str()).collect();
        let names: Vec<_> = list.items.iter().map(|item| item.what.name()).collect();
        assert_eq!(first, names);
        for line in &lines {
            let tap = line.tap.as_ref().map(|tap| tap.0.as_str());
            let own = names
                .contains(&line.key.as_str())
                .then_some(line.key.as_str());
            assert_eq!(tap, own, "{}", line.text());
        }
    }
}

// [settings.first-run]
#[test]
fn the_quality_shows_what_new_sessions_start_with() {
    let shown = |settings: &Settings, chosen: &Chosen| {
        let list = List::of(&[], settings, chosen);
        text(&rows(&list, 75, TALL).lines)
    };
    let none = Chosen::default();
    let best = "\
Default effort for new sessions  Best uses up your limits sooner.
(•) Best                         Opus max, Astra persistent, Neon xhigh.
( ) Balanced                     Opus, Astra, and Neon at medium.";
    let balanced = best.replace("(•) Best", "( ) Best");
    let balanced = balanced.replace("( ) Balanced", "(•) Balanced");
    let mut settings = sample::quiet().settings;
    assert_eq!(shown(&settings, &none), best);
    assert_eq!(shown(&settings, &choose(Quality::Balanced)), balanced);

    // The default effort and the saved model are independent.
    settings.quality.as_mut().unwrap().saved = Some("Opus high".into());
    let saved = "\
Default effort for new sessions  You saved Opus high. Saved effort
                                 takes priority.
(•) Best                         Opus max, Astra persistent, Neon xhigh.
( ) Balanced                     Opus, Astra, and Neon at medium.";
    assert_eq!(shown(&settings, &none), saved);
    for (quality, then) in [(Quality::Best, best), (Quality::Balanced, &balanced)] {
        let then = then.replacen('\n', "\n\n", 1);
        assert_eq!(shown(&settings, &choose(quality)), then);
    }

    // A word that only a later Vapor knows is explained, and Best counts.
    let unknown = "This Vapor doesn't know the saved word, so it uses Best.";
    let settings = quality(|row| row.note = Some(unknown.into()));
    let list = List::of(&[], &settings, &none);
    assert_eq!(list.about[0], unknown);
    assert!(item(&list, What::Quality(Quality::Best)).on);

    // Without a client there are no models to name.
    let settings = quality(|row| (row.best, row.balanced) = (String::new(), String::new()));
    let words = "\
Default effort for new sessions  Best uses up your limits sooner.
(•) Best
( ) Balanced";
    assert_eq!(shown(&settings, &none), words);
    // An earlier daemon knows nothing about it.
    let settings = with(|settings| settings.quality = None);
    assert_eq!(shown(&settings, &none), "");
}

#[test]
fn switching_says_whether_it_can_go_to_another_client() {
    let which = What::Switch(Setting::SwitchLogins);
    let says = |settings: &Settings, chosen: &Chosen| {
        [&Setting::FIRST_RUN[..], &ALL].map(|switches| {
            let list = List::of(switches, settings, chosen);
            let Item { says, more, .. } = item(&list, which);
            format!("{says} {more}")
        })
    };
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    let any = [
        "The conversation can go to any client. The same client's logins come first.",
        // The switch below it says that another client can be next.
        "The conversation goes along. The same client's logins come first.",
    ];
    assert_eq!(says(&settings, &chosen), any);
    let one = [
        "The conversation stays in its client. Only the login changes.",
        "The conversation goes along. Only the login changes.",
    ];
    let off = with(|settings| set(settings, Setting::OtherClients, false, None));
    assert_eq!(says(&off, &chosen), one);
    // Also when the person chose that a moment ago.
    chosen.to.insert(Setting::OtherClients, false);
    assert_eq!(says(&settings, &chosen), one);
}

#[test]
fn what_nobody_expects_stands_out_while_it_is_so() {
    let approve = Setting::ApprovePermissions;
    let bright = |on, fixed, room, look| {
        let list = all(&with(|settings| set(settings, approve, on, fixed)));
        let says = item(&list, What::Switch(approve)).says(room, look).concat();
        let says = words(&says).into_iter();
        let bright = says.filter(|(tone, _)| *tone == Tone::Text);
        bright.map(|(_, words)| words).collect::<Vec<_>>().join(" ")
    };
    for look in [Look::Whole, Look::Airy, Look::Close, Look::Short] {
        for room in [23, 33, 38, 44] {
            let shown = bright(true, None, room, look);
            assert_eq!(shown, "Pushes and deploys go through.");
            assert_eq!(bright(false, None, room, look), "");
            assert_eq!(bright(true, Some(FIXED), room, look), "");
        }
    }
}

#[test]
fn a_mark_is_green_when_on_and_amber_when_it_is_not_the_default() {
    let settings = with(|settings| {
        set(settings, Setting::ContinueTurns, false, None);
        set(settings, Setting::RenewSignIns, false, Some(FIXED));
    });
    let mark = |chosen: &Chosen, what| {
        let list = List::of(&ALL, &settings, chosen);
        let name = item(&list, what).name(TALL).concat();
        let [(tone, mark), _] = words(&name)[..] else {
            panic!("{name:?}");
        };
        (tone, mark.to_owned())
    };
    let [best, balanced] = Quality::ALL.map(What::Quality);
    let none = Chosen::default();
    let other = choose(Quality::Balanced);
    for (chosen, what, tone, sign) in [
        (&none, What::Switch(Setting::ClaimResets), Tone::Good, "[✓]"),
        (
            &none,
            What::Switch(Setting::ContinueTurns),
            Tone::Changed,
            "[ ]",
        ),
        // Nobody can choose this one here.
        (&none, What::Switch(Setting::RenewSignIns), Tone::Dim, "[ ]"),
        (&none, best, Tone::Good, "(•)"),
        (&none, balanced, Tone::Dim, "( )"),
        (&other, best, Tone::Dim, "( )"),
        (&other, balanced, Tone::Changed, "(•)"),
    ] {
        assert_eq!(mark(chosen, what), (tone, sign.to_owned()), "{what:?}");
    }
}

#[test]
fn a_note_stands_in_for_a_sentence_except_where_that_asks_for_a_yes() {
    let note = "The next summary would exceed the daily limit.";
    let mut settings = with(|settings| {
        let mut rows = settings.rows.iter_mut();
        let row = rows.find(|row| row.setting == Setting::SummarizeSessions);
        row.unwrap().note = Some(note.into());
    });
    let which = What::Switch(Setting::SummarizeSessions);
    let list = all(&settings);
    let shown = item(&list, which);
    assert_eq!((shown.says.as_str(), shown.fixed), (note, false));
    // The list of the first run has to name the price.
    settings.confirmed = false;
    assert_eq!(
        item(&all(&settings), which).says,
        Setting::SummarizeWithClaudeCodexAntigravity.says()
    );
}

#[test]
fn another_client_stands_under_the_switch_it_needs_and_is_dim_without_it() {
    let which = What::Switch(Setting::OtherClients);
    let shown = |settings: &Settings| {
        let list = all(settings);
        let at = list.items.iter().position(|item| item.what == which);
        assert_eq!(list.items[at.unwrap() - 1].what.name(), "switch-logins");
        lines(&list, 48, which)
    };
    let name = " Also switch to another client";
    let on = shown(&sample::quiet().settings);
    assert_eq!(on[0].indent, 2);
    assert_eq!(
        words(&on[0].left),
        [(Tone::Good, "[✓]"), (Tone::Text, name)]
    );
    assert_eq!(on[1].text(), "When one client's logins are used up.");
    // It keeps its own value, and says what it waits for.
    let off = shown(&with(|settings| {
        set(settings, Setting::SwitchLogins, false, None);
    }));
    assert_eq!(off[0].indent, 2);
    assert_eq!(words(&off[0].left), [(Tone::Dim, "[✓]"), (Tone::Dim, name)]);
    assert_eq!(off[1].text(), "Only while the switch above is on.");
}

#[test]
fn local_summaries_stands_under_summarize_sessions_and_is_dim_without_it() {
    let which = What::Switch(Setting::LocalSummaries);
    let shown = |settings: &Settings| {
        let list = all(settings);
        let at = list.items.iter().position(|item| item.what == which);
        assert_eq!(
            list.items[at.unwrap() - 1].what.name(),
            "summarize-sessions"
        );
        lines(&list, 48, which)
    };
    let name = " Local session summaries";
    let on = shown(&sample::quiet().settings);
    assert_eq!(on[0].indent, 2);
    assert_eq!(
        words(&on[0].left),
        [(Tone::Changed, "[ ]"), (Tone::Text, name)]
    );
    assert!(on[0].asks);
    assert_eq!(on[1].text(), "Write summaries in local Ollama.");
    // While summaries are off, local summaries keeps its value and says what it waits for.
    let off = shown(&with(|settings| {
        set(settings, Setting::SummarizeSessions, false, None);
    }));
    assert_eq!(off[0].indent, 2);
    assert_eq!(words(&off[0].left), [(Tone::Dim, "[ ]"), (Tone::Dim, name)]);
    assert_eq!(off[1].text(), "Only while the switch above is on.");
}

#[test]
fn local_summaries_note_does_not_override_idle_when_parent_is_off() {
    let which = What::Switch(Setting::LocalSummaries);
    let note = "Using muse-glimmer-1.5:30b in local Ollama first.";
    let with_note = |parent_on| {
        with(|settings| {
            set(settings, Setting::SummarizeSessions, parent_on, None);
            set(settings, Setting::LocalSummaries, true, None);
            let row = settings
                .rows
                .iter_mut()
                .find(|row| row.setting == Setting::LocalSummaries)
                .unwrap();
            row.note = Some(note.into());
        })
    };

    // While Summarize sessions is on, the daemon note stands in for the default description.
    let active = with_note(true);
    let active_list = all(&active);
    assert_eq!(item(&active_list, which).says, note);
    let collapsed = |list: &List, width| {
        lines(list, width, which)
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let active_text = collapsed(&active_list, 80);
    assert!(active_text.contains(note), "{active_text}");

    // While Summarize sessions is off, IDLE always takes precedence over the daemon note.
    let parent_off = with_note(false);
    let parent_off_list = all(&parent_off);
    assert_eq!(item(&parent_off_list, which).says, IDLE);
    let narrow = lines(&parent_off_list, 48, which);
    assert_eq!(narrow[0].indent, 2);
    assert_eq!(
        words(&narrow[0].left),
        [(Tone::Dim, "[✓]"), (Tone::Dim, " Local session summaries")]
    );
    assert_eq!(narrow[1].text(), IDLE);
    let wide = collapsed(&parent_off_list, 80);
    assert!(wide.contains(IDLE), "{wide}");
    assert!(!wide.contains("muse-glimmer-1.5:30b"), "{wide}");

    // Turning Summarize sessions off locally before saving also shows IDLE instead of the note.
    let mut chosen = Chosen::default();
    chosen.to.insert(Setting::SummarizeSessions, false);
    let chosen_off = List::of(&ALL, &active, &chosen);
    let chosen_text = collapsed(&chosen_off, 80);
    assert!(chosen_text.contains(IDLE), "{chosen_text}");
    assert!(
        !chosen_text.contains("muse-glimmer-1.5:30b"),
        "{chosen_text}"
    );
}

#[test]
fn one_that_is_fixed_says_why_and_keeps_its_value() {
    let settings = with(|settings| {
        set(settings, Setting::SwitchLogins, false, Some(FIXED));
        settings.quality.as_mut().unwrap().fixed = Some("Set in the service.".into());
    });
    let mut chosen = Chosen {
        quality: Some(Quality::Balanced),
        to: [(Setting::SwitchLogins, true)].into(),
    };
    let which = [Setting::SwitchLogins, Setting::ClaimResets];
    let list = List::of(&which, &settings, &chosen);
    assert_eq!(
        text(&rows(&list, 48, 11).lines),
        "\
Default effort for new sessions
Set in the service.
(•) Best Opus max, Astra persistent, Neon xhigh.
( ) Balanced  Opus, Astra, and Neon at medium.

Vapor does these without asking.
[ ] Switch logins at usage limits
    VAPOR_AUTO_SWITCH_SLOT turns this off in the
    Vapor service.
[✓] Claim usage resets
    Free ones only, never paid ones."
    );
    let before = chosen.clone();
    for item in &list.items[..3] {
        assert_eq!(foot(item.foot(false, &cx(48)), 48), super::FIXED);
        chosen.turn(item);
    }
    assert_eq!(chosen, before);
    // The daemon could refuse everything because of one of them.
    assert_eq!(
        chosen.ask(&list.items, true),
        HomeRequest::Set {
            to: [(Setting::ClaimResets, true)].into(),
            quality: None,
            local_model: None,
            confirm: true,
        }
    );
}

#[test]
fn enter_does_to_an_item_what_the_words_say() {
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    let (best, balanced) = (
        What::Quality(Quality::Best),
        What::Quality(Quality::Balanced),
    );
    let claim = What::Switch(Setting::ClaimResets);
    let mut enter = |what: What| {
        let of = |chosen: &Chosen| {
            let list = List::of(&ALL, &settings, chosen);
            let item = item(&list, what);
            let does = Foot {
                left: Vec::new(),
                ..item.foot(false, &cx(75))
            };
            (foot(does, 75), item.clone())
        };
        let (says, item) = of(&chosen);
        chosen.turn(&item);
        (says, of(&chosen).1.on)
    };
    // The chosen quality has nothing to do.
    for (what, says, on) in [
        (best, "", true),
        (balanced, "Enter choose", true),
        (balanced, "", true),
        (best, "Enter choose", true),
        (claim, "Enter turn off", false),
        (claim, "Enter turn on", true),
    ] {
        assert_eq!(enter(what), (says.to_owned(), on));
    }

    // What was chosen last counts.
    let mut later = Chosen::default();
    later.to.insert(Setting::ClaimResets, false);
    chosen.join(later);
    assert!(!chosen.to[&Setting::ClaimResets]);
    assert_eq!(chosen.quality, Some(Quality::Best));
}

#[test]
fn saved_models_leave_the_default_effort_selected() {
    let settings = quality(|row| row.saved = Some("Opus high".into()));
    for quality in Quality::ALL {
        let list = List::of(&[], &settings, &Chosen::default());
        assert!(item(&list, What::Quality(Quality::Best)).on);
        let mut chosen = Chosen::default();
        chosen.turn(item(&list, What::Quality(quality)));
        assert_eq!(
            chosen.quality,
            (quality != Quality::Best).then_some(quality)
        );
        let list = List::of(&[], &settings, &chosen);
        assert!(item(&list, What::Quality(quality)).on);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_row_fits_and_no_word_gets_lost(
        width in 27_u16..=140,
        room in 0_usize..60,
        switches in proptest::collection::vec((any::<bool>(), any::<bool>()), ALL.len()),
        (balanced, fixed, saved) in any::<(bool, bool, bool)>(),
        first in any::<bool>(),
    ) {
        let settings = with(|settings| {
            for (row, (on, fixed)) in settings.rows.iter_mut().zip(&switches) {
                row.on = *on;
                row.fixed = fixed.then(|| FIXED.to_owned());
            }
            let quality = settings.quality.as_mut().unwrap();
            quality.value = if balanced { Quality::Balanced } else { Quality::Best };
            quality.fixed = fixed.then(|| FIXED.to_owned());
            quality.saved = saved.then(|| "Opus high".to_owned());
        });
        let which: &[Setting] = if first { &Setting::FIRST_RUN } else { &ALL };
        let list = List::of(which, &settings, &Chosen::default());
        prop_assert_eq!(list.items.len(), which.len() + 2);
        let rows = rows(&list, width, room);
        for line in &rows.lines {
            let cells = usize::from(line.indent) + cells(&line.left);
            prop_assert!(cells <= usize::from(width), "{} at {width}", line.text());
        }
        // The mark, the name, and the sentence of each. A long word can go on in the next row.
        // What the list leaves out stands in the last row of the screen.
        let mut whole = vec![quality_heading()];
        if !rows.short || fixed || saved {
            whole.push(list.about[0].clone());
        }
        for (n, item) in list.items.iter().enumerate() {
            if n == 2 {
                whole.push(SWITCHES.into());
            }
            let name = item.name(usize::MAX).concat();
            whole.extend(words(&name).into_iter().map(|(_, name)| name.to_owned()));
            if rows.short && first && !item.fixed && item.what == What::Switch(Setting::QuestionHints) {
                whole.push("Lines to local Ollama.".into());
            } else if !rows.short || item.must {
                whole.push(item.says.clone());
            } else if item.what == What::Switch(Setting::MissionScaling) {
                whole.push("Use spare weekly quota.".into());
            } else if item.what == What::Switch(Setting::Shepherd) && (first || !item.on) {
                whole.push("GitHub PRs every 2h.".into());
            }
            if item.what == What::Switch(Setting::Shepherd) && !item.must {
                whole.push("Removes merged worktrees after 7 days.".into());
            }
            let notice = matches!(
                item.what,
                What::Switch(
                    Setting::SummarizeSessions | Setting::LocalSummaries | Setting::QuestionHints
                )
            );
            if width < 48 && notice && !item.fixed {
                whole.push(item.more.clone());
            }
        }
        let without_spaces = |text: &str| text.split_whitespace().collect::<String>();
        let shown = rows.lines.iter().map(Line::text).collect::<String>();
        prop_assert_eq!(without_spaces(&shown), without_spaces(&whole.concat()));
    }
}
