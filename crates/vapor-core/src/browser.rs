// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Completion of one user-confirmed browser request. Selecting a link,
//! rendering its destination or copying the URL never enters this state.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
    #[default]
    Ready,
    Opening(u64),
    Opened,
    Failed,
}

impl Browser {
    pub fn begin(&mut self, number: u64) -> bool {
        self.apply(0, number)
    }

    pub fn finish(&mut self, number: u64, ok: bool) -> bool {
        self.apply(if ok { 1 } else { 2 }, number)
    }

    fn apply(&mut self, event: u8, number: u64) -> bool {
        let (phase, waiting) = match *self {
            Self::Ready => (0, 0),
            Self::Opening(id) => (1, id),
            Self::Opened => (2, 0),
            Self::Failed => (3, 0),
        };
        #[cfg(feature = "blood")]
        let transition = crate::blood::browser(phase, event, waiting, number);
        #[cfg(not(feature = "blood"))]
        let transition = portable(phase, event, waiting, number);
        *self = match transition {
            1 if event == 0 => Self::Opening(number),
            2 if event == 1 => Self::Opened,
            3 if event == 2 => Self::Failed,
            _ => return false,
        };
        true
    }
}

#[cfg(any(not(feature = "blood"), test))]
fn portable(phase: u8, event: u8, waiting: u64, number: u64) -> u8 {
    match (phase, event, waiting) {
        (0, 0, 0) if number > 0 => 1,
        (1, 1 | 2, id) if id != 0 && id == number => event + 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [screen.guard] A click and its late reply cannot open the next link.
    #[test]
    fn one_completion_for_each_new_address() {
        for number in [1, 2, u64::MAX] {
            for ok in [false, true] {
                let mut browser = Browser::default();
                assert!(!browser.begin(0));
                assert!(!browser.finish(number, ok));
                assert!(browser.begin(number));
                assert!(!browser.begin(number));
                assert!(!browser.finish(number.wrapping_add(1), ok));
                assert_eq!(browser, Browser::Opening(number));
                assert!(browser.finish(number, ok));
                assert!(!browser.finish(number, !ok));
                assert!(!browser.begin(1));
                assert_eq!(browser, if ok { Browser::Opened } else { Browser::Failed });
            }
        }
    }

    #[cfg(feature = "blood")]
    #[test]
    fn compare_the_browser_transition_across_the_bridge() {
        let ids = [0, 1, 2, 1 << 32, u64::MAX];
        for phase in 0..=u8::MAX {
            for event in [0, 1, 2, 3, u8::MAX] {
                for waiting in ids {
                    for number in ids {
                        assert_eq!(
                            crate::blood::browser(phase, event, waiting, number),
                            portable(phase, event, waiting, number)
                        );
                    }
                }
            }
        }
    }
}
