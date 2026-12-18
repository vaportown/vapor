// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person's one-turn grant and the host's non-repeatable subscription call.
//! Effect receipts contain no transcript, generated prose, profile, or file path.

use super::{MissionEffect, VaporStore, admission::request_digest, executor::settle};
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_proto::ProviderKind;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub session_id: String,
    pub exchange_id: String,
    pub source_revision: String,
    pub vendors: Vec<ProviderKind>,
    retain: String,
    context: String,
    pub max_microfuel: u64,
}

fn hex(s: &str, size: usize) -> bool {
    s.len() == size
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn request(args: &Value) -> Option<Request> {
    let r = Request::deserialize(args).ok()?;
    let (harness, id) = r.session_id.split_once(':')?;
    (matches!(harness, "claude" | "antigravity" | "codex")
        && hex(id, 24)
        && r.exchange_id
            .strip_prefix("e_")
            .is_some_and(|id| hex(id, 24))
        && hex(&r.source_revision, 64)
        && r.retain == "local_summaries"
        && r.context == "session_chapter_summaries"
        && (1..=100_000_000).contains(&r.max_microfuel)
        && (1..=3).contains(&r.vendors.len())
        && r.vendors
            .iter()
            .enumerate()
            .all(|(i, v)| !r.vendors[..i].contains(v)))
    .then_some(r)
}

/// Local charges at or after the subscription meter observation must still fit.
#[derive(Clone, Copy)]
pub struct CapacityQuote {
    pub observed_at: u64,
    pub charged_since: u64,
}

pub(crate) fn charged_since(
    db: &crate::sqlite_ffi::SqliteConn,
    host: &str,
    observed_at: u64,
) -> Result<u64, String> {
    let rows = db.query_cached(
        "SELECT coalesce(sum(b.amount),0) FROM mission_budget_entries b
         JOIN mission_digest_calls d ON d.mission=b.owner AND d.effect=b.effect
         WHERE d.host=?1 AND b.budget_id='turn.summarize' AND b.movement='charge' AND b.at>=?2",
        &[host.into(), observed_at.into()],
    )?;
    rows[0]
        .get_u64(0)
        .checked_add(crate::missions::edit::overhead(db, host, observed_at)?)
        .ok_or_else(|| "Helper usage exceeds capacity".into())
}

pub(super) fn identity(
    host: &str,
    grant: &Request,
    generation: u64,
    previous: u64,
) -> Result<String, String> {
    request_digest(
        "turn.summarize@1",
        &json!([
            host,
            grant.session_id,
            grant.exchange_id,
            grant.source_revision,
            generation,
            previous
        ]),
    )
}

pub enum Reserved {
    Granted,
    Refused(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Measured<'a> {
    pub microfuel: u64,
    pub basis: &'a str,
}

#[derive(serde::Serialize)]
pub struct Published {
    pub revision: u64,
    pub starts_chapter: bool,
    pub outcome: vapor_proto::missions::DigestOutcome,
    pub outstanding_questions: u8,
}

/// Claim before any confidential read. No subscription work starts at this point.
/// A crashed preflight can be re-acquired. A lost model response cannot be retried.
impl VaporStore {
    pub fn claim_digest(&self, effect: &MissionEffect, at: u64) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|db| {
            let rows=db.query_cached(
                "SELECT e.state,e.args,e.claim,a.claim,a.claim_state,a.status,EXISTS(
                    SELECT 1 FROM mission_digest_calls d WHERE d.mission=e.mission AND d.effect=e.key)
                 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission WHERE e.mission=?1 AND e.key=?2
                 AND e.command='turn.summarize@1' AND e.state IN ('planned','started') AND e.next_attempt<=?3 AND a.origin_host=?4",
                &[effect.mission.as_str().into(),effect.key.as_str().into(),at.into(),host.into()])?;
            let Some(row)=rows.first() else {return Ok(false)};
            if row.get_u64(6)!=0 {
                // A call may have reached the provider. Never infer a price or run it again.
                settle(db,&effect.mission,&effect.key,"unknown",Some("interrupted"),None,at)?;
                return Ok(false)
            }
            let args:Value=row.json(1).map_err(|_|"invalid turn grant")?;
            let reason=if row.get_u64(2)!=row.get_u64(3) || row.get_string(4)!="held" {Some("claim_lost")}
                else if row.get_string(5)!="active" {Some("paused")}
                else if request(&args).is_none() {Some("invalid")}
                else if super::executor::unknown_blocks(db,&effect.mission,&effect.key)? {Some("unknown_pending")}
                else {None};
            if let Some(reason)=reason {
                settle(db,&effect.mission,&effect.key,"failed",Some(reason),None,at)?;
                return Ok(false)
            }
            db.execute_cached("UPDATE mission_effects SET state='started',started_at=coalesce(started_at,?3),next_attempt=?4
                WHERE mission=?1 AND key=?2",&[effect.mission.as_str().into(),effect.key.as_str().into(),at.into(),at.saturating_add(180).into()])?;
            Ok(true)
        })
    }

    pub fn digest_capacity(&self, observed_at: u64) -> Result<CapacityQuote, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let host = inner.effects_host().ok_or("inactive effects")?;
        Ok(CapacityQuote {
            observed_at,
            charged_since: charged_since(&inner.conn, host, observed_at)?,
        })
    }

    /// A grant can only reserve its Mission's original allowance. A fresh meter
    /// after an interrupted call lets other Missions proceed under their own budgets.
    pub fn reserve_digest(
        &self,
        effect: &MissionEffect,
        generation: u64,
        previous: u64,
        model: &str,
        quote: CapacityQuote,
        at: u64,
    ) -> Result<Reserved, String> {
        let Some(grant) = request(&effect.args) else {
            return Ok(Reserved::Refused("invalid"));
        };
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(Reserved::Refused("claim_lost"));
        };
        let digest = request_digest("turn.summarize", &effect.args)?;
        let identity = identity(host, &grant, generation, previous)?;
        inner.conn.with_tx(|db| {
            let allowed = db.query_cached(
                "SELECT 1 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission
                 WHERE e.mission=?1 AND e.key=?2 AND e.state='started' AND e.command='turn.summarize@1'
                 AND e.claim=a.claim AND a.claim_state='held' AND a.status='active' AND a.origin_host=?3 AND e.args_digest=?4",
                &[effect.mission.as_str().into(), effect.key.as_str().into(), host.into(), digest.into()],
            )?;
            if allowed.is_empty() { return Ok(Reserved::Refused("claim_lost")); }
            if !db.query_cached("SELECT 1 FROM mission_digest_calls WHERE identity=?1", &[identity.as_str().into()])?.is_empty() {
                return Ok(Reserved::Refused("duplicate"));
            }
            let meter_at = quote.observed_at;
            if meter_at > at || at.saturating_sub(meter_at)>300 ||
                charged_since(db, host, meter_at)? != quote.charged_since ||
                !db.query_cached("SELECT 1 FROM mission_digest_calls WHERE host=?1 AND amount IS NULL
                 AND (mission=?2 OR begun>=?3) LIMIT 1",
                 &[host.into(),effect.mission.as_str().into(),meter_at.saturating_sub(120).into()])?.is_empty() {
                return Ok(Reserved::Refused("capacity"));
            }
            db.execute_cached(
                "INSERT OR IGNORE INTO mission_budgets(owner,budget_id,window_start,limit_microfuel)
                 VALUES(?1,'turn.summarize',?2,?3)",
                &[effect.mission.as_str().into(), at.into(), grant.max_microfuel.into()],
            )?;
            let rows = db.query_cached("SELECT limit_microfuel-spent-reserved-debt FROM mission_budgets
                 WHERE owner=?1 AND budget_id='turn.summarize'", &[effect.mission.as_str().into()])?;
            let remaining = rows.first().and_then(|r|r.0.first()?.as_i64()).unwrap_or(0);
            if remaining < grant.max_microfuel as i64 { return Ok(Reserved::Refused("budget")); }
            db.execute_cached("INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                 &[identity.into(), host.into(), effect.mission.as_str().into(), effect.key.as_str().into(), model.into(), at.into(), grant.max_microfuel.into()])?;
            db.execute_cached("UPDATE mission_budgets SET reserved=reserved+?2 WHERE owner=?1 AND budget_id='turn.summarize'",
                 &[effect.mission.as_str().into(), grant.max_microfuel.into()])?;
            db.execute_cached("INSERT INTO mission_budget_entries(owner,budget_id,effect,movement,amount,at)
                 VALUES(?1,'turn.summarize',?2,'reserve',?3,?4)",
                 &[effect.mission.as_str().into(), effect.key.as_str().into(), grant.max_microfuel.into(), at.into()])?;
            Ok(Reserved::Granted)
        })
    }

    /// Settle the observed expense before any possibly failing result verification or publication.
    /// A late matching receipt clears the original reservation exactly once.
    pub fn charge_digest(
        &self,
        effect: &MissionEffect,
        cost: Measured<'_>,
        at: u64,
    ) -> Result<bool, String> {
        if cost.microfuel > i64::MAX as u64 || cost.basis.is_empty() || cost.basis.len() > 128 {
            return Ok(false);
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|db| {
            let rows=db.query_cached("SELECT d.reserved,d.amount,d.basis FROM mission_digest_calls d
                JOIN mission_effects e ON e.mission=d.mission AND e.key=d.effect WHERE d.mission=?1 AND d.effect=?2
                AND d.host=?3 AND e.state IN ('started','unknown')", &[effect.mission.as_str().into(),effect.key.as_str().into(),host.into()])?;
            let Some(row)=rows.first() else { return Ok(false) };
            if let Some(prior) = row.0.get(1).and_then(|v|v.as_i64()) {
                return Ok(u64::try_from(prior).ok()==Some(cost.microfuel) && row.get_opt_string(2).as_deref()==Some(cost.basis));
            }
            db.execute_cached("UPDATE mission_digest_calls SET amount=?3,basis=?4 WHERE mission=?1 AND effect=?2",
                &[effect.mission.as_str().into(),effect.key.as_str().into(),cost.microfuel.into(),cost.basis.into()])?;
            db.execute_cached("UPDATE mission_budgets SET reserved=reserved-?2,spent=spent+?3 WHERE owner=?1 AND budget_id='turn.summarize'",
                &[effect.mission.as_str().into(),row.get_u64(0).into(),cost.microfuel.into()])?;
            db.execute_cached("INSERT INTO mission_budget_entries(owner,budget_id,effect,movement,amount,at)
                VALUES(?1,'turn.summarize',?2,'charge',?3,?4)", &[effect.mission.as_str().into(),effect.key.as_str().into(),cost.microfuel.into(),at.into()])?;
            Ok(true)
        })
    }

    pub fn finish_digest(
        &self,
        effect: &MissionEffect,
        published: Option<Published>,
        reason: Option<&'static str>,
        at: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|db| {
            let rows = db.query_cached("SELECT d.reserved,d.amount,d.model,d.basis FROM mission_effects e JOIN mission_actors a ON a.id=e.mission
                LEFT JOIN mission_digest_calls d ON d.mission=e.mission AND d.effect=e.key WHERE e.mission=?1 AND e.key=?2
                AND a.origin_host=?3 AND e.state IN ('started','unknown') AND e.command='turn.summarize@1'",
                &[effect.mission.as_str().into(),effect.key.as_str().into(),host.into()])?;
            let Some(row)=rows.first() else {return Ok(false)};
            let mut result = None;
            if row.0.first().and_then(|v|v.as_i64()).is_some() {
                let Some(amount)=row.0.get(1).and_then(|v|v.as_i64()) else {
                    return settle(db,&effect.mission,&effect.key,"unknown",Some("usage"),None,at)
                };
                let mut value=json!({"revision":published.as_ref().map(|r|r.revision),"model":row.get_string(2),
                    "microfuel":amount,"price_basis":row.get_string(3)});
                if let Some(observation)=published {
                    value["observation"]=json!({"policy":"turn.summarize@1","starts_chapter":observation.starts_chapter,
                        "outcome":observation.outcome,"outstanding_questions":observation.outstanding_questions});
                }
                result=Some(value);
            }
            settle(db,&effect.mission,&effect.key,if reason.is_some() {"failed"} else {"ok"},reason,result.as_ref(),at)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_effects::CommandWriter;
    use vapor_kernel::shapes::CommandRequest;

    #[test]
    // spec[verify helper.headroom]
    fn an_interrupted_call_reserves_fuel_and_a_late_receipt_charges_once() {
        let fixture = crate::mission_shadow::tests::Fixture::new();
        let path = fixture.path();
        let open = || {
            let db = VaporStore::open(&path, "fixture").unwrap();
            db.enable_mission_shadow("fixture").unwrap();
            db.enable_mission_effects().unwrap();
            db
        };
        let db = open();
        let person = CommandWriter::Person;
        let start =
            serde_json::from_value(json!({"request_id":"start-digest","kept":true})).unwrap();
        let mission = db.create_actor_mission(person, &start, 1).unwrap().body["mission"]
            .as_str()
            .unwrap()
            .to_owned();
        let args = json!({"session_id":format!("codex:{}","a".repeat(24)),"exchange_id":format!("e_{}","b".repeat(24)),
            "source_revision":"c".repeat(64),"context":"session_chapter_summaries","vendors":["claude"],"retain":"local_summaries","max_microfuel":500000});
        let mut req = CommandRequest {
            command: "turn.summarize@1".into(),
            request_id: "digest".into(),
            args: args.clone(),
        };
        assert_eq!(
            db.admit_mission_command(&mission, CommandWriter::Session("s"), &req, 2)
                .unwrap()
                .status,
            403
        );
        req.args["source_path"] = json!("/private/other");
        assert_eq!(
            db.admit_mission_command(&mission, person, &req, 2)
                .unwrap()
                .status,
            422
        );
        req.args = args;
        assert_eq!(
            db.admit_mission_command(&mission, person, &req, 2)
                .unwrap()
                .status,
            202
        );
        let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "fixture").unwrap();
        worker.enable_command_steps();
        while worker.step_one().unwrap() {}
        drop(worker);
        let effect = db.ready_mission_reads(2, 3).unwrap().remove(0);
        assert!(db.claim_digest(&effect, 3).unwrap());
        let reserve = |db: &VaporStore, e: &MissionEffect| {
            db.reserve_digest(
                e,
                1,
                0,
                "claude-sonnet-4-6",
                CapacityQuote {
                    observed_at: 3,
                    charged_since: 0,
                },
                4,
            )
            .unwrap()
        };
        let mut forged = effect.clone();
        forged.args["max_microfuel"] = json!(999999);
        assert!(matches!(
            reserve(&db, &forged),
            Reserved::Refused("claim_lost")
        ));
        // The capacity forecast saw zero local usage. Another Mission spent Fuel
        // before this worker tried to reserve against the same meter observation.
        {
            let inner = db.inner.lock().unwrap();
            inner.conn.execute_cached("INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved,amount,basis) VALUES('earlier','fixture','other','one','claude-sonnet-4-6',3,100,75,'fixture-price')", &[]).unwrap();
            inner.conn.execute_cached("INSERT INTO mission_budget_entries(owner,budget_id,effect,movement,amount,at) VALUES('other','turn.summarize','one','charge',75,4)", &[]).unwrap();
        }
        assert!(matches!(
            reserve(&db, &effect),
            Reserved::Refused("capacity")
        ));
        let revised = db.digest_capacity(3).unwrap();
        assert_eq!(revised.charged_since, 75);
        assert_eq!(db.digest_capacity(5).unwrap().charged_since, 0);
        assert!(matches!(
            db.reserve_digest(&effect, 1, 0, "claude-sonnet-4-6", revised, 4)
                .unwrap(),
            Reserved::Granted
        ));
        assert!(matches!(
            reserve(&db, &effect),
            Reserved::Refused("duplicate")
        ));
        drop(db);
        let db = open();
        assert!(!db.claim_digest(&effect, 190).unwrap());
        assert_eq!(
            db.mission_request(&mission, person, "digest").unwrap().body["effect"]["state"],
            "unknown"
        );
        let cost = Measured {
            microfuel: 12345,
            basis: "fixture-rate",
        };
        assert!(db.charge_digest(&effect, cost, 191).unwrap());
        assert!(db.charge_digest(&effect, cost, 192).unwrap());
        assert!(
            !db.charge_digest(
                &effect,
                Measured {
                    microfuel: 2,
                    ..cost
                },
                192
            )
            .unwrap()
        );
        assert!(
            db.finish_digest(
                &effect,
                Some(Published {
                    revision: 1,
                    starts_chapter: true,
                    outcome: vapor_proto::missions::DigestOutcome::Done,
                    outstanding_questions: 0
                }),
                None,
                193
            )
            .unwrap()
        );
        let result = &db.mission_request(&mission, person, "digest").unwrap().body["effect"];
        assert_eq!(result["state"], "ok");
        assert_eq!(
            result["result"],
            json!({"revision":1,"model":"claude-sonnet-4-6","microfuel":12345,"price_basis":"fixture-rate","observation":{"policy":"turn.summarize@1","starts_chapter":true,"outcome":"done","outstanding_questions":0}})
        );
        let inner = db.inner.lock().unwrap();
        let budget=inner.conn.query_cached("SELECT spent,reserved FROM mission_budgets WHERE owner=?1 AND budget_id='turn.summarize'",&[mission.into()]).unwrap();
        assert_eq!((budget[0].get_u64(0), budget[0].get_u64(1)), (12345, 0));
    }
}

#[test]
// spec[verify summary.turn.automatic]
fn opt_in_only_observes_new_local_events_and_revocation_survives_restart() {
    let fixture = crate::mission_shadow::tests::Fixture::new();
    let path = fixture.path();
    let open = || VaporStore::open(&path, "fixture").unwrap();
    let db = open();
    let event = |db: &VaporStore, trust: &str, host: &str, record: &str| {
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute_cached(
                "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
             VALUES('test','session.updated','state',1,1,?1,?2,?3,'{}')",
                &[
                    host.into(),
                    format!("session/{record}").into(),
                    trust.into(),
                ],
            )
            .unwrap();
    };
    event(&db, "internal", "fixture", "old");
    assert!(!db.auto_summary_status("fixture", 100).unwrap().enabled);
    assert!(db.next_summary("fixture", 100).unwrap().is_none());
    assert!(db.set_auto_summary("fixture", "all", 0, 1, 100).is_err());
    db.set_auto_summary("fixture", "claude", 20, 2, 100)
        .unwrap();
    event(&db, "internal", "other", "imported");
    event(&db, "session", "fixture", "external");
    event(&db, "internal", "fixture", "new");
    let job = db.next_summary("fixture", 101).unwrap().unwrap();
    assert_eq!(job.record, "new");
    assert_eq!(job.policy.per_turn_microfuel, 2_000_000);
    assert!(!db.mission_effects_enabled());
    assert!(db.next_summary("fixture", 101).unwrap().is_none());
    event(&db, "internal", "fixture", "new");
    db.finish_summary(&job, super::automatic::Progress::Done, 102)
        .unwrap();
    assert!(db.next_summary("fixture", 103).unwrap().is_some());
    db.set_auto_summary("fixture", "off", 0, 0, 104).unwrap();
    drop(db);
    let db = open();
    assert!(db.next_summary("fixture", 999).unwrap().is_none());
    assert!(!db.auto_summary_status("fixture", 999).unwrap().enabled);
}
