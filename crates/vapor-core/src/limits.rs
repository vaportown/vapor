// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Decisions on previously decoded facts. The caller retains all text,
//! version data, notice state, I/O and authority to take an action.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MenuRow {
    Blank,
    Text,
    Item,
    PointedNumber,
    Hint,
}

pub const MENU_ROWS: usize = 19;

/// Zero or more distinct, consecutive spans in a possible menu. A refusal
/// is separate from an empty list. The caller holds automated keys on error.
pub fn menu_items(rows: &[MenuRow]) -> Option<Vec<Range<usize>>> {
    let mut tags = [0u8; MENU_ROWS];
    let tags = tags.get_mut(..rows.len())?;
    if tags.is_empty() {
        return None;
    }
    for (tag, row) in tags.iter_mut().zip(rows) {
        *tag = *row as u8;
    }
    #[cfg(feature = "blood")]
    if !crate::blood::menu(tags) {
        return None;
    }
    #[cfg(not(feature = "blood"))]
    source_menu(tags);
    ranges(tags)
}

fn ranges(tags: &[u8]) -> Option<Vec<Range<usize>>> {
    let mut items: Vec<Range<usize>> = Vec::new();
    for (i, tag) in tags.iter().enumerate() {
        match *tag {
            0 => {}
            1 => items.push(i..i + 1),
            2 => {
                let last = items.last_mut()?;
                if last.end != i {
                    return None;
                }
                last.end += 1;
            }
            _ => return None,
        }
    }
    Some(items)
}

