// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Operations in one Home turn. Both surfaces use the same driver. Blood
//! receives facts, never the event payload, native handles or a callback.
//! Source builds without Blood keep the reference rule.

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
#[repr(u8)]
pub enum Step {
    Stop = 0,
    Schedule = 1,
    Wait = 2,
    Animate = 3,
    Begin = 4,
    Dispatch = 5,
    Gather = 6,
    Settle = 7,
    Prepare = 8,
    Effect = 9,
    Reconcile = 10,
    Defer = 11,
    Restart = 12,
    Checkpoint = 13,
    Save = 14,
    Project = 15,
    Paint = 16,
    Receipt = 17,
    Publish = 18,
}

#[cfg(feature = "blood")]
const STEPS: [Step; 19] = [
    Step::Stop,
    Step::Schedule,
    Step::Wait,
    Step::Animate,
    Step::Begin,
    Step::Dispatch,
    Step::Gather,
    Step::Settle,
    Step::Prepare,
    Step::Effect,
    Step::Reconcile,
    Step::Defer,
    Step::Restart,
    Step::Checkpoint,
    Step::Save,
    Step::Project,
    Step::Paint,
    Step::Receipt,
    Step::Publish,
];

impl Step {
    pub fn done(self) -> Self {
        self.decide(0, 0, 0)
    }

    pub fn observed(self, yes: bool) -> Self {
        self.decide(u8::from(yes), 0, 0)
    }

    pub fn timed(self, yes: bool, now: u64, due: u64) -> Self {
        self.decide(u8::from(yes), now, due)
    }

    pub fn restart(requested: bool, parsing: bool, stopped: bool, now: u64, due: u64) -> Self {
        let flags = u8::from(requested) | u8::from(parsing) << 1 | u8::from(stopped) << 2;
        Self::Reconcile.decide(flags, now, due)
    }

    fn decide(self, flags: u8, now: u64, due: u64) -> Self {
        #[cfg(feature = "blood")]
        {
            let tag = crate::blood::turn(self as u8, flags, now, due);
            STEPS.get(usize::from(tag)).copied().unwrap_or(Self::Stop)
        }
        #[cfg(not(feature = "blood"))]
        self.source(flags, now, due)
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn source(self, flags: u8, now: u64, due: u64) -> Self {
        use Step::*;
        if flags > if self == Reconcile { 7 } else { 1 } {
            return Stop;
        }
        match self {
            Schedule | Animate => Wait,
            Wait if flags != 0 || now >= due => Begin,
            Wait => Animate,
            Begin | Gather if flags != 0 => Dispatch,
            Dispatch if now < due => Gather,
            Begin | Gather | Dispatch => Settle,
            Prepare | Effect if flags != 0 => Effect,
            Settle | Effect => Prepare,
            Prepare => Reconcile,
            Reconcile if flags == 1 && now >= due => Restart,
            Reconcile if flags == 1 => Defer,
            Reconcile | Defer => Checkpoint,
            Checkpoint if flags != 0 && now >= due => Save,
            Checkpoint | Save => Project,
            Project if flags != 0 => Paint,
            Paint if flags != 0 => Receipt,
            Paint | Project | Receipt => Publish,
            Publish => Schedule,
            Restart | Stop => Stop,
        }
    }
}

pub fn reach(
    narrow: bool,
    exact: bool,
    same_row: bool,
    column: u16,
    start: u16,
    width: u16,
) -> Option<u16> {
    #[cfg(feature = "blood")]
    {
        let flags = u8::from(narrow) | u8::from(exact) << 1 | u8::from(same_row) << 2;
        crate::blood::reach(flags, column, start, width)
    }
    #[cfg(not(feature = "blood"))]
    reference_hit(narrow, exact, same_row, column, start, width)
}

#[cfg(any(test, not(feature = "blood")))]
fn reference_hit(
    narrow: bool,
    exact: bool,
    same_row: bool,
    column: u16,
    start: u16,
    width: u16,
) -> Option<u16> {
    let end = start.saturating_add(width.saturating_sub(1));
    let away = start.saturating_sub(column).max(column.saturating_sub(end));
    if exact && (away != 0 || !same_row || width == 0) {
        return None;
    }
    (away <= if narrow { 2 } else { 0 }).then_some(away)
}

#[cfg(all(test, feature = "blood"))]
mod tests {
    use super::*;

    // [screen.guard] [screen.fast]
    #[test]
    fn all_observations_match_the_source_turn_at_every_boundary() {
        for (tag, step) in STEPS.iter().copied().enumerate() {
            assert_eq!(tag, step as usize);
            for flags in 0..=u8::MAX {
                for (now, due) in [
                    (0, 0),
                    (0, 1),
                    (10, 9),
                    (u64::MAX - 1, u64::MAX),
                    (u64::MAX, u64::MAX),
                ] {
                    assert_eq!(
                        step.decide(flags, now, due),
                        step.source(flags, now, due),
                        "{step:?} {flags} {now} {due}"
                    );
                }
            }
        }
    }

    // [screen.tap] [screen.widths]
    #[test]
    fn exact_links_and_ordinary_buttons_use_the_same_cells_as_the_terminal() {
        for narrow in [false, true] {
            for exact in [false, true] {
                for same in [false, true] {
                    for start in [0u16, 1, 2, 39, 59, 79, 65534, 65535] {
                        for width in [0u16, 1, 2, 10, 65535] {
                            for x in (0..=83).chain(65530..=u16::MAX) {
                                assert_eq!(
                                    reach(narrow, exact, same, x, start, width),
                                    reference_hit(narrow, exact, same, x, start, width)
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
