// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What each mission used, in tokens, by day and model, and the letters of its repository.
//!
//! An answer counts once, however many lines and files it stands in. Its numbers, the sums,
//! and how far its file was read are saved together. So a daemon that stops in the middle of
//! it neither loses an answer nor counts it twice. Prices aren't here, because they change.

use crate::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal};
use std::collections::BTreeMap;
use vapor_proto::home::Secs;

/// Input, what came from the cache, what went into it for five minutes, what went into it for
/// an hour, and output. No token is in two of them.
pub type Tokens = [u64; 5];

/// The daemon's event log names the task. The longer-lived limit history
/// can also supply switches by wrapper. Never include a notification's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FuelMark {
    TaskSwitch {
        task: String,
        at: Secs,
    },
    Switch {
        wrapper: String,
        at: Secs,
    },
    Request {
        task: Option<String>,
        mission: Option<String>,
        at: Secs,
    },
}

/// A file in which a client writes down what a mission's session used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedFile {
    pub path: String,
    /// Nothing from before counts.
    pub since: Secs,
    /// Who reads it, and how far they are.
    pub reader: String,
}

/// An answer of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedAnswer {
    /// The same in every copy.
    pub id: u64,
    pub at: Secs,
    /// Since 1970, where the person is.
    pub day: i64,
    pub client: &'static str,
    pub model: String,
    /// `None` when nobody knows.
    pub tokens: Option<Tokens>,
}

/// What a mission used of one model in one day.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsedDay {
    pub day: i64,
    pub client: String,
    pub model: String,
    pub tokens: Tokens,
    /// The most that one answer read.
    pub largest: u64,
    /// So many answers came without numbers.
    pub unknown: u64,
}

/// A mission, as whoever counts needs to know it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counted {
    pub id: String,
    pub folder: String,
    pub created: Secs,
    pub revision: u64,
    pub archived: bool,
    /// Its files were read to the end after it was archived.
    pub settled: bool,
    /// The folder that its letters are for, its repository, and the letters.
    pub code: Option<(String, String, String)>,
}

fn tokens(row: &SqlRow, from: usize) -> Tokens {
    std::array::from_fn(|kind| row.get_u64(from + kind))
}

impl VaporStore {
    /// [sessions.live] [missions.fuel] Include resolved requests at the time
    /// they opened. Page by time and owner or id so unrelated records, even
    /// at the same instant, can never crowd a marker out. Release the store
    /// lock before the caller looks up the owners of the events.
    pub fn fuel_events(
        &self,
        since: Secs,
        now: Secs,
        mut visit: impl FnMut(Vec<FuelMark>),
    ) -> Result<(), String> {
        const PAGE: u64 = 1024;
        let mut page = |sql: &str, first: u64, last: u64, mark: fn(&SqlRow) -> FuelMark| {
            let mut time = first;
            let mut id = String::new();
            loop {
                let rows = self.read(|conn| {
                    conn.query_cached(
                        sql,
                        &[time.into(), id.as_str().into(), last.into(), PAGE.into()],
                    )
                })?;
                let Some(end) = rows.last() else { break };
                visit(rows.iter().map(mark).collect());
                if rows.len() < PAGE as usize {
                    break;
                }
                time = end.get_u64(0);
                id = end.get_string(1);
            }
            Ok::<_, String>(())
        };
        // A task can reopen with a new wrapper. Use the durable owner from
        // daemon commitments even after the old wrapper mapping is gone.
        page(
            "SELECT DISTINCT time,session FROM events
             WHERE type='session.switch.committed' AND source='daemon' AND trust='internal'
               AND session IS NOT NULL AND (time,session) > (?1,?2) AND time <= ?3
             ORDER BY time,session LIMIT ?4",
            since.saturating_mul(1000),
            now.saturating_mul(1000).saturating_add(999),
            |r| FuelMark::TaskSwitch {
                task: r.get_string(1),
                at: r.get_u64(0) / 1000,
            },
        )?;
        page(
            "SELECT DISTINCT moved_at_secs,session_id FROM session_limit_history
             WHERE action IN ('moved','changed_client')
               AND (moved_at_secs,session_id) > (?1,?2) AND moved_at_secs <= ?3
             ORDER BY moved_at_secs,session_id LIMIT ?4",
            since,
            now,
            |r| FuelMark::Switch {
                wrapper: r.get_string(1),
                at: r.get_u64(0),
            },
        )?;
        page(
            "SELECT opened,id,session,mission FROM notifications
             WHERE kind='needs_you' AND urgency<>'passive'
               AND (session IS NOT NULL OR mission IS NOT NULL)
               AND (opened,id) > (?1,?2) AND opened <= ?3
             ORDER BY opened,id LIMIT ?4",
            since.saturating_mul(1000),
            now.saturating_mul(1000).saturating_add(999),
            |r| FuelMark::Request {
                task: r.get_opt_string(2),
                mission: r.get_opt_string(3),
                at: r.get_u64(0) / 1000,
            },
        )
    }

