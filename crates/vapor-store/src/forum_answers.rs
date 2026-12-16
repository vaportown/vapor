// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A question selects a single authored answer and the decision made from it.

use crate::{SqliteConn, VaporStore, forum_events, forum_mutation, hex_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use vapor_proto::{ForumQuestion, HlcStamp, SyncChange};

pub(crate) const ANSWER_FIELDS: &[&str] = &[
    "answer_revision_id",
    "answer",
    "answered_by",
    "promoted_decision_id",
    "updated_at_secs",
    "answer_selection",
];

const MAX_SEEN: usize = 64;
const CHANGED: &str = "The answers changed. Review the revisions and choose again.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumAnswerRevision {
    pub id: String,
    pub project: String,
    pub question_id: String,
    pub answer_hlc: HlcStamp,
    pub answer: String,
    pub answered_by: String,
    pub promoted_decision_id: Option<String>,
    pub updated_at_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumAnswerState {
    pub selected_id: Option<String>,
    pub version: String,
    pub unresolved: bool,
    pub revisions: Vec<ForumAnswerRevision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedAnswer {
    pub project: String,
    pub question_id: String,
}

#[derive(Serialize, Deserialize)]
struct Selection {
    from: Option<String>,
    from_hlc: HlcStamp,
    seen: Vec<String>,
    answer_hlc: HlcStamp,
}

fn digest(data: &impl Serialize) -> Result<String, String> {
    let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    Ok(hex_encode(&Sha256::digest(bytes)))
}

impl ForumAnswerRevision {
    fn content_id(&self) -> Result<String, String> {
        // Sort the keys independently of serde_json's map feature flags.
        digest(&BTreeMap::from([
            ("answer", json!(self.answer)),
            ("answer_hlc", json!(self.answer_hlc)),
            ("answered_by", json!(self.answered_by)),
            ("project", json!(self.project)),
            ("promoted_decision_id", json!(self.promoted_decision_id)),
            ("question_id", json!(self.question_id)),
            ("updated_at_secs", json!(self.updated_at_secs)),
        ]))
    }

    fn from_question(env: &Value, stamp: &HlcStamp) -> Result<Option<Self>, String> {
        let (Some(answer), Some(author)) = (env["answer"].as_str(), env["answered_by"].as_str())
        else {
            return Ok(None);
        };
        let selection: Option<Selection> =
            serde_json::from_value(env["answer_selection"].clone()).unwrap_or(None);
        let mut revision = Self {
            id: String::new(),
            project: env["project"]
                .as_str()
                .ok_or("invalid answer project")?
                .into(),
            question_id: env["id"].as_str().ok_or("invalid answer question")?.into(),
            answer_hlc: selection.map_or_else(|| stamp.clone(), |s| s.answer_hlc),
            answer: answer.into(),
            answered_by: author.into(),
            promoted_decision_id: env["promoted_decision_id"].as_str().map(str::to_owned),
            updated_at_secs: env["updated_at_secs"]
                .as_u64()
                .ok_or("invalid answer time")?,
        };
        revision.id = revision.content_id()?;
        Ok(Some(revision))
    }

    fn remember(&self, conn: &SqliteConn) -> Result<(), String> {
        conn.execute_cached(
            "INSERT OR IGNORE INTO plugin_forum__answer_revisions(id, project, question_id, answer_hlc, envelope_json)
             VALUES(?1,?2,?3,?4,?5)",
            &[self.id.as_str().into(),self.project.as_str().into(),self.question_id.as_str().into(),
              self.answer_hlc.as_str().into(),serde_json::to_string(self).map_err(|e| e.to_string())?.into()],
        )?;
        Ok(())
    }
}

pub(super) fn publish(
    conn: &SqliteConn,
    env: &mut Value,
    stamp: &HlcStamp,
) -> Result<String, String> {
    let revision =
        ForumAnswerRevision::from_question(env, stamp)?.ok_or("missing answer or author")?;
    revision.remember(conn)?;
    let raw = serde_json::to_string(&revision).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,changed_cols_json,envelope_json)
         VALUES('plugin:forum','answer_revisions',?1,'upsert',?2,
                (SELECT json_group_array(key) FROM json_each(?3)),?3)",
        &[
            revision.id.as_str().into(),
            stamp.as_str().into(),
            raw.into(),
        ],
    )?;
    env["answer_revision_id"] = json!(revision.id);
    env["promoted_decision_id"] = json!(revision.promoted_decision_id);
    env["answer_selection"] = Value::Null;
    Ok(revision.id)
}

