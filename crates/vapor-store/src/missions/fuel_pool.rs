// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Changing shares updates every affected allowance at the same instant.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn load(db: &SqliteConn, host: &str, id: &str) -> Result<Option<MissionFuelPool>, String> {
    db.query(
        "SELECT data FROM mission_fuel_pools WHERE host=?1 AND id=?2",
        &[host.into(), id.into()],
    )?
    .first()
    .map(|row| decode(&row.get_string(0)))
    .transpose()
}

// Largest-remainder apportionment spends exactly the daily budget. Equal
// remainders have a stable ID tie-breaker across processes and restarts.
fn shares(budget: i64, weights: &BTreeMap<String, u32>) -> Result<BTreeMap<String, i64>, String> {
    if budget < 0 || weights.len() > 128 || weights.values().any(|&w| w == 0) {
        return Err("Choose a nonnegative daily budget and up to 128 positive weights".into());
    }
    let denominator: i128 = weights.values().map(|&w| i128::from(w)).sum();
    let mut amounts = BTreeMap::new();
    let mut left = budget;
    let mut fractions = Vec::new();
    for (id, weight) in weights {
        validate_mission_id(id)?;
        let numerator = i128::from(budget) * i128::from(*weight);
        let daily = (numerator / denominator) as i64;
        amounts.insert(id.clone(), daily);
        left -= daily;
        fractions.push((std::cmp::Reverse(numerator % denominator), id));
    }
    fractions.sort();
    for (_, id) in fractions.into_iter().take(left as usize) {
        if let Some(daily) = amounts.get_mut(id) {
            *daily += 1;
        }
    }
    Ok(amounts)
}

impl VaporStore {
    pub fn mission_fuel_pool(
        &self,
        host: &str,
        id: &str,
    ) -> Result<Option<MissionFuelPool>, String> {
        validate_mission_id(id)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        load(&guard.conn, host, id)
    }

    pub fn mission_set_fuel_pool(
        &self,
        host: &str,
        cmd: &MissionPoolCommand,
        now: u64,
    ) -> Result<MissionFuelPool, String> {
        validate_time(now)?;
        validate_mission_id(&cmd.pool_id)?;
        validate_id(&cmd.request_id)?;
        let rates = shares(cmd.daily_microfuel, &cmd.weights)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if host != cmd.host || guard.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Err("Fuel pool targets another host".into());
        }
        guard.conn.with_tx(|db| {
            let payload = encode(cmd)?;
            let previous = db.query("SELECT command,response FROM mission_pool_commands WHERE host=?1 AND request=?2",
                &[host.into(),cmd.request_id.as_str().into()])?;
            if let Some(row) = previous.first() {
                if row.get_string(0) != payload {return Err("Fuel pool request ID was already used".into());}
                return decode(&row.get_string(1));
            }
            let saved = load(db,host,&cmd.pool_id)?;
            if saved.as_ref().map_or(0,|p|p.revision) != cmd.expected_revision {
                return Err("Fuel pool changed. Read its current revision.".into());
            }
            let mut members:BTreeSet<&String> = rates.keys().collect();
            if let Some(old) = &saved { members.extend(old.weights.keys()); }
            for id in members {
                let mut ledger = require(db,host,id,now)?;
                let mission = &mut ledger.mission;
                let rate = rates.get(id);
                if rate.is_some() && (mission.status == MissionStatus::Ended || mission.funding_pool.as_ref().is_some_and(|p| p != &cmd.pool_id)) {
                    return Err("Choose active or paused Missions outside other fuel pools".into());
                }
                let pool = rate.map(|_|cmd.pool_id.clone());
                let daily = rate.copied().unwrap_or(0);
                if mission.funding_pool != pool || mission.brief.daily_microfuel != daily {
                    mission.funding_pool = pool;
                    mission.brief.daily_microfuel = daily;
                    mission.revision += 1;
                    settlement::policy(db,&ledger)?;
                    ledger.save(db)?;
                }
            }
            let pool = MissionFuelPool {id:cmd.pool_id.clone(),host:host.into(), revision:cmd.expected_revision.checked_add(1).ok_or("Fuel pool revision overflow")?,
                daily_microfuel:cmd.daily_microfuel,weights:cmd.weights.clone()};
            let result = encode(&pool)?;
            db.execute("INSERT INTO mission_fuel_pools(host,id,data) VALUES(?1,?2,?3) ON CONFLICT(host,id) DO UPDATE SET data=excluded.data",
                &[host.into(),pool.id.as_str().into(),result.as_str().into()])?;
            db.execute("INSERT INTO mission_pool_commands(host,request,command,response) VALUES(?1,?2,?3,?4)",
                &[host.into(),cmd.request_id.as_str().into(),payload.into(),result.into()])?;
            Ok(pool)
        })
    }
}

impl VaporStore {
    /// Serialize background use of one verified subscription. A later pass
    /// requires an observation taken after the preceding wrapper finished.
    pub fn mission_hold_capacity(
        &self,
        host: &str,
        run: &str,
        account: &str,
        observed: u64,
    ) -> Result<bool, String> {
        validate_time(observed)?;
        validate_id(account)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Ok(false);
        }
        guard.conn.with_tx(|db| {
            let active = db.query("SELECT 1 FROM mission_runs WHERE host=?1 AND id=?2 AND settled=0 AND checkpoint IS NULL",&[host.into(),run.into()])?;
            if active.is_empty() {return Ok(false);}
            let previous=db.query("SELECT run_id,finished_at FROM mission_capacity_holds WHERE host=?1 AND account=?2",&[host.into(),account.into()])?;
            if let Some(old)=previous.first() {
                if old.get_string(0)==run {return Ok(true);}
                if old.0.get(1).and_then(SqlVal::as_i64).is_none_or(|end| i128::from(observed)<=i128::from(end)) {return Ok(false);}
            }
            db.execute("INSERT INTO mission_capacity_holds(host,account,run_id,finished_at) VALUES(?1,?2,?3,NULL)
                ON CONFLICT(host,account) DO UPDATE SET run_id=excluded.run_id,finished_at=NULL",&[host.into(),account.into(),run.into()])?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partition_conserves_integer_microfuel_and_ties_are_stable() {
        let weights = BTreeMap::from([("a".into(), 1), ("b".into(), 2), ("c".into(), 1)]);
        for budget in [0, 1, 2, 3, 5, 100, 9999, i64::MAX] {
            let rates = shares(budget, &weights).unwrap();
            assert_eq!(
                rates.values().map(|v| i128::from(*v)).sum::<i128>(),
                i128::from(budget)
            );
        }
        assert_eq!(
            shares(2, &weights).unwrap(),
            BTreeMap::from([("a".into(), 1), ("b".into(), 1), ("c".into(), 0)])
        );
        assert!(shares(1, &BTreeMap::from([("a".into(), 0)])).is_err());
    }
}