    /// Every mission, the oldest first, and since when this computer counts what they use.
    pub fn counted_missions(&self, now: Secs) -> Result<(Vec<Counted>, Secs), String> {
        const SINCE_SQL: &str =
            "SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key='used_since'";
        const MISSIONS_SQL: &str =
            "SELECT m.id,m.folder,m.created,m.revision,m.status='archived' AND m.busy=0,
                    s.revision IS m.revision,c.folder,c.repository,c.code
             FROM missions m LEFT JOIN used_settled s ON s.mission_id=m.id
             LEFT JOIN mission_codes c ON c.mission_id=m.id ORDER BY m.created,m.id";
        let mission = |row: &SqlRow| Counted {
            id: row.get_string(0),
            folder: row.get_string(1),
            created: row.get_u64(2),
            revision: row.get_u64(3),
            archived: row.get_i64(4) == 1,
            settled: row.get_i64(4) == 1 && row.get_i64(5) == 1,
            code: row
                .get_opt_string(6)
                .map(|folder| (folder, row.get_string(7), row.get_string(8))),
        };
        if let Some(found) = self.read(|conn| {
            conn.with_snapshot(|conn| {
                let began = conn.query_cached(SINCE_SQL, &[])?;
                let Some(first) = began.first() else {
                    return Ok(None);
                };
                let rows = conn.query_cached(MISSIONS_SQL, &[])?;
                Ok(Some((rows.iter().map(mission).collect(), first.get_u64(0))))
            })
        })? {
            return Ok(found);
        }
        self.write_tx(|conn| {
            let mut began = conn.query_cached(SINCE_SQL, &[])?;
            if began.is_empty() {
                conn.execute(
                    "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES('used_since',?1)",
                    &[now.to_string().into()],
                )?;
                began = conn.query_cached(SINCE_SQL, &[])?;
            }
            let rows = conn.query_cached(MISSIONS_SQL, &[])?;
            let since = began.first().map_or(now, |row| row.get_u64(0));
            Ok((rows.iter().map(mission).collect(), since))
        })
    }

    pub fn used_files(&self, mission: &str) -> Result<Vec<UsedFile>, String> {
        let sql = "SELECT path,since,reader FROM used_files WHERE mission_id=?1";
        let rows = self.read(|conn| conn.query_cached(sql, &[mission.into()]))?;
        let file = |row: &SqlRow| UsedFile {
            path: row.get_string(0),
            since: row.get_u64(1),
            reader: row.get_string(2),
        };
        Ok(rows.iter().map(file).collect())
    }