/// Keep an invalid or future representation parked in the extension store.
/// It cannot stand in for the immutable content addressed by the key.
pub(super) fn ingest(conn: &SqliteConn, pk: &str, envelope: &Value) -> Result<bool, String> {
    let Ok(revision) = serde_json::from_value::<ForumAnswerRevision>(envelope.clone()) else {
        return Ok(false);
    };
    if revision.id != pk
        || revision.answer_hlc.parse_parts().is_none()
        || revision.content_id()? != pk
    {
        return Ok(false);
    }
    revision.remember(conn)?;
    Ok(true)
}

/// An older build saves unfamiliar tables and advances its cursor. Adopt the
/// verified rows in short transactions without changing their parked copies.
// spec[impl forum.migrate.parked]
pub(super) fn replay_parked(conn: &SqliteConn) -> Result<(), String> {
    loop {
        let rows = conn.query(
            "SELECT pk,server_seq,envelope_json FROM _vapor_sync_envelopes
             WHERE namespace='plugin:forum' AND table_name='answer_revisions' AND op='upsert'
             AND server_seq>coalesce((SELECT CAST(value AS INTEGER) FROM _vapor_meta
                                       WHERE key='legacy_answer_revision_seq'),0)
             ORDER BY server_seq LIMIT 64",
            &[],
        )?;
        let Some(last) = rows.last() else { break };
        conn.with_tx(|conn| {
            for row in &rows {
                if let Ok(env) = row.json(2) {
                    ingest(conn, &row.get_string(0), &env)?;
                }
            }
            conn.execute("INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('legacy_answer_revision_seq',?1)",
                &[last.get_i64(1).to_string().into()])?;
            Ok(())
        })?;
    }
    Ok(())
}

fn answer_stamp(change: &SyncChange) -> &HlcStamp {
    change.col_hlcs.get("answer").unwrap_or(&change.hlc)
}

fn tie(env: &Value) -> String {
    Value::Array(ANSWER_FIELDS.iter().map(|k| env[*k].clone()).collect()).to_string()
}

fn remember_projection(conn: &SqliteConn, env: &Value, stamp: &HlcStamp) -> Result<(), String> {
    if let Some(revision) = ForumAnswerRevision::from_question(env, stamp)?
        && env["answer_revision_id"]
            .as_str()
            .is_none_or(|id| id == revision.id)
    {
        revision.remember(conn)?;
    }
    Ok(())
}

/// A conditional selection must name the relay register. A local projection
/// can be newer than a pull, and a committed edit can remain in the outbox
/// after a lost receipt. Order the observations by relay sequence, not HLC.
fn observe(
    conn: &SqliteConn,
    id: &str,
    seq: i64,
    stamp: &str,
    revision: Option<&str>,
    pulled: bool,
) -> Result<(), String> {
    conn.execute_cached(
        "INSERT INTO _vapor_forum_answer_base(question_id,server_seq,stamp,revision)
         VALUES(?1,?2,?3,?4)
         ON CONFLICT(question_id) DO UPDATE SET
             server_seq=excluded.server_seq,stamp=excluded.stamp,revision=excluded.revision
         WHERE excluded.server_seq>server_seq OR (?5 AND excluded.server_seq=server_seq)",
        &[
            id.into(),
            seq.into(),
            stamp.into(),
            revision.map(str::to_owned).into(),
            i64::from(pulled).into(),
        ],
    )?;
    Ok(())
}

/// Only a per-edit success identifies a committed choice. A later pull of
/// the same sequence supplies the stored field clock even for a legacy edit.
pub(super) fn confirmed(
    conn: &SqliteConn,
    op: &vapor_proto::SyncOp,
    seq: i64,
) -> Result<(), String> {
    if op.namespace == "plugin:forum" && op.table == "questions" && op.op == "upsert" {
        let stamp = op.envelope["_col_hlcs"]["answer"]
            .as_str()
            .unwrap_or(op.hlc.as_str());
        observe(
            conn,
            &op.pk,
            seq,
            stamp,
            op.envelope["answer_revision_id"].as_str(),
            false,
        )?;
    }
    Ok(())
}

