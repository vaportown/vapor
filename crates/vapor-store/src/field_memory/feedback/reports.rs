// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

pub(super) fn coverage(
    db: &SqliteConn,
    project: &str,
    clock: &impl Fn() -> u64,
    check: &TextCheck,
) -> Result<Option<Coverage>, String> {
    if !valid_project(project) || !safe(project, check)? {
        return Ok(None);
    }
    if !installed(db)? {
        return Ok(Some(Coverage {
            version: 2,
            ..Default::default()
        }));
    }
    let now = clock();
    seal_expired(db, now)?;
    expire_ranks(db, now)?;
    let final_rows = db.query_cached(
        "SELECT summary FROM _field_feedback_final WHERE project=?1",
        &[project.into()],
    )?;
    if let Some(r) = final_rows.first() {
        return Ok(Some(
            r.json(0).map_err(|_| "Invalid historical Field summary")?,
        ));
    }
    Ok(Some(measure(db, project)?))
}

pub(super) fn seal_expired(db: &SqliteConn, now: u64) -> Result<(), String> {
    db.execute_cached(
        "DELETE FROM _field_feedback_final WHERE erase_at<=?1",
        &[now.into()],
    )?;
    let expired = db.query_cached(
        "SELECT project,until_sec FROM _field_feedback_policy WHERE until_sec<=?1 LIMIT 16",
        &[now.into()],
    )?;
    for row in expired {
        let project = row.get_string(0);
        let erase_at = row.get_u64(1).saturating_add(30 * DAY);
        if now < erase_at {
            let summary = measure(db, &project)?;
            db.execute_cached(
                "INSERT INTO _field_feedback_final VALUES(?1,?2,?3)",
                &[
                    project.as_str().into(),
                    erase_at.into(),
                    encode(&summary)?.into(),
                ],
            )?;
        }
        db.execute_cached(
            "DELETE FROM _field_feedback_policy WHERE project=?1",
            &[project.into()],
        )?;
    }
    Ok(())
}

fn measure(db: &SqliteConn, project: &str) -> Result<Coverage, String> {
    let mut result = Coverage {
        version: 2,
        ..Default::default()
    };
    let arg = [project.into()];
    let policy = db.query_cached(
        "SELECT mode,until_sec,capacity_excluded,observer_failed FROM _field_feedback_policy WHERE project=?1",
        &arg,
    )?;
    let Some(p) = policy.first() else {
        return Ok(result);
    };
    result.mode = Some(if p.get_string(0) == "standard" {
        Mode::Standard
    } else {
        Mode::Intensive
    });
    result.until = Some(p.get_u64(1));
    result.planned_pass_probability_per_100 = if result.mode == Some(Mode::Standard) {
        1
    } else {
        100
    };
    result.capacity_excluded = p.get_i64(2) != 0;
    result.observer_failed = p.get_i64(3) != 0;
    let passes = db.query_cached(
        "SELECT phase,response,observed_unkeyed,offered FROM _field_feedback_pass WHERE project=?1",
        &arg,
    )?;
    for pass in passes {
        result.eligible_passes += 1;
        result.unkeyed_passes += u32::from(pass.get_i64(2) != 0);
        match pass.get_string(0).as_str() {
            "incomplete" => {
                result.incomplete_passes += 1;
                result.invalidated_invitations += u32::from(pass.get_opt_string(3).is_some());
            }
            "open" => result.without_recorded_offer += 1,
            "cap_excluded" => result.cap_excluded += 1,
            "offered" => {
                result.sampled += 1;
                if pass.get_opt_string(1).is_some() {
                    let grade: Judgment =
                        pass.json(1).map_err(|_| "Invalid private Field grade")?;
                    match grade {
                        Judgment::Skip => result.declined += 1,
                        Judgment::Grade { usefulness, .. } => {
                            result.answered += 1;
                            match usefulness {
                                Usefulness::Helpful => result.helpful += 1,
                                Usefulness::Irrelevant => result.irrelevant += 1,
                                Usefulness::Misleading => result.misleading += 1,
                                Usefulness::Missing => result.missing += 1,
                                Usefulness::Unsure => result.unsure += 1,
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    result.unknown = result.sampled - result.answered + result.unsure;
    let lookups=db.query_cached("SELECT l.result_count,l.elapsed_ms FROM _field_feedback_lookup l JOIN _field_feedback_pass p ON l.pass_id=p.pass_id WHERE p.project=?1",&arg)?;
    for lookup in lookups {
        let returned = lookup.get_u64(0) as u32;
        result.eligible_lookups += 1;
        result.returned += returned;
        result.empty += u32::from(returned == 0);
        result.lookup_elapsed_ms += lookup.get_u64(1);
    }
    Ok(result)
}

impl VaporStore {
    /// Export only an intensive single-profile cohort that the published v2 sampler can reproduce.
    pub fn field_feedback_cohort(
        &self,
        host: &str,
        project: &str,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<Cohort>, String> {
        self.field_transaction(host, None, |db| export(db, project, &clock, check))
    }
}

fn export(
    db: &SqliteConn,
    project: &str,
    clock: &impl Fn() -> u64,
    check: &TextCheck<'_>,
) -> Result<Option<Cohort>, String> {
    let Some(summary) = coverage(db, project, clock, check)? else {
        return Ok(None);
    };
    if summary.mode != Some(Mode::Intensive)
        || summary.incomplete_passes > 0
        || summary.capacity_excluded
        || summary.observer_failed
    {
        return Ok(None);
    }
    let key = [project.into()];
    let profiles = count(
        db,
        "SELECT COUNT(DISTINCT l.profile) FROM _field_feedback_lookup l JOIN _field_feedback_pass p USING(pass_id) WHERE p.project=?1",
        &key,
    )?;
    if profiles > 1 {
        return Ok(None);
    }
    let policy = db.query_cached(
        "SELECT seed FROM _field_feedback_policy WHERE project=?1",
        &key,
    )?;
    let Some(policy) = policy.first() else {
        return Ok(None);
    };
    let mut result = Cohort {
        version: 2,
        seed: crate::hex_encode(&sample_seed(&policy.get_blob(0))),
        sample_size: summary.eligible_passes as usize,
        receipts: Vec::new(),
        feedback: Vec::new(),
        declined_ids: Vec::new(),
    };
    let rows=db.query_cached("SELECT l.id,p.pass_id,l.result_count,l.elapsed_ms,p.response,p.offered FROM _field_feedback_lookup l JOIN _field_feedback_pass p USING(pass_id) WHERE p.project=?1 ORDER BY l.id LIMIT 4097",&key)?;
    for row in rows {
        let id = row.get_string(0);
        if row.get_opt_string(5).as_deref() == Some(&id) && row.get_opt_string(4).is_some() {
            let answer: Judgment = row.json(4).map_err(|_| "Invalid private Field grade")?;
            match answer {
                Judgment::Skip => result.declined_ids.push(id.clone()),
                Judgment::Grade {
                    usefulness,
                    rank,
                    evidence,
                } => result.feedback.push(Graded {
                    id: id.clone(),
                    usefulness,
                    rank,
                    evidence,
                }),
            }
        }
        result.receipts.push(Receipt {
            id,
            pass_id: row.get_string(1),
            result_count: row.get_u64(2) as u32,
            latency_ms: row.get_u64(3),
            cited: None,
            task_outcome: None,
        });
    }
    if !result.valid()
        || !safe(&encode(&result)?, check)?
        || summary.until.is_none_or(|until| clock() >= until)
    {
        return Ok(None);
    }
    Ok(Some(result))
}
