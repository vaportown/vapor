// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Minimum exposure for a new or moved target, measured from its actual presentation.

#[cfg(feature = "blood")]
pub use crate::blood::{
    AnswerAction, AnswerForm, AnswerStage, AnswerState, Availability, Control, Delivery,
    DeliveryEvent, Layout, LoginOption, Navigation, Panes, Paragraph, Reader, ReaderItem,
    correspond, layout, login_menu, navigation, paint, path_tail, permission_menu, read_to,
    reference, replace, row_cues, sections, style, visits,
};

/// A display value, the value to save, and whether one change can be
/// reviewed. Omission keeps an untouched setting out of an ordinary save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switch {
    pub on: bool,
    pub save: Option<bool>,
    pub review: bool,
}

pub fn switch(on: bool, fixed: bool, idle: bool, setup: bool, pick: Option<bool>) -> Switch {
    #[cfg(feature = "blood")]
    {
        let flags =
            u8::from(on) | u8::from(fixed) << 1 | u8::from(idle) << 2 | u8::from(setup) << 3;
        let choice = pick.map_or(0, |value| u8::from(value) + 1);
        if let Some(bits) = crate::blood::switch(flags, choice) {
            let shown = bits & 1 != 0;
            return Switch {
                on: shown,
                save: (bits & 2 != 0).then_some(shown),
                review: bits & 4 != 0,
            };
        }
    }
    // A compiler fault must not silently omit a setup answer. Keep the
    // existing source behavior for all switches in that case.
    source_switch(on, fixed, idle, setup, pick)
}

fn source_switch(on: bool, fixed: bool, idle: bool, setup: bool, pick: Option<bool>) -> Switch {
    Switch {
        on: if fixed { on } else { pick.unwrap_or(on) },
        save: if fixed {
            None
        } else {
            pick.or(setup.then_some(on))
        },
        review: !fixed && !idle && !setup && pick.is_none(),
    }
}

#[cfg(all(test, feature = "blood"))]
#[test]
fn every_switch_plan_matches_the_terminal() {
    for flags in 0..16u8 {
        let [on, fixed, idle, setup] = std::array::from_fn(|i| flags & (1 << i) != 0);
        for pick in [None, Some(false), Some(true)] {
            let code = pick.map_or(0, |v| u8::from(v) + 1);
            assert!(crate::blood::switch(flags, code).is_some());
            assert_eq!(
                switch(on, fixed, idle, setup, pick),
                source_switch(on, fixed, idle, setup, pick)
            );
        }
    }
}

pub const HOLD_MS: u64 = 400;

/// An invalid result leaves the control unavailable.
pub fn held(first: u64, at: u64) -> bool {
    #[cfg(feature = "blood")]
    {
        crate::blood::held(first, at).unwrap_or(false)
    }
    #[cfg(not(feature = "blood"))]
    {
        at.saturating_sub(first) >= HOLD_MS
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Separate,
    Insert,
    Delete,
}

/// The source and release builds share the same history and marks. This
/// rule only decides whether the next change belongs in the same undo item.
pub fn group(facts: [bool; 5], start: usize, added: usize, next: usize, removed: usize) -> Group {
    #[cfg(feature = "blood")]
    {
        crate::blood::group(facts, start, added, next, removed)
    }
    #[cfg(not(feature = "blood"))]
    {
        source_group(facts, start, added, next, removed)
    }
}

#[cfg(any(not(feature = "blood"), test))]
fn source_group(
    facts: [bool; 5],
    start: usize,
    added: usize,
    next: usize,
    removed: usize,
) -> Group {
    let [continuous, insert, delete, was_space, is_space] = facts;
    if !continuous {
        return Group::Separate;
    }
    if (insert || added > 0)
        && removed == 0
        && start.checked_add(added) == Some(next)
        && (!was_space || is_space)
    {
        Group::Insert
    } else if added == 0 && delete && next.checked_add(removed) == Some(start) {
        Group::Delete
    } else {
        Group::Separate
    }
}

#[cfg(all(test, feature = "blood"))]
mod tests {
    use super::*;

    // [screen.select]
    #[test]
    fn adjacent_insertions_and_deletions_group_the_same_undo_steps() {
        for bits in 0..32 {
            let facts = std::array::from_fn(|i| bits & (1 << i) != 0);
            for start in [0, 1, 7, usize::MAX] {
                for next in [0, 1, 4, 7, usize::MAX] {
                    for added in [0, 1, 3, usize::MAX] {
                        for removed in [0, 1, 3, usize::MAX] {
                            assert_eq!(
                                group(facts, start, added, next, removed),
                                source_group(facts, start, added, next, removed)
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A new search prefers its first session. A background event keeps the
/// old position if the selected item disappeared, including an empty list.
pub fn session_focus(
    by_key: bool,
    here: Option<usize>,
    first: Option<usize>,
    last: usize,
    count: usize,
) -> usize {
    #[cfg(feature = "blood")]
    if let Some(index) = crate::blood::focus(by_key, here, first, last, count) {
        return index;
    }
    here.unwrap_or_else(|| {
        if by_key {
            first.unwrap_or_default()
        } else {
            last
        }
    })
    .min(count.saturating_sub(1))
}

#[cfg(test)]
mod focus_tests {
    use super::*;

    // [sessions.search]
    #[test]
    fn session_focus_never_leaves_the_current_list() {
        for len in 0usize..18 {
            for keyed in [false, true] {
                for old in [0, len / 2, len, usize::MAX] {
                    let first = len.checked_sub(1);
                    let normal = if keyed {
                        first.unwrap_or(0)
                    } else {
                        old.min(len.saturating_sub(1))
                    };
                    assert_eq!(session_focus(keyed, None, first, old, len), normal);
                    for index in 0..len {
                        assert_eq!(session_focus(keyed, Some(index), first, old, len), index);
                        #[cfg(feature = "blood")]
                        assert_eq!(
                            crate::blood::focus(keyed, Some(index), first, old, len),
                            Some(index)
                        );
                    }
                }
            }
        }
    }
}
