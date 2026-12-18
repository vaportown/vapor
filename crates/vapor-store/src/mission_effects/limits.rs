// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One explicitly enabled person control. The person chooses an hourly
//! ceiling. Neither a program nor a helper can supply executable content.

use super::{AdmissionAnswer, CommandWriter, LaunchDefinition, SqliteConn, VaporStore};
use crate::definitions::definition_hash;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vapor_kernel::ids::MissionId;

mod control;
#[cfg(test)]
mod tests;

pub const FEATURE: &str = "local-mission-limit-preview-v1";
const BUILT_IN: &str = "core/default.1";

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Preview {
        host_id: String,
        expected_revision: u64,
        starts_per_hour: u64,
    },
    Accept {
        host_id: String,
        proposal_id: String,
    },
    Discard {
        host_id: String,
        proposal_id: String,
    },
    Status {
        host_id: String,
        proposal_id: String,
    },
}

impl Request {
    pub fn host(&self) -> &str {
        match self {
            Self::Preview { host_id, .. }
            | Self::Accept { host_id, .. }
            | Self::Discard { host_id, .. }
            | Self::Status { host_id, .. } => host_id,
        }
    }
}

// Include the exact actor, owner, claim and both definition heads in the
// reviewed value. A same-body save at a different revision also invalidates it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    host_id: String,
    mission: String,
    revision: u64,
    claim: u64,
    project: Option<String>,
    global_hash: Option<String>,
    global_revision: Option<u64>,
    definition_hash: String,
    definition_revision: u64,
    previous_limit: Option<u64>,
    effective_before: u64,
    starts_per_hour: u64,
}

impl Review {
    fn patch(&self) -> Value {
        let path = "/settings/limits";
        json!([
            {"op":"test","path":path,"value":control::limits(self.previous_limit)},
            {"op":"replace","path":path,"value":control::limits(Some(self.starts_per_hour))}
        ])
    }

    fn id(&self, nonce: &str) -> String {
        definition_hash(
            json!([FEATURE, nonce, self, self.patch()])
                .to_string()
                .as_bytes(),
        )
    }

    fn answer(&self, id: &str, status: &str) -> AdmissionAnswer {
        AdmissionAnswer {
            status: 200,
            body: json!({
                "status": status, "proposal_id": id, "review": self, "program_patch": self.patch(),
                "summary": format!(
                    "Lower this Mission’s hourly session limit from {} to {}. Keep one slot. \
                     A stricter project limit takes precedence. This control cannot raise the limit. \
                     The default grant prevents moving children into or out of the edited Mission.",
                    self.effective_before, self.starts_per_hour
                ),
                "helper_microfuel": 0,
            }),
        }
    }
}

fn refused(reason: &str) -> AdmissionAnswer {
    AdmissionAnswer::refused(409, reason)
}

impl VaporStore {
    pub fn mission_limit_edits_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_limit_edits_enabled
    }

    pub fn enable_mission_limit_edits(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.effects_host().is_none() {
            return Err("Mission limits require local execution".into());
        }
        // One replaceable preview per Mission. Each applied decision only
        // tightens a 1..=60 setting, so its immutable history is bounded.
        inner.conn.with_tx(|conn| {
            conn.exec_batch(
                "CREATE TABLE IF NOT EXISTS mission_limit_reviews (
                mission TEXT NOT NULL, id TEXT NOT NULL, nonce TEXT NOT NULL,
                review TEXT NOT NULL, status TEXT NOT NULL, created INTEGER NOT NULL,
                PRIMARY KEY(mission,id));
             CREATE UNIQUE INDEX IF NOT EXISTS mission_limit_review_current
                ON mission_limit_reviews(mission) WHERE status!='applied';",
            )
        })?;
        inner.mission_limit_edits_enabled = true;
        Ok(())
    }

    /// Resolve inherited policy on the exact bytes read inside this transaction.
    /// The resolver is a pure settings calculation. It never reenters the store.
    pub fn mission_limit_request(
        &self,
        writer: CommandWriter<'_>,
        mission: &str,
        request: &Request,
        at: u64,
        max_bytes: usize,
        resolve: impl FnOnce(LaunchDefinition, Option<&str>) -> Option<u64>,
    ) -> Result<AdmissionAnswer, String> {
        if !matches!(writer, CommandWriter::Person) {
            return Ok(AdmissionAnswer::refused(403, "grant"));
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.mission_limit_edits_enabled {
            return Ok(AdmissionAnswer::refused(404, "unsupported"));
        }
        if mission == "root"
            || MissionId::parse(mission).is_err()
            || inner.effects_host() != Some(request.host())
        {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        }
        inner.conn.with_tx(|conn| {
            let host = request.host();
            let (revision, requested, proposal) = match request {
                Request::Preview {
                    expected_revision,
                    starts_per_hour,
                    ..
                } => (*expected_revision, *starts_per_hour, None),
                Request::Accept { proposal_id, .. }
                | Request::Discard { proposal_id, .. }
                | Request::Status { proposal_id, .. } => {
                    let Some((stored, status)) = lookup(conn, mission, proposal_id)? else {
                        return Ok(AdmissionAnswer::refused(404, "proposal"));
                    };
                    if stored.host_id != host {
                        return Ok(AdmissionAnswer::refused(404, "host"));
                    }
                    match (request, status.as_str()) {
                        (Request::Status { .. }, _)
                        | (Request::Accept { .. }, "applied")
                        | (Request::Discard { .. }, "discarded") => {
                            return Ok(stored.answer(proposal_id, &status));
                        }
                        (Request::Discard { .. }, "proposed") => {
                            update(conn, mission, proposal_id, "discarded")?;
                            return Ok(stored.answer(proposal_id, "discarded"));
                        }
                        (Request::Accept { .. }, "proposed") => {}
                        _ => return Ok(refused("closed")),
                    }
                    (
                        stored.revision,
                        stored.starts_per_hour,
                        Some((proposal_id, stored)),
                    )
                }
            };
            if !(1..=60).contains(&requested) || revision == 0 {
                return Ok(AdmissionAnswer::refused(422, "invalid"));
            }
            let Some(review) = snapshot(conn, mission, host, requested, max_bytes, resolve)? else {
                return Ok(refused("settings"));
            };
            if revision != review.revision {
                return Ok(refused("stale"));
            }
            if review.starts_per_hour >= review.effective_before {
                return Ok(refused("not_tighter"));
            }
            if let Some((id, stored)) = proposal {
                if review != stored {
                    return Ok(refused("stale"));
                }
                control::commit(conn, id, &stored, at)?;
                update(conn, mission, id, "applied")?;
                return Ok(stored.answer(id, "applied"));
            }
            preview(conn, &review, at)
        })
    }
}

