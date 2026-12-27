// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Restore recent manager decisions when opening a mission from an older version.

use super::*;

impl VaporStore {
    // [missions.turn] Keep the same snapshot as the turn. Older records have no
    // brief revision, so use only questions opened *after* the last scope edit.
    // Any personal or chat decision other than a permission receipt starts a
    // new boundary. Ambiguous same-second edits err on the side of omission.
    pub fn mission_prior_answers(
        &self,
        id: &str,
        through: u64,
    ) -> Result<Vec<(NewQuestion, Entry)>, String> {
        let prefix = question_key(id, "");
        self.read_missions(|conn| {
            let rows = conn.query_cached(
                "WITH boundary AS (
                   SELECT seq, at FROM mission_log WHERE mission_id=?1 AND seq<=?2
                   AND (kind='brief' OR (kind='decision' AND author IN ('person','chat')
                       AND request_id IS NULL)) ORDER BY seq DESC LIMIT 1
                 )
                 SELECT l.seq,l.at,l.author,l.kind,l.text,l.session_id,l.request_id,
                        n.key,coalesce(n.body,n.title),n.request,n.resolution
                 FROM mission_log l JOIN notifications n ON n.id=l.request_id
                 JOIN boundary b ON l.seq>b.seq AND n.opened>b.at*1000
                 WHERE l.mission_id=?1 AND l.seq<=?2 AND l.author='person' AND l.kind='answer'
                   AND l.session_id IS NULL AND n.mission=?1 AND n.session IS NULL
                   AND n.signal='manager' AND n.state='resolved' AND n.need='question'
                   AND substr(n.key,1,length(?3))=?3
                 ORDER BY l.seq DESC LIMIT 12",
                &[id.into(), through.into(), prefix.as_str().into()],
            )?;
            Ok(rows
                .iter()
                .rev()
                .filter_map(|row| {
                    let key = row.text(7).strip_prefix(&prefix)?;
                    let request: Request = serde_json::from_str(row.text(9)).ok()?;
                    let end: Resolution = serde_json::from_str(row.text(10)).ok()?;
                    if end.reason != Reason::Answered {
                        return None;
                    }
                    let mut answer = entry(row);
                    let receipt = match end.action.as_deref()? {
                        "choose" => serde_json::json!([key, end.value?]),
                        "reply" => serde_json::json!([key, null, end.text?]),
                        "dismiss" => serde_json::json!({"dismissed": key}),
                        _ => return None,
                    };
                    answer.key = Some(receipt.to_string());
                    let question = NewQuestion {
                        key: key.into(),
                        question: row.get_string(8),
                        choices: request.answer?.options,
                        expires: None,
                    };
                    Some((question, answer))
                })
                .collect())
        })
    }
}
