// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] [sessions.reopen] Opening a reader is distinct from
//! asking Rex to resume a conversation. A native action needs a review.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Details,
    Answer,
    Continue,
    Reopen,
}

#[derive(Clone, Copy)]
pub struct SessionPath(u8);

impl SessionPath {
    pub fn new(finished: bool, interrupted: bool, closed: bool) -> Self {
        Self(u8::from(finished) | (u8::from(interrupted) << 1) | (u8::from(closed) << 2))
    }

    pub fn enter(self) -> Option<Destination> {
        match choose(self.0, 0) {
            1 => Some(Destination::Details),
            2 => Some(Destination::Answer),
            3 => Some(Destination::Continue),
            4 => Some(Destination::Reopen),
            _ => None,
        }
    }

    pub fn review(self, personal: bool, ready: bool, current: bool) -> Option<Destination> {
        let facts =
            self.0 | (u8::from(personal) << 3) | (u8::from(ready) << 4) | (u8::from(current) << 5);
        match choose(facts, 1) {
            3 => Some(Destination::Continue),
            4 => Some(Destination::Reopen),
            _ => None,
        }
    }
}

fn choose(facts: u8, surface: u8) -> u8 {
    #[cfg(feature = "blood")]
    return crate::blood::session_path(facts, surface);
    #[cfg(not(feature = "blood"))]
    portable(facts, surface)
}

#[cfg(any(not(feature = "blood"), test))]
fn portable(facts: u8, surface: u8) -> u8 {
    match (surface, facts) {
        (0, 0..=63) => [1, 2, 3, 2, 4, 2, 3, 2][usize::from(facts % 8)],
        (1, 58 | 62) => 3,
        (1, 60) => 4,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.open] [sessions.reopen] Reopen is never offered for a
    // stale session or in place of a finished answer.
    #[test]
    fn check_all_session_paths() {
        use Destination::{Answer, Continue, Details, Reopen};
        for bits in 0..=u8::MAX {
            for surface in 0..=u8::MAX {
                assert_eq!(
                    choose(bits, surface),
                    portable(bits, surface),
                    "{bits} on {surface}"
                );
            }
            let flag = |n: u8| bits & n != 0;
            let path = SessionPath::new(flag(1), flag(2), flag(4));
            let want = if flag(1) {
                Answer
            } else if flag(2) {
                Continue
            } else if flag(4) {
                Reopen
            } else {
                Details
            };
            assert_eq!(path.enter(), Some(want));
            assert_eq!(
                path.review(flag(8), flag(16), flag(32)),
                (flag(8) && flag(16) && flag(32) && matches!(want, Continue | Reopen))
                    .then_some(want)
            );
        }
    }
}