/// Merge the selected answer as one register. A client that predates answer
/// revisions omits a missing promotion. Its winning answer clears the old link.
// spec[impl forum.migrate.older-devices]
pub(super) fn merge(conn: &SqliteConn, change: &mut SyncChange) -> Result<bool, String> {
    observe(
        conn,
        &change.pk,
        change.server_seq,
        answer_stamp(change).as_str(),
        change.envelope["answer_revision_id"].as_str(),
        true,
    )?;
    let local = conn.query_cached(
        "SELECT q.envelope_json,coalesce(f.stamp,q.hlc),q.hlc FROM plugin_forum__questions q
         LEFT JOIN _vapor_forum_fields f ON f.table_name='questions' AND f.pk=q.id AND f.field='answer'
         WHERE q.id=?1 AND q.answer IS NOT NULL", &[change.pk.as_str().into()],
    )?;
    let offered = change.envelope["answer"].is_string();
    if !offered && local.is_empty() {
        return Ok(false);
    }
    let mut stamp = answer_stamp(change).clone();
    if offered {
        for key in [
            "promoted_decision_id",
            "answer_revision_id",
            "answer_selection",
        ] {
            if change.col_hlcs.get(key).is_some_and(|s| *s != stamp) {
                change.envelope[key] = Value::Null;
            }
        }
        if !change.envelope["answer_selection"].is_null() {
            let valid =
                serde_json::from_value::<Selection>(change.envelope["answer_selection"].clone())
                    .is_ok_and(|s| {
                        s.seen.len() <= MAX_SEEN
                            && s.seen.windows(2).all(|pair| pair[0] < pair[1])
                            && s.answer_hlc.parse_parts().is_some()
                            && s.from_hlc.parse_parts().is_some()
                            && s.seen
                                .iter()
                                .any(|id| change.envelope["answer_revision_id"] == *id)
                    });
            if !valid {
                change.envelope["answer_selection"] = Value::Null;
            }
        }
        remember_projection(conn, &change.envelope, &stamp)?;
    }
    if let Some(row) = local.first() {
        let prior: Value = row.json(0).map_err(|e| e.to_string())?;
        let previous = HlcStamp(row.get_string(1));
        remember_projection(conn, &prior, &previous)?;
        // A superseded local choice may put the row ahead of the winning
        // field. Keep the projection clock monotonic without letting that
        // rejected choice decide the next field comparison.
        change.hlc = change.hlc.clone().max(HlcStamp(row.get_string(2)));
        let rejected = !conn.query_cached(
            "SELECT 1 FROM _vapor_sync_conflicts WHERE namespace='plugin:forum' AND table_name='questions'
             AND pk=?1 AND server_seq<=?2 AND json_extract(op_json,'$.hlc')=?3 LIMIT 1",
            &[change.pk.as_str().into(),change.server_seq.into(),previous.as_str().into()],
        )?.is_empty();
        // Two devices can choose the same revision. A canonical selection
        // consumes the base even when its answer text and ID are unchanged.
        let lost_race = prior["answer_selection"]["from_hlc"]
            .as_str()
            .is_some_and(|from| {
                stamp.as_str() > from
                    && stamp != previous
                    && (change.envelope["answer_selection"].is_object()
                        || prior["answer_revision_id"] != change.envelope["answer_revision_id"])
            });
        if !offered
            || (!rejected
                && !lost_race
                && (previous > stamp
                    || (previous == stamp
                        && tie(&prior)
                            .encode_utf16()
                            .cmp(tie(&change.envelope).encode_utf16())
                            .is_gt())))
        {
            for &key in ANSWER_FIELDS {
                change.envelope[key] = prior[key].clone();
            }
            stamp = previous;
        }
    }
    for &key in ANSWER_FIELDS {
        if change.envelope.get(key).is_none() {
            change.envelope[key] = Value::Null;
        }
        change.col_hlcs.insert(key.into(), stamp.clone());
    }
    change.hlc = change.hlc.clone().max(stamp);
    Ok(true)
}

