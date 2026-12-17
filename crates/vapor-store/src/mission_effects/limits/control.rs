// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{BUILT_IN, Review, SqliteConn, Value, definition_hash, json, lookup};
use crate::definitions::{NewDefinitionVersion, append_in_tx};

pub(super) fn limits(hourly: Option<u64>) -> Value {
    let mut settings = json!({"max_parallel":1});
    if let Some(hourly) = hourly {
        settings["starts_per_hour"] = json!(hourly);
    }
    settings
}

// These two shapes have only fixed ASCII keys in canonical order and
// bounded integers. No submitted JSON reaches the definition store.
fn document(hourly: Option<u64>) -> Vec<u8> {
    json!({"settings":{"limits":limits(hourly)},"vapor":"definition/1","vocabulary":1})
        .to_string()
        .into_bytes()
}

/// An unedited Mission inherits its launch policy. A reviewed definition pins
/// both limits, even if an earlier dispatch supplied a wider policy.
pub(in crate::mission_effects) struct Ceiling {
    pub(super) hourly: Option<u64>,
}

impl Ceiling {
    pub(in crate::mission_effects) fn starts_per_hour(&self, inherited: u64) -> u64 {
        self.hourly.map_or(inherited, |n| inherited.min(n))
    }

    pub(in crate::mission_effects) fn max_parallel(&self, inherited: u64) -> u64 {
        self.hourly.map_or(inherited, |_| inherited.min(1))
    }
}

/// Fetch the exact person-owned ceiling, even if the edit switch is off.
/// A missing or changed pin never falls back to a wider inherited setting.
pub(in crate::mission_effects) fn ceiling(
    conn: &SqliteConn,
    mission: &str,
    hash: &str,
    version: u64,
) -> Result<Option<Ceiling>, String> {
    let owner = format!("mission/{mission}");
    if hash == BUILT_IN {
        let absent = conn
            .query_cached(
                "SELECT 1 FROM definition_heads WHERE owner=?1",
                &[owner.as_str().into()],
            )?
            .is_empty();
        return Ok((version == 1 && absent).then_some(Ceiling { hourly: None }));
    }
    if version < 2 || !hash.starts_with("sha256:") {
        return Ok(None);
    }
    let rows = conn.query_cached(
        "SELECT v.decision,d.body,v.diff,v.parent_hash,a.origin_host FROM definition_heads h
         JOIN definition_versions v ON v.owner=h.owner AND v.revision=h.revision AND v.hash=h.hash
         JOIN definitions d ON d.hash=h.hash JOIN mission_actors a ON a.id=?4
         WHERE h.owner=?1 AND h.hash=?2 AND h.revision=?3
           AND v.author='person' AND v.author_session IS NULL AND v.cause='proposal'
           AND d.kind='definition' AND length(d.body) BETWEEN 1 AND 256 AND length(d.body)=d.bytes
           AND length(v.diff)<=1024 AND a.kept=1 AND a.parent='root' AND a.v1_ledger IS NULL",
        &[
            owner.as_str().into(),
            hash.into(),
            version.into(),
            mission.into(),
        ],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let Some((review, status)) = lookup(conn, mission, row.text(0))? else {
        return Ok(None);
    };
    let bytes = document(Some(review.starts_per_hour));
    // Compare the canonical patch bytes, including the test against the parent.
    let patch = review.patch().to_string();
    if status != "applied"
        || review.host_id != row.text(4)
        || review.definition_revision.checked_add(1) != Some(version)
        || review.starts_per_hour == 0
        || review.starts_per_hour >= review.effective_before
        || review.effective_before > 60
        || patch != row.text(2)
        || definition_hash(&document(review.previous_limit)) != row.text(3)
        || row.get_blob(1) != bytes
        || definition_hash(&bytes) != hash
    {
        return Ok(None);
    }
    Ok(Some(Ceiling {
        hourly: Some(review.starts_per_hour),
    }))
}

pub(super) fn commit(conn: &SqliteConn, id: &str, review: &Review, at: u64) -> Result<(), String> {
    let mission = review.mission.as_str();
    let owner = format!("mission/{mission}");
    let key = format!("limit/{id}");
    let patch = review.patch();
    let body = json!({"proposal_id":id,"program_patch":patch,
        "person_locked":["/settings/limits/starts_per_hour"]});
    // Like keeping a live session, this control is queued and completed
    // under one writer lock. A worker that read the preceding actor
    // revision must retry. No agent task, budget debit or effect is emitted.
    conn.execute_cached(
        "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
         VALUES(?1,'control',?2,'program_patch','command','person',?3,?4,?5,?5)",
        &[
            mission.into(),
            key.as_str().into(),
            owner.as_str().into(),
            body.to_string().into(),
            at.into(),
        ],
    )?;
    if review.definition_hash == BUILT_IN {
        append_in_tx(
            conn,
            &NewDefinitionVersion {
                owner: &owner,
                expected_revision: None,
                body: &document(None),
                author: "kernel",
                author_session: None,
                cause: "default",
                reason: "Built-in Mission limits",
                diff: None,
                decision: None,
                created: at,
            },
        )?
        .ok_or("existing Mission definition")?;
    }
    let head = append_in_tx(
        conn,
        &NewDefinitionVersion {
            owner: &owner,
            expected_revision: Some(review.definition_revision),
            body: &document(Some(review.starts_per_hour)),
            author: "person",
            author_session: None,
            cause: "proposal",
            reason: "Confirmed hourly session limit",
            diff: Some(&patch.to_string()),
            decision: Some(id),
            created: at,
        },
    )?
    .ok_or("stale Mission definition")?;
    if conn.execute_cached(
        "UPDATE mission_actors SET revision=revision+1,step=step+1,updated=max(updated,?2),
             definition_hash=?3,definition_owner_rev=?4 WHERE id=?1 AND revision=?5 AND claim=?6
             AND origin_host=?7 AND definition_hash=?8 AND definition_owner_rev=?9
             AND status IN ('active','paused') AND kept=1 AND parent='root'
             AND v1_ledger IS NULL AND claim_state='held'",
        &[
            mission.into(),
            at.into(),
            head.hash.into(),
            head.revision.into(),
            review.revision.into(),
            review.claim.into(),
            review.host_id.as_str().into(),
            review.definition_hash.as_str().into(),
            review.definition_revision.into(),
        ],
    )? != 1
    {
        return Err("stale Mission control".into());
    }
    let recorded = conn.execute_cached(
        "INSERT INTO mission_steps(mission,claim,step,entry,entry_kind,entry_key,definition,
             revision_before,revision_after,handler,outcome,took_us,tx_us,at)
         SELECT a.id,a.claim,a.step,b.seq,b.kind,b.key,?3,a.revision-1,a.revision,
             'kernel','committed',0,0,?4 FROM mission_actors a JOIN mission_mailbox b ON b.mission=a.id
         WHERE a.id=?1 AND b.key=?2 AND b.lane='control' AND b.state='pending' AND b.issuer='person'",
        &[
            mission.into(),
            key.as_str().into(),
            review.definition_hash.as_str().into(),
            at.into(),
        ],
    )?;
    if recorded != 1 {
        return Err("missing Mission control".into());
    }
    let finished = conn.execute_cached(
        "UPDATE mission_mailbox SET state='done', step=(SELECT step FROM mission_actors WHERE id=?1)
         WHERE mission=?1 AND key=?2 AND state='pending'",
        &[mission.into(), key.as_str().into()],
    )?;
    if finished != 1 {
        return Err("missing Mission command receipt".into());
    }
    Ok(())
}
