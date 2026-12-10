// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One pass can leave one question for its owner, including across a lost reply.
use super::*;
use crate::{
    ForumQuestion, ForumQuestionAudience, insert_forum_question_locked, now_ms_system,
    scrub_text_secrets,
};

impl VaporStore {
    pub fn mission_ask_question(
        &self,
        host: &str,
        id: &str,
        question: &str,
        now: u64,
    ) -> Result<ForumQuestion, String> {
        if question.trim().is_empty() || question.len() > 4096 {
            return Err("question must contain 1 to 4096 bytes".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Err("Mission belongs to another host".into());
        }
        let hlc = guard.stamp(now.saturating_mul(1000).max(now_ms_system()))?;
        let clean = scrub_text_secrets(question.trim()).0;
        guard.conn.with_tx(|conn| {
            let run = run_row(conn, host, id)?
                .as_ref()
                .map(run_value)
                .transpose()?
                .ok_or("unknown Mission pass")?;
            if !run.launch_claimed || run.checkpoint.is_some() {
                return Err("Mission pass is not accepting questions".into());
            }
            let qid = format!("q-{id}");
            let project = run.admission.brief.project;
            if let Some(row) = conn
                .query(
                    "SELECT envelope_json FROM plugin_forum__questions WHERE id=?1",
                    &[qid.as_str().into()],
                )?
                .first()
            {
                let prior: ForumQuestion =
                    serde_json::from_str(&row.get_string(0)).map_err(|e| e.to_string())?;
                if prior.author == id && prior.question == clean && prior.project == project {
                    return Ok(prior);
                }
                return Err("Mission pass already asked a different question".into());
            }
            let rec = ForumQuestion {
                id: qid,
                project,
                audience: ForumQuestionAudience::Owner,
                author: id.into(),
                question: clean,
                answer: None,
                answered_by: None,
                promoted_decision_id: None,
                created_at_secs: now,
                updated_at_secs: now,
            };
            insert_forum_question_locked(conn, guard.fts5_enabled, &hlc, &rec)?;
            Ok(rec)
        })
    }
}
