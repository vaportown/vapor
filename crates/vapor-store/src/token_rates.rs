// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [usage.line] Reported tokens in equal rolling intervals. All times use
//! UTC seconds. The five-minute buckets end at the same instant for all
//! three rates, even across a clock or time zone change.

use crate::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqliteConn};
use crate::used::{UsedAnswer, UsedFile};
use std::collections::BTreeMap;
use vapor_proto::home::{Secs, TokenRate, Trend};

const SLOT: Secs = 300;
const HOUR: u64 = 3_600 / SLOT;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const SPANS: [u64; 3] = [HOUR, DAY, WEEK];
pub const HISTORY: Secs = 2 * WEEK * SLOT;

/// A copied answer can arrive on another login. Keep its first timestamp,
/// and add only the increase if the client finishes reporting it later.
pub(crate) fn add(conn: &SqliteConn, answers: &[UsedAnswer], now: Secs) -> Result<(), String> {
    let end = now / SLOT;
    let mut bins = BTreeMap::<u64, u64>::new();
    for answer in answers {
        let slot = answer.at / SLOT;
        if slot < end.saturating_sub(2 * WEEK) || answer.at > now {
            continue;
        }
        let Some(tokens) = answer
            .tokens
            .and_then(|counts| counts.into_iter().try_fold(0_u64, u64::checked_add))
        else {
            continue;
        };
        if tokens == 0 || tokens > i64::MAX as u64 {
            continue;
        }
        let seen = conn.query_cached(
            "SELECT slot,tokens FROM token_answers WHERE id=?1",
            &[answer.id.into()],
        )?;
        let (slot, before) = seen
            .first()
            .map_or((slot, 0), |r| (r.get_u64(0), r.get_u64(1)));
        if tokens <= before {
            continue;
        }
        conn.execute_cached(
            "INSERT OR REPLACE INTO token_answers(id,slot,tokens) VALUES(?1,?2,?3)",
            &[answer.id.into(), slot.into(), tokens.into()],
        )?;
        let bin = bins.entry(slot).or_default();
        *bin = bin.saturating_add(tokens - before);
    }
    for (slot, tokens) in bins {
        conn.execute_cached(
            "INSERT INTO token_bins(slot,tokens) VALUES(?1,?2)
             ON CONFLICT(slot) DO UPDATE SET tokens=min(tokens+excluded.tokens,9223372036854775807)",
            &[slot.into(), tokens.min(i64::MAX as u64).into()],
        )?;
    }
    Ok(())
}

struct History {
    first: u64,
    peaks: [u64; 3],
    bins: Vec<(u64, u64)>,
}

impl History {
    fn read(conn: &SqliteConn, end: u64) -> Result<Option<Self>, String> {
        let bins = conn.query_cached(
            "SELECT slot,tokens FROM token_bins WHERE slot<?1 ORDER BY slot",
            &[end.into()],
        )?;
        let peaks = conn.query_cached(
            "SELECT first,hour,day,week FROM token_peaks WHERE id=1",
            &[],
        )?;
        let old = peaks.first();
        let Some(start) = bins.first().or(old).map(|row| row.get_u64(0)) else {
            return Ok(None);
        };
        let first = old.map_or(start, |row| row.get_u64(0).min(start));
        let peaks = std::array::from_fn(|i| old.map_or(0, |row| row.get_u64(i + 1)));
        let bin = |r: &SqlRow| (r.get_u64(0), r.get_u64(1));
        Ok(Some(Self {
            first,
            peaks,
            bins: bins.iter().map(bin).collect(),
        }))
    }

    /// A rolling sum can increase only in a bucket that has answers. Visit
    /// each occupied bucket twice at most, even after a long break.
    fn peak(&self, i: usize, end: u64) -> u64 {
        let mut best = self.peaks[i];
        let mut sum = 0_u128;
        let mut left = 0;
        for &(slot, tokens) in &self.bins {
            if slot + 1 >= end {
                break;
            }
            sum += u128::from(tokens);
            while self.bins[left].0 + SPANS[i] <= slot {
                sum -= u128::from(self.bins[left].1);
                left += 1;
            }
            best = best.max(sum.min(i64::MAX as u128) as u64);
        }
        best
    }

    fn rate(&self, i: usize, end: u64) -> TokenRate {
        let span = SPANS[i];
        let start = |ago| {
            self.bins
                .partition_point(|&(slot, _)| slot < end.saturating_sub(ago))
        };
        let sum = |bins: &[(u64, u64)]| {
            bins.iter()
                .fold(0_u64, |n, &(_, used)| n.saturating_add(used))
                .min(i64::MAX as u64)
        };
        let first = start(span);
        let tokens = sum(&self.bins[first..]);
        let trend = (end.saturating_sub(self.first) >= 2 * span).then(|| {
            let before = sum(&self.bins[start(2 * span)..first]);
            match tokens.cmp(&before) {
                std::cmp::Ordering::Less => Trend::Down,
                std::cmp::Ordering::Equal => Trend::Same,
                std::cmp::Ordering::Greater if tokens > self.peak(i, end) => Trend::Record,
                std::cmp::Ordering::Greater => Trend::Up,
            }
        });
        TokenRate { tokens, trend }
    }
}

impl VaporStore {
    /// Report the last complete hour, day, and week, aligned to five minutes.
    pub fn token_rates(&self, now: Secs) -> Result<Option<[TokenRate; 3]>, String> {
        let end = now / SLOT;
        let history = self.read(|conn| conn.with_snapshot(|conn| History::read(conn, end)))?;
        Ok(history.map(|h| std::array::from_fn(|i| h.rate(i, end))))
    }

