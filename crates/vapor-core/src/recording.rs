// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read-only projections over already decoded client records. No identifiers,
//! conversation text, credentials, price tables or filesystem access.

/// Where a provider includes cached tokens in another counter.
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub enum Included {
    CacheInInput = 1,
    LongWritesInTotal = 2,
}

impl Included {
    /// Input, cache hits, short cache writes, long cache writes, output.
    /// Invalid counters leave usage unknown, as distinct from reported zero.
    pub fn split(self, values: [u64; 5]) -> Option<[u64; 5]> {
        #[cfg(feature = "blood")]
        {
            crate::blood::counts(self as u8, values)
        }
        #[cfg(not(feature = "blood"))]
        {
            self.source(values)
        }
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn source(self, [input, read, written, hour, output]: [u64; 5]) -> Option<[u64; 5]> {
        match self {
            Self::CacheInInput if hour == 0 => Some([
                input.checked_sub(read)?.checked_sub(written)?,
                read,
                written,
                0,
                output,
            ]),
            Self::CacheInInput => None,
            Self::LongWritesInTotal => {
                Some([input, read, written.checked_sub(hour)?, hour, output])
            }
        }
    }
}

/// The two bits retained by the existing Codex usage reader across restarts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Thread {
    pub individual: bool,
    pub fast: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    Metadata { fork: bool },
    Tier { own: bool, fast: bool },
    Answer { own: bool, named: bool },
    Total { answered: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Count {
    Ignore,
    Answer,
    Gap,
}

impl Thread {
    pub fn observe(self, entry: Entry) -> (Self, Count) {
        #[cfg(feature = "blood")]
        {
            let (kind, first, second) = match entry {
                Entry::Metadata { fork } => (0, fork, false),
                Entry::Tier { own, fast } => (1, own, fast),
                Entry::Answer { own, named } => (2, own, named),
                Entry::Total { answered } => (3, answered, false),
            };
            let pair = |a, b| u8::from(a) | u8::from(b) << 1;
            if let Some(bits) =
                crate::blood::record(pair(self.individual, self.fast), kind, pair(first, second))
            {
                let next = Self {
                    individual: bits & 1 != 0,
                    fast: bits & 2 != 0,
                };
                let count = match bits >> 2 {
                    1 => Count::Answer,
                    2 => Count::Gap,
                    _ => Count::Ignore,
                };
                return (next, count);
            }
        }
        // Never lose an answer on a runtime fault. The same reference
        // implementation also runs in compiler-free source builds.
        self.source(entry)
    }

    fn source(mut self, entry: Entry) -> (Self, Count) {
        match entry {
            Entry::Metadata { fork } => self.individual |= fork,
            Entry::Tier { own: true, fast } => self.fast = fast,
            Entry::Answer {
                own: true,
                named: true,
            } => {
                self.individual = true;
                return (self, Count::Answer);
            }
            Entry::Total { answered: true } if !self.individual => return (self, Count::Gap),
            _ => {}
        }
        (self, Count::Ignore)
    }
}

/// A later turn retires a reply even before it has a new one to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Activity {
    pub clear_reply: bool,
    pub show_item: bool,
    pub withhold_answer: bool,
}

impl Activity {
    /// Start, previous answer, unavailable, failure, duplicate, work, completed item.
    pub fn project(facts: [bool; 7]) -> Self {
        #[cfg(feature = "blood")]
        {
            let flags = facts
                .into_iter()
                .enumerate()
                .fold(0u8, |bits, (i, set)| bits | (u8::from(set) << i));
            if let Some(bits) = crate::blood::recent(flags) {
                return Self {
                    clear_reply: bits & 1 != 0,
                    show_item: bits & 2 != 0,
                    withhold_answer: bits & 4 != 0,
                };
            }
        }
        Self::source(facts)
    }

    fn source(
        [
            start,
            answered,
            unavailable,
            failed,
            duplicate,
            active,
            item,
        ]: [bool; 7],
    ) -> Self {
        Self {
            clear_reply: start || answered && (unavailable || failed || !duplicate && active),
            show_item: item,
            withhold_answer: item && unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_cache_token_is_counted_twice_even_at_the_counter_limit() {
        let values = [0, 1, 2, u64::MAX - 1, u64::MAX];
        for layout in [Included::CacheInInput, Included::LongWritesInTotal] {
            for input in values {
                for read in values {
                    for written in values {
                        for hour in values {
                            let row = [input, read, written, hour, u64::MAX];
                            assert_eq!(layout.split(row), layout.source(row), "{layout:?} {row:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn copies_and_cancellations_have_the_same_meaning_on_both_screens() {
        for flags in 0..128u8 {
            let facts = std::array::from_fn(|i| flags & (1 << i) != 0);
            #[cfg(feature = "blood")]
            assert!(crate::blood::recent(flags).is_some());
            assert_eq!(Activity::project(facts), Activity::source(facts));
        }
    }

    #[test]
    fn tiers_and_running_totals_follow_their_thread() {
        for bits in 0..4u8 {
            let state = Thread {
                individual: bits & 1 != 0,
                fast: bits & 2 != 0,
            };
            for facts in 0..4u8 {
                let own = facts & 1 != 0;
                let second = facts & 2 != 0;
                for entry in [
                    Entry::Metadata { fork: own },
                    Entry::Tier { own, fast: second },
                    Entry::Answer { own, named: second },
                    Entry::Total { answered: own },
                ] {
                    assert_eq!(state.observe(entry), state.source(entry));
                }
                #[cfg(feature = "blood")]
                for kind in 0..4 {
                    assert!(crate::blood::record(bits, kind, facts).is_some());
                }
            }
        }
    }
}