#[cfg(any(test, not(feature = "blood")))]
fn source_menu(tags: &mut [u8]) {
    let menu = tags.iter().any(|tag| matches!(tag, 3 | 4));
    let mut open = false;
    for tag in tags {
        *tag = match *tag {
            2 | 3 if menu => {
                open = true;
                1
            }
            1 if open => 2,
            _ => {
                open = false;
                0
            }
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reporting {
    Overridden,
    Unreadable,
    Disabled,
    Paused,
    AwaitNotice,
    Permitted,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Consent {
    pub overridden: bool,
    pub readable: bool,
    pub enabled: bool,
    pub notified: bool,
    pub remote: bool,
}

impl Consent {
    pub fn status(self) -> Reporting {
        #[cfg(feature = "blood")]
        {
            let flags = flags([
                self.readable,
                self.enabled,
                self.notified,
                self.remote,
                self.overridden,
            ]);
            self.checked(crate::blood::consent(flags))
        }
        #[cfg(not(feature = "blood"))]
        self.source()
    }

    #[cfg(any(test, feature = "blood"))]
    fn checked(self, tag: Option<u8>) -> Reporting {
        use Reporting::*;
        match tag {
            Some(1) => Overridden,
            Some(3) => Disabled,
            Some(4) => Paused,
            Some(5)
                if !self.overridden
                    && self.readable
                    && self.enabled
                    && !self.notified
                    && self.remote =>
            {
                AwaitNotice
            }
            // Changing the reporting state to On always requires the
            // positive local evidence, even if a valid tag is corrupted.
            Some(6)
                if !self.overridden
                    && self.readable
                    && self.enabled
                    && self.notified
                    && self.remote =>
            {
                Permitted
            }
            _ => Unreadable,
        }
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn source(self) -> Reporting {
        use Reporting::*;
        if self.overridden {
            Overridden
        } else if !self.readable {
            Unreadable
        } else if !self.enabled {
            Disabled
        } else if !self.remote {
            Paused
        } else if !self.notified {
            AwaitNotice
        } else {
            Permitted
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    RollBack,
    Current,
    Blocked,
    Critical,
    Waiting,
    Available,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Rollout {
    pub installed_blocked: bool,
    pub newer: bool,
    pub latest_blocked: bool,
    pub unsupported: bool,
    pub critical: bool,
}

impl Rollout {
    pub fn status(self, bucket: u8, percent: u8) -> Release {
        #[cfg(feature = "blood")]
        {
            let bits = flags([
                self.installed_blocked,
                self.newer,
                self.latest_blocked,
                self.unsupported,
                self.critical,
            ]);
            self.checked(
                crate::blood::rollout(bits, bucket, percent),
                bucket,
                percent,
            )
        }
        #[cfg(not(feature = "blood"))]
        self.source(bucket, percent)
    }

    #[cfg(any(test, feature = "blood"))]
    fn checked(self, tag: Option<u8>, bucket: u8, percent: u8) -> Release {
        use Release::*;
        // Never turn a bad policy call into a rollback or a download.
        // An existing block still takes effect.
        if self.installed_blocked {
            return RollBack;
        }
        if !self.newer {
            return Current;
        }
        if self.latest_blocked {
            return Blocked;
        }
        match tag {
            Some(4) if self.critical || self.unsupported => Critical,
            Some(5) => Waiting,
            Some(6) if bucket < percent && !self.critical && !self.unsupported => Available,
            _ => Current,
        }
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn source(self, bucket: u8, percent: u8) -> Release {
        use Release::*;
        if self.installed_blocked {
            RollBack
        } else if !self.newer {
            Current
        } else if self.latest_blocked {
            Blocked
        } else if self.critical || self.unsupported {
            Critical
        } else if bucket >= percent {
            Waiting
        } else {
            Available
        }
    }
}

#[cfg(feature = "blood")]
fn flags(bits: [bool; 5]) -> u8 {
    bits.into_iter()
        .enumerate()
        .fold(0, |n, (i, on)| n | (u8::from(on) << i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_cannot_wrap_across_blank_lines_or_hints() {
        use MenuRow::*;
        assert_eq!(ranges(&[1, 0, 2]), None);
        assert_eq!(ranges(&[2]), None);
        assert_eq!(ranges(&[1, 3]), None);
        assert_eq!(menu_items(&[]), None);
        assert_eq!(menu_items(&[Text; MENU_ROWS + 1]), None);
        for mut n in 0..5_usize.pow(6) {
            let rows = [(); 6].map(|()| {
                let row = [Blank, Text, Item, PointedNumber, Hint][n % 5];
                n /= 5;
                row
            });
            let mut expected = rows.map(|row| row as u8);
            source_menu(&mut expected);
            assert_eq!(menu_items(&rows), ranges(&expected), "{rows:?}");
        }
    }

    #[test]
    fn a_bad_result_cannot_enable_reporting_or_skip_a_local_override() {
        for bits in 0..32 {
            let c = Consent {
                overridden: bits & 16 != 0,
                remote: bits & 8 != 0,
                notified: bits & 4 != 0,
                enabled: bits & 2 != 0,
                readable: bits & 1 != 0,
            };
            assert_eq!(c.status(), c.source(), "{c:?}");
            assert_eq!(c.checked(None), Reporting::Unreadable);
            for tag in u8::MIN..=u8::MAX {
                let status = c.checked(Some(tag));
                assert_eq!(status == Reporting::Permitted, bits == 15 && tag == 6);
                assert_eq!(status == Reporting::AwaitNotice, bits == 11 && tag == 5);
            }
        }
    }

    #[test]
    fn a_refusal_never_downloads_or_undoes_a_block() {
        use Release::*;
        for bits in 0..32 {
            let r = Rollout {
                installed_blocked: bits & 1 != 0,
                newer: bits & 2 != 0,
                latest_blocked: bits & 4 != 0,
                unsupported: bits & 8 != 0,
                critical: bits & 16 != 0,
            };
            for bucket in [0, 1, 50, 99, 100, 255] {
                for percent in u8::MIN..=u8::MAX {
                    assert_eq!(
                        r.status(bucket, percent),
                        r.source(bucket, percent),
                        "{r:?} {bucket} {percent}"
                    );
                }
            }
            for tag in [
                None,
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(255),
            ] {
                for (bucket, percent) in [(10, 10), (0, 100)] {
                    let result = r.checked(tag, bucket, percent);
                    assert_eq!(result == RollBack, r.installed_blocked);
                    if matches!(result, Available | Critical) {
                        assert_eq!(result, r.source(bucket, percent));
                        assert!(matches!(tag, Some(4 | 6)));
                    }
                }
            }
        }
    }
}