    pub fn token_reader(&self, path: &str) -> Result<Option<String>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT reader FROM token_files WHERE path=?1",
                &[path.into()],
            )?;
            Ok(rows.first().map(|row| row.get_string(0)))
        })
    }

    pub fn count_tokens(
        &self,
        file: Option<&UsedFile>,
        answers: &[UsedAnswer],
        now: Secs,
    ) -> Result<(), String> {
        self.write_tx(|conn| {
            add(conn, answers, now)?;
            if let Some(file) = file {
                conn.execute_cached(
                    "INSERT OR REPLACE INTO token_files(path,reader,updated) VALUES(?1,?2,?3)",
                    &[
                        file.path.as_str().into(),
                        file.reader.as_str().into(),
                        now.into(),
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Once a day, retire old IDs and preserve the peaks before discarding
    /// any part of a window. The extra week covers late reports at day 14.
    pub fn prune_tokens(&self, now: Secs) -> Result<(), String> {
        let end = now / SLOT;
        self.write_tx(|conn| {
            let before = end.saturating_sub(3*WEEK);
            if let Some(h) = History::read(conn,end)? && h.bins.first().is_some_and(|b| b.0 < before) {
                let [hour,day,week] = [0,1,2].map(|i|h.peak(i,end));
                conn.execute_cached(
                    "INSERT OR REPLACE INTO token_peaks(id,first,hour,day,week) VALUES(1,?1,?2,?3,?4)",
                    &[h.first.into(),hour.into(),day.into(),week.into()])?;
                conn.execute_cached("DELETE FROM token_bins WHERE slot<?1", &[before.into()])?;
            }
            conn.execute_cached("DELETE FROM token_answers WHERE slot<?1", &[end.saturating_sub(2*WEEK).into()])?;
            conn.execute_cached("DELETE FROM token_files WHERE updated<?1", &[now.saturating_sub(HISTORY).into()])?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::home::Trend::*;

    const HOUR: Secs = 3_600;
    const DAY: Secs = HOUR * 24;
    const NOW: Secs = 40 * DAY;
    fn answer(id: u64, at: Secs, tokens: u64) -> UsedAnswer {
        UsedAnswer {
            id,
            at,
            day: 0,
            model: "sample".into(),
            client: "codex",
            tokens: Some([tokens, 0, 0, 0, 0]),
        }
    }

    // [usage.line] Rolling windows exclude the unfinished bucket. A restart,
    // copied answer, or larger final reading must leave only one total.
    #[test]
    fn token_rates_survive_replay_quiet_gaps_and_late_counts() {
        let dir = crate::TestDir::new("vapor-token-rates");
        let open = || VaporStore::open(&dir.join("usage.db"), "test").unwrap();
        let db = open();
        assert_eq!(db.token_rates(NOW).unwrap(), None);
        let answers = [
            answer(1, NOW - 14 * DAY, 900),
            answer(2, NOW - 2 * DAY, 300),
            answer(3, NOW - 2 * HOUR, 70),
            answer(4, NOW - HOUR, 30),
            answer(5, NOW - 1, 20),
            answer(6, NOW, 40),
        ];
        db.count_tokens(None, &answers, NOW).unwrap();
        drop(db);
        let db = open();
        db.count_tokens(None, &answers, NOW).unwrap();
        let [hour, day, week] = db.token_rates(NOW).unwrap().unwrap();
        assert_eq!(
            hour,
            TokenRate {
                tokens: 50,
                trend: Some(Down)
            }
        );
        assert_eq!(
            day,
            TokenRate {
                tokens: 120,
                trend: Some(Down)
            }
        );
        assert_eq!(
            week,
            TokenRate {
                tokens: 420,
                trend: Some(Down)
            }
        );
        db.count_tokens(None, &[answer(5, NOW - 1, 1_000)], NOW)
            .unwrap();
        let rates = db.token_rates(NOW).unwrap().unwrap();
        assert_eq!(
            rates[0],
            TokenRate {
                tokens: 1030,
                trend: Some(Record)
            }
        );
        assert_eq!(db.token_rates(NOW).unwrap(), Some(rates));
        let later = NOW + 35 * DAY;
        db.count_tokens(None, &[answer(7, later - 1, 400)], later)
            .unwrap();
        db.prune_tokens(later).unwrap();
        assert_eq!(
            open().token_rates(later).unwrap().unwrap()[0],
            TokenRate {
                tokens: 400,
                trend: Some(Up)
            }
        );
    }

    // [usage.line] Reject invalid timestamps, preserve ties, and hide trends on a short history.
    #[test]
    fn a_first_or_equal_count_is_not_a_record() {
        let db = VaporStore::open_in_memory("test").unwrap();
        db.count_tokens(
            None,
            &[
                answer(1, NOW - 1, 25),
                answer(2, u64::MAX, 100),
                answer(3, 0, 100),
            ],
            NOW,
        )
        .unwrap();
        assert_eq!(
            db.token_rates(NOW).unwrap().unwrap()[0],
            TokenRate {
                tokens: 25,
                trend: None
            }
        );
        db.count_tokens(None, &[answer(4, NOW - 2 * HOUR, 25)], NOW)
            .unwrap();
        assert_eq!(db.token_rates(NOW).unwrap().unwrap()[0].trend, Some(Same));
    }
}