struct AnswerReview {
    state: ForumAnswerState,
    env: Value,
    previous: HlcStamp,
    relay: Option<(Option<String>, HlcStamp)>,
}

fn read_state(conn: &SqliteConn, project: &str, id: &str) -> Result<AnswerReview, String> {
    let rows = conn.query(
        "SELECT q.envelope_json, coalesce(f.stamp,q.hlc), q.selected_id,
                q.answer IS NOT NULL AND NOT EXISTS (
                    SELECT 1 FROM _vapor_resolved_answers a WHERE a.id=q.id AND a.project=q.project
                ),b.stamp,b.revision
         FROM _vapor_forum_questions q
         LEFT JOIN _vapor_forum_answer_base b ON b.question_id=q.id
         LEFT JOIN _vapor_forum_fields f ON f.table_name='questions' AND f.pk=q.id AND f.field='answer'
         WHERE q.project=?1 AND q.id=?2",
        &[project.into(),id.into()],
    )?;
    let row = rows.first().ok_or("question not found")?;
    let env: Value = row.json(0).map_err(|e| e.to_string())?;
    let stamp = HlcStamp(row.get_string(1));
    let mut selected_id = row.get_opt_string(2);
    let mut revisions = conn
        .query(
            "SELECT envelope_json FROM plugin_forum__answer_revisions
         WHERE project=?1 AND question_id=?2 ORDER BY answer_hlc DESC,id DESC",
            &[project.into(), id.into()],
        )?
        .into_iter()
        .map(|row| row.json(0).map_err(|e| e.to_string()))
        .collect::<Result<Vec<ForumAnswerRevision>, _>>()?;
    // A pre-upgrade answer may have been materialized before any device could
    // send immutable rows. Derive its identity without rewriting that question.
    if selected_id.is_none()
        && let Some(legacy) = ForumAnswerRevision::from_question(&env, &stamp)?
    {
        selected_id = Some(legacy.id.clone());
        if !revisions.iter().any(|r| r.id == legacy.id) {
            revisions.push(legacy);
            revisions.sort_by(|a, b| (&b.answer_hlc, &b.id).cmp(&(&a.answer_hlc, &a.id)));
        }
    }
    let ids = revisions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
    let base = row
        .get_opt_string(4)
        .map(|stamp| (row.get_opt_string(5), HlcStamp(stamp)));
    // An echo can consume the previous base without changing the selected
    // text, the local clock, or the alternatives the person reviewed.
    let version = digest(&(&selected_id, &stamp, ids, &base))?;
    let unresolved = row.get_i64(3) != 0;
    Ok(AnswerReview {
        state: ForumAnswerState {
            selected_id,
            version,
            unresolved,
            revisions,
        },
        env,
        previous: stamp,
        relay: base,
    })
}

/// A selection can confirm the displayed text without changing that text.
/// Schedule a waiting Mission again only after its whole answer is ready.
pub(super) fn wake_ready(conn: &SqliteConn, question_id: &str) -> Result<(), String> {
    conn.execute_cached(
        "UPDATE mission_records SET due=affordable_at WHERE waiting_question=?1 AND project IN
            (SELECT project FROM _vapor_mission_answers WHERE id=?1)",
        &[question_id.into()],
    )?;
    Ok(())
}

/// A change to the approved uploads can turn a choice that waited for the
/// relay into a local one. Schedule every Mission whose answer became ready.
pub(crate) fn wake_local(conn: &SqliteConn, host: &str) -> Result<(), String> {
    // Ordinary answers wake through their SQL trigger or the Forum event log.
    // Only a conditional selection can become ready without another answer.
    conn.execute_cached(
        "UPDATE mission_records SET due=affordable_at WHERE host=?1 AND waiting_question IS NOT NULL
         AND due IS NULL AND affordable_at IS NOT NULL AND EXISTS (
            SELECT 1 FROM _vapor_mission_answers a JOIN plugin_forum__questions q ON q.id=a.id
            WHERE a.id=waiting_question AND a.project=mission_records.project
              AND json_type(q.envelope_json,'$.answer_selection')='object')",
        &[host.into()],
    )?;
    Ok(())
}