    /// Adds what was read. An answer that is known already adds what it has more than before.
    pub fn count_used(
        &self,
        mission: &str,
        file: Option<&UsedFile>,
        answers: &[UsedAnswer],
        now: Secs,
    ) -> Result<(), String> {
        self.write_tx(|conn| {
            crate::token_rates::add(conn, answers, now)?;
            let mut days = BTreeMap::<_, UsedDay>::new();
            for answer in answers {
                let seen = conn.query_cached(
                    "SELECT input,cache_read,cache_write,cache_write_hour,output
                     FROM used_answers WHERE id=?1",
                    &[answer.id.into()],
                )?;
                let seen = seen.first().map(|row| tokens(row, 0));
                let (old, new) = (seen.unwrap_or_default(), answer.tokens.unwrap_or_default());
                let all: Tokens = std::array::from_fn(|kind| old[kind].max(new[kind]));
                if seen == Some(all) {
                    continue;
                }
                let of = (answer.day, answer.client, answer.model.as_str());
                let day = days.entry(of).or_default();
                for (kind, sum) in day.tokens.iter_mut().enumerate() {
                    *sum += all[kind] - old[kind];
                }
                day.largest = day.largest.max(all[..4].iter().sum());
                day.unknown += u64::from(seen.is_none() && answer.tokens.is_none());
                let row = [answer.id.into(), answer.day.into()].into_iter();
                conn.execute_cached(
                    "INSERT OR REPLACE INTO used_answers
                     (id,day,input,cache_read,cache_write,cache_write_hour,output)
                     VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    &row.chain(all.map(SqlVal::from)).collect::<Vec<_>>(),
                )?;
            }
            for ((day, client, model), sum) in days {
                let of = [mission.into(), day.into(), client.into(), model.into()];
                let numbers = sum.tokens.into_iter().chain([sum.largest, sum.unknown]);
                conn.execute_cached(
                    "INSERT INTO used_days VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                     ON CONFLICT DO UPDATE SET input=input+excluded.input,
                       cache_read=cache_read+excluded.cache_read,
                       cache_write=cache_write+excluded.cache_write,
                       cache_write_hour=cache_write_hour+excluded.cache_write_hour,
                       output=output+excluded.output,
                       largest=max(largest,excluded.largest),
                       unknown=unknown+excluded.unknown",
                    &of.into_iter()
                        .chain(numbers.map(SqlVal::from))
                        .collect::<Vec<_>>(),
                )?;
            }
            if let Some(file) = file {
                let (path, reader) = (file.path.as_str(), file.reader.as_str());
                conn.execute_cached(
                    "INSERT OR REPLACE INTO used_files(mission_id,path,since,reader)
                     VALUES(?1,?2,?3,?4)",
                    &[
                        mission.into(),
                        path.into(),
                        file.since.into(),
                        reader.into(),
                    ],
                )?;
            }
            Ok(())
        })
    }

    pub fn used_days(&self, mission: &str) -> Result<Vec<UsedDay>, String> {
        let rows = self.read(|conn| {
            conn.query_cached(
                "SELECT day,client,model,input,cache_read,cache_write,cache_write_hour,output,
                        largest,unknown
                 FROM used_days WHERE mission_id=?1",
                &[mission.into()],
            )
        })?;
        let day = |row: &SqlRow| UsedDay {
            day: row.get_i64(0),
            client: row.get_string(1),
            model: row.get_string(2),
            tokens: tokens(row, 3),
            largest: row.get_u64(8),
            unknown: row.get_u64(9),
        };
        Ok(rows.iter().map(day).collect())
    }

    /// The files of an archived mission were read to the end. `revision` is the one that it had
    /// before that began.
    pub fn settle_used(&self, mission: &str, revision: u64) -> Result<(), String> {
        let sql = "INSERT OR REPLACE INTO used_settled(mission_id,revision) VALUES(?1,?2)";
        let row = [mission.into(), revision.into()];
        self.lock().conn.execute_cached(sql, &row)?;
        self.record_commit();
        Ok(())
    }

    /// Forgets the answers from before `day`. The sums stay. Whoever counts must then pass over
    /// older answers, because they would count again.
    pub fn forget_used(&self, day: i64) -> Result<(), String> {
        let sql = "DELETE FROM used_answers WHERE day<?1";
        self.lock().conn.execute(sql, &[day.into()])?;
        self.record_commit();
        Ok(())
    }

    /// Keeps the letters of a mission's repository, and for which folder they are.
    pub fn keep_mission_code(
        &self,
        mission: &str,
        folder: &str,
        repository: &str,
        code: &str,
    ) -> Result<(), String> {
        let sql = "INSERT OR REPLACE INTO mission_codes(mission_id,folder,repository,code)
                   VALUES(?1,?2,?3,?4)";
        let row = [
            mission.into(),
            folder.into(),
            repository.into(),
            code.into(),
        ];
        self.lock().conn.execute_cached(sql, &row)?;
        self.record_commit();
        Ok(())
    }
}
