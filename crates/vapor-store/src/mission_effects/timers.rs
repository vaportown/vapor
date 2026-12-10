// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::VaporStore;
use serde_json::{Value, json};

impl VaporStore {
    /// Each due timer and its next due time commit together. After downtime a
    /// repeating timer fires once, then resumes on its original period.
    pub fn fire_mission_timers(&self, at: u64) -> Result<usize, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(0);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT t.owner,t.key,t.due,t.every_secs,t.body
                 FROM mission_timers t JOIN mission_actors a ON a.id=t.owner AND a.status IN ('active','paused')
                 WHERE t.kind='mission' AND t.due<=?1 AND a.origin_host=?2 ORDER BY t.due,t.owner,t.key LIMIT 16",
                &[at.into(),host.into()],
            )?;
            for row in &rows {
                let owner = row.get_string(0);
                let timer = row.get_string(1);
                let due = row.get_u64(2);
                let body = json!({"key":timer,"due":due,"body":row.json::<Value>(4).ok()});
                let added = conn.execute_cached(
                    "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,
                     subject,body,first_at,last_at) VALUES(?1,'normal',?2,'timer.fired','timer','kernel',?3,?4,?5,?5)
                     ON CONFLICT(mission,key) DO NOTHING",
                    &[
                        owner.as_str().into(),
                        format!("timer/{timer}/{due}").into(),
                        format!("mission/{owner}").into(),
                        body.to_string().into(),
                        at.into(),
                    ],
                )?;
                if added != 0 {
                    conn.execute_cached(
                        "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
                        &[],
                    )?;
                }
                let every = row.get_u64(3);
                if let Some(missed) = at.saturating_sub(due).checked_div(every) {
                    let next = due.saturating_add(missed.saturating_add(1).saturating_mul(every));
                    conn.execute_cached(
                        "UPDATE mission_timers SET due=?3 WHERE owner=?1 AND kind='mission' AND key=?2",
                        &[owner.as_str().into(), timer.as_str().into(), next.into()],
                    )?;
                } else {
                    conn.execute_cached(
                        "DELETE FROM mission_timers WHERE owner=?1 AND kind='mission' AND key=?2",
                        &[owner.as_str().into(), timer.as_str().into()],
                    )?;
                }
            }
            Ok(rows.len())
        })
    }
}
