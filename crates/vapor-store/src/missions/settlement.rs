// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A late price takes effect at the original settlement. Replay only financial
//! events and never recreate dispatch decisions. Journaling starts at an unknown
//! settlement and ends when all the Mission's outstanding prices are known.
use super::*;

#[derive(Serialize, Deserialize)]
pub(super) enum Entry {
    Reserve(i64),
    Grant(i64),
    Finish(i64),
    Policy { rate: i64, cap: i64 },
}

// The range check also permits debt when a measured pass exceeds its estimate.
fn add(balance: i64, delta: i128) -> Result<i64, String> {
    i64::try_from(i128::from(balance) + delta).map_err(|_| "Mission balance overflow".into())
}

impl Ledger {
    pub(super) fn charge(&mut self, reserved: i64, actual: Option<i64>) -> Result<(), String> {
        if let Some(actual) = actual {
            let balance = i128::from(self.mission.balance_microfuel) + i128::from(reserved)
                - i128::from(actual);
            if let Some((ceiling, remainder)) = self.refundable_balance
                && balance >= i128::from(ceiling)
            {
                self.mission.balance_microfuel = ceiling;
                self.remainder = remainder;
            } else {
                self.mission.balance_microfuel =
                    i64::try_from(balance).map_err(|_| "Mission balance overflow")?;
            }
        }
        self.refundable_balance = None;
        Ok(())
    }

    pub(super) fn grant(&mut self, amount: i64) -> Result<(), String> {
        if let Some((balance, _)) = &mut self.refundable_balance {
            *balance = add(*balance, i128::from(amount))?;
        }
        self.mission.balance_microfuel = add(self.mission.balance_microfuel, i128::from(amount))?;
        Ok(())
    }

    pub(super) fn reserve(&mut self, amount: i64) -> Result<(), String> {
        self.refundable_balance = Some((self.mission.balance_microfuel, self.remainder));
        self.mission.balance_microfuel = add(self.mission.balance_microfuel, -i128::from(amount))?;
        Ok(())
    }
}

pub(super) fn start(db: &SqliteConn, ledger: &Ledger) -> Result<(), String> {
    db.execute(
        "INSERT OR IGNORE INTO mission_fuel_anchors(mission,snapshot) VALUES(?1,?2)",
        &[ledger.mission.id.as_str().into(), encode(ledger)?.into()],
    )?;
    Ok(())
}

pub(super) fn record(
    db: &SqliteConn,
    id: &str,
    time: u64,
    entry: &Entry,
    run: Option<&str>,
) -> Result<(), String> {
    db.execute(
        "INSERT INTO mission_fuel_entries(mission,at_secs,event,run_id)
          SELECT mission,?2,?3,?4 FROM mission_fuel_anchors WHERE mission=?1",
        &[
            id.into(),
            time.into(),
            encode(entry)?.into(),
            run.map_or(SqlVal::Null, Into::into),
        ],
    )?;
    Ok(())
}

pub(super) fn policy(db: &SqliteConn, ledger: &Ledger) -> Result<(), String> {
    let brief = &ledger.mission.brief;
    record(
        db,
        &ledger.mission.id,
        ledger.accrued_at,
        &Entry::Policy {
            rate: brief.daily_microfuel,
            cap: brief.capacity_microfuel,
        },
        None,
    )
}

pub(super) fn stop_hold(db: &SqliteConn, id: &str, reserved: i64) -> Result<Option<i64>, String> {
    Ok(db
        .query(
            "SELECT observed FROM mission_fuel_stops WHERE run_id=?1",
            &[id.into()],
        )?
        .pop()
        .map(|row| row.get_i64(0).max(reserved)))
}

pub(super) fn replay(db: &SqliteConn, ledger: &mut Ledger, run: &str) -> Result<bool, String> {
    let id = ledger.mission.id.as_str();
    let Some(row) = db
        .query(
            "SELECT snapshot FROM mission_fuel_anchors WHERE mission=?1 AND EXISTS(SELECT 1 FROM mission_fuel_entries WHERE run_id=?2)",
            &[id.into(),run.into()],
        )?
        .pop()
    else {
        return Ok(false);
    };
    let mut replay: Ledger = decode(&row.get_string(0))?;
    let mut last = 0i64;
    let mut first_unknown = None;
    loop {
        let page = db.query(
            "SELECT e.seq,e.at_secs,e.event,r.actual,s.observed FROM mission_fuel_entries e
               LEFT JOIN mission_runs r ON r.id=e.run_id
               LEFT JOIN mission_fuel_stops s ON s.run_id=e.run_id
               WHERE e.mission=?1 AND e.seq>?2 ORDER BY e.seq LIMIT 128",
            &[id.into(), last.into()],
        )?;
        if page.is_empty() {
            break;
        }
        for row in page {
            last = row.get_i64(0);
            replay.accrue(row.get_u64(1));
            match decode(&row.get_string(2))? {
                Entry::Grant(n) => replay.grant(n)?,
                Entry::Reserve(n) => replay.reserve(n)?,
                Entry::Policy { rate, cap } => {
                    replay.mission.brief.daily_microfuel = rate;
                    replay.mission.brief.capacity_microfuel = cap;
                }
                Entry::Finish(reserved) => {
                    let actual = row.0.get(3).and_then(SqlVal::as_i64);
                    if actual.is_none() && first_unknown.is_none() {
                        first_unknown = Some((last, encode(&replay)?));
                    }
                    // A different pass can still be awaiting its final price.
                    let hold = row
                        .0
                        .get(4)
                        .and_then(SqlVal::as_i64)
                        .map(|n| n.max(reserved));
                    replay.charge(reserved, actual.or(hold))?;
                }
            }
        }
    }
    replay.accrue(ledger.accrued_at);
    ledger.mission.balance_microfuel = replay.mission.balance_microfuel;
    ledger.remainder = replay.remainder;
    ledger.refundable_balance = replay.refundable_balance;
    if let Some((seq, snapshot)) = first_unknown {
        db.execute(
            "UPDATE mission_fuel_anchors SET snapshot=?2 WHERE mission=?1",
            &[id.into(), snapshot.into()],
        )?;
        db.execute(
            "DELETE FROM mission_fuel_entries WHERE mission=?1 AND seq<?2",
            &[id.into(), seq.into()],
        )?;
    } else {
        db.execute(
            "DELETE FROM mission_fuel_anchors WHERE mission=?1",
            &[id.into()],
        )?;
        db.execute(
            "DELETE FROM mission_fuel_entries WHERE mission=?1",
            &[id.into()],
        )?;
    }
    Ok(true)
}