impl VaporStore {
    /// Return no answer text on the queue health surface. A late competing
    /// answer can need review even when both writers received an applied receipt.
    pub fn unresolved_answers(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<UnresolvedAnswer>, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT q.project,q.id FROM plugin_forum__questions q
             WHERE q.id>?1 AND q.answer IS NOT NULL
             AND (q.promoted_decision_id IS NOT NULL
                OR json_extract(q.envelope_json,'$.answer_revision_id') IS NOT NULL
                OR EXISTS (SELECT 1 FROM plugin_forum__answer_revisions r
                    WHERE r.project=q.project AND r.question_id=q.id))
             AND NOT EXISTS (
                SELECT 1 FROM _vapor_resolved_answers a WHERE a.id=q.id AND a.project=q.project
             ) ORDER BY q.id LIMIT ?2",
                &[
                    after.unwrap_or("").into(),
                    i64::try_from(limit).unwrap_or(i64::MAX).into(),
                ],
            )?
            .into_iter()
            .map(|row| UnresolvedAnswer {
                project: row.get_string(0),
                question_id: row.get_string(1),
            })
            .collect())
    }

    pub fn forum_answer_state(
        &self,
        project: &str,
        question_id: &str,
    ) -> Result<ForumAnswerState, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .conn
            .with_tx(|conn| Ok(read_state(conn, project, question_id)?.state))
    }

    pub fn forum_answer_revisions(
        &self,
        project: &str,
        question_id: &str,
    ) -> Result<Vec<ForumAnswerRevision>, String> {
        Ok(self.forum_answer_state(project, question_id)?.revisions)
    }

    /// Select an answer from the exact set the person inspected. A newly arrived
    /// revision changes the version even when the displayed answer is unchanged.
    // spec[impl forum.migrate.older-devices]
    pub fn forum_select_answer(
        &self,
        project: &str,
        question_id: &str,
        expected_id: &str,
        expected_version: &str,
        chosen_id: &str,
        now_secs: u64,
    ) -> Result<ForumAnswerState, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        forum_mutation(&mut guard, |guard| {
            let conn = &guard.conn;
            let AnswerReview {
                state,
                mut env,
                previous,
                relay,
            } = read_state(conn, project, question_id)?;
            if !state.unresolved && state.selected_id.as_deref() == Some(chosen_id) {
                return Ok(state);
            }
            if state.selected_id.as_deref() != Some(expected_id)
                || state.version != expected_version
            {
                return Err(CHANGED.into());
            }
            if state.revisions.len() > MAX_SEEN {
                return Err("This question has more than 64 answer revisions.".into());
            }
            // A second edit coalesces the first out of the outbox. A held
            // answer can be replaced against an observed relay version.
            // An older store may have pulled a competing answer but kept
            // only the newer local clock. Preserve that exact pending edit
            // until a pull or a receipt supplies the missing condition.
            if !conn
                .query_cached(
                    "SELECT 1 FROM _vapor_pending_questions
                     WHERE pk=?1 AND (ready OR (?2 AND stamp=?3 AND
                         (SELECT CAST(value AS INTEGER) FROM _vapor_meta
                          WHERE key='sync_watermark_seq')>0))",
                    &[
                        question_id.into(),
                        i64::from(relay.is_none()).into(),
                        previous.as_str().into(),
                    ],
                )?
                .is_empty()
            {
                return Err("Sync the pending answer before choosing a revision.".into());
            }
            let chosen = state
                .revisions
                .iter()
                .find(|r| r.id == chosen_id)
                .ok_or("The selected answer does not belong to this question.")?;
            if let Some(decision) = &chosen.promoted_decision_id
                && conn.query(
                    "SELECT 1 FROM plugin_forum__decisions WHERE id=?1 AND project=?2 AND title=?3
                     AND summary=?4 AND author=?5 AND (json_extract(envelope_json,'$.answer_revision_id') IS NULL
                     OR json_extract(envelope_json,'$.answer_revision_id')=?6)",
                    &[decision.as_str().into(),project.into(),env["question"].as_str().unwrap_or("").into(),
                      chosen.answer.as_str().into(),chosen.answered_by.as_str().into(),chosen_id.into()],
                )?.is_empty()
            {
                return Err("The linked decision is missing or belongs to a different answer.".into());
            }
            let mut seen = state
                .revisions
                .iter()
                .map(|r| r.id.clone())
                .collect::<Vec<_>>();
            seen.sort();
            // A store from before relay observations may already have a held
            // or rejected selection. Preserve its original condition until a
            // pull or an explicit receipt establishes the relay register.
            let (from, from_hlc) = if let Some(base) = relay {
                base
            } else if env["answer_selection"].is_object() && !conn.query_cached(
                "SELECT 1 FROM _vapor_outbox WHERE namespace='plugin:forum' AND table_name='questions'
                 AND pk=?1 AND coalesce(json_extract(envelope_json,'$._col_hlcs.answer'),hlc)=?2
                 UNION ALL SELECT 1 FROM _vapor_sync_conflicts
                 WHERE namespace='plugin:forum' AND table_name='questions' AND pk=?1
                 AND json_extract(op_json,'$.hlc')=?2 LIMIT 1",
                &[question_id.into(), previous.as_str().into()],
            )?.is_empty() {
                let prior: Selection = serde_json::from_value(env["answer_selection"].clone())
                    .map_err(|e| e.to_string())?;
                (prior.from, prior.from_hlc)
            } else {
                (
                    env["answer_revision_id"].as_str().map(str::to_owned),
                    previous.clone(),
                )
            };
            // A relay row can arrive before the immutable revision it names.
            // Its condition cannot be part of the person's reviewed set yet.
            if from_hlc.parse_parts().is_none()
                || from.as_ref().is_some_and(|id| !seen.contains(id))
            {
                return Err(CHANGED.into());
            }
            let selection = Selection {
                from,
                from_hlc,
                seen,
                answer_hlc: chosen.answer_hlc.clone(),
            };
            remember_projection(conn, &env, &previous)?;
            env["answer"] = json!(chosen.answer);
            env["answered_by"] = json!(chosen.answered_by);
            env["promoted_decision_id"] = json!(chosen.promoted_decision_id);
            env["updated_at_secs"] = json!(chosen.updated_at_secs);
            env["answer_revision_id"] = json!(chosen.id);
            env["answer_selection"] = json!(selection);
            let now_ms = now_secs.saturating_mul(1000).max(crate::now_ms_system());
            let hlc = guard.stamp(now_ms)?;
            conn.execute(
                "UPDATE plugin_forum__questions SET answer=?3,answered_by=?4,promoted_decision_id=?5,
                     updated_at_secs=?6,hlc=?7,envelope_json=?8 WHERE project=?1 AND id=?2",
                &[project.into(),question_id.into(),chosen.answer.as_str().into(),chosen.answered_by.as_str().into(),
                  chosen.promoted_decision_id.clone().into(),chosen.updated_at_secs.into(),hlc.as_str().into(),
                  env.to_string().into()],
            )?;
            // The selected text or author can equal the old one. Advance every
            // stamp in this register, including explicit nulls, together.
            let fields = json!(ANSWER_FIELDS).to_string();
            conn.execute(
                "UPDATE _vapor_forum_fields SET stamp=?2 WHERE table_name='questions' AND pk=?1
                 AND field IN (SELECT value FROM json_each(?3))",
                &[
                    question_id.into(),
                    hlc.as_str().into(),
                    fields.as_str().into(),
                ],
            )?;
            conn.execute(
                "UPDATE _vapor_outbox SET changed_cols_json=?2,envelope_json=json_set(envelope_json,'$._col_hlcs',
                    json((SELECT json_group_object(field,stamp) FROM _vapor_forum_fields WHERE table_name='questions' AND pk=?1)))
                 WHERE namespace='plugin:forum' AND table_name='questions' AND pk=?1",
                &[question_id.into(),fields.into()],
            )?;
            let question: ForumQuestion = serde_json::from_value(env).map_err(|e| e.to_string())?;
            crate::index_doc_locked(
                conn,
                guard.fts5_enabled,
                &format!("forum_question:{question_id}"),
                "forum_question",
                project,
                &question.question,
                &format!("{}\n{}", question.question, chosen.answer),
                false,
            )?;
            if let Some(host) = &guard.forum_events {
                forum_events::record_change(
                    conn,
                    host,
                    &question,
                    Some("answered"),
                    false,
                    now_ms,
                )?;
            }
            wake_ready(conn, question_id)?;
            Ok(read_state(conn, project, question_id)?.state)
        })
    }
}