fn snapshot(
    conn: &SqliteConn,
    mission: &str,
    host: &str,
    requested: u64,
    max_bytes: usize,
    resolve: impl FnOnce(LaunchDefinition, Option<&str>) -> Option<u64>,
) -> Result<Option<Review>, String> {
    let rows = conn.query_cached(
        "SELECT revision,claim,project,definition_hash,definition_owner_rev,
         (SELECT revision FROM definition_heads WHERE owner='global')
         FROM mission_actors WHERE id=?1 AND origin_host=?2 AND parent='root' AND kept=1
         AND v1_ledger IS NULL AND claim_state='held' AND status IN ('active','paused')",
        &[mission.into(), host.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let Some(limit) = ceiling(conn, mission, row.text(3), row.get_u64(4))? else {
        return Ok(None);
    };
    let project = row.get_opt_string(2);
    let global = super::launch_definition(conn, max_bytes)?;
    let global_hash = match &global {
        LaunchDefinition::Invalid => return Ok(None),
        LaunchDefinition::Missing => None,
        LaunchDefinition::Present { hash, .. } => Some(hash.clone()),
    };
    let Some(inherited) = resolve(global, project.as_deref()).filter(|n| (1..=60).contains(n))
    else {
        return Ok(None);
    };
    Ok(Some(Review {
        host_id: host.into(),
        mission: mission.into(),
        revision: row.get_u64(0),
        claim: row.get_u64(1),
        project,
        global_revision: global_hash.as_ref().map(|_| row.get_u64(5)),
        global_hash,
        definition_hash: row.get_string(3),
        definition_revision: row.get_u64(4),
        previous_limit: limit.hourly,
        effective_before: limit.starts_per_hour(inherited),
        starts_per_hour: requested,
    }))
}

fn lookup(conn: &SqliteConn, mission: &str, id: &str) -> Result<Option<(Review, String)>, String> {
    let rows = conn.query_cached(
        "SELECT review,nonce,status FROM mission_limit_reviews WHERE mission=?1 AND id=?2",
        &[mission.into(), id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let review: Review =
        serde_json::from_str(row.text(0)).map_err(|_| "invalid Mission preview")?;
    if review.mission != mission
        || review.id(row.text(1)) != id
        || serde_json::to_string(&review).map_err(|e| e.to_string())? != row.text(0)
    {
        return Err("changed Mission preview".into());
    }
    Ok(Some((review, row.get_string(2))))
}

fn preview(conn: &SqliteConn, review: &Review, at: u64) -> Result<AdmissionAnswer, String> {
    let mission = review.mission.as_str();
    let rows = conn.query_cached(
        "SELECT id FROM mission_limit_reviews WHERE mission=?1 AND status='proposed'",
        &[mission.into()],
    )?;
    if let Some(row) = rows.first()
        && let Some((existing, _)) = lookup(conn, mission, row.text(0))?
        && &existing == review
    {
        return Ok(review.answer(row.text(0), "proposed"));
    }
    let mut random = [0u8; 16];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| "could not issue Mission proposal")?;
    let nonce = crate::hex_encode(&random);
    let id = review.id(&nonce);
    conn.execute_cached(
        "INSERT INTO mission_limit_reviews(mission,id,nonce,review,status,created)
         VALUES(?1,?2,?3,?4,'proposed',?5)
         ON CONFLICT(mission) WHERE status!='applied' DO UPDATE SET
         id=excluded.id,nonce=excluded.nonce,review=excluded.review,status='proposed',created=excluded.created",
        &[
            mission.into(),
            id.as_str().into(),
            nonce.into(),
            serde_json::to_string(review).map_err(|e| e.to_string())?.into(),
            at.into(),
        ],
    )?;
    Ok(review.answer(&id, "proposed"))
}

fn update(conn: &SqliteConn, mission: &str, id: &str, status: &str) -> Result<(), String> {
    let changed = conn.execute_cached(
        "UPDATE mission_limit_reviews SET status=?3 WHERE mission=?1 AND id=?2 AND status='proposed'",
        &[mission.into(), id.into(), status.into()],
    )?;
    if changed != 1 {
        return Err("Mission preview is no longer open".into());
    }
    Ok(())
}

pub(super) use control::ceiling;
