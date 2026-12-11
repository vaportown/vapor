// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{SqliteConn, executor::settle, local::LocalResult, step::CommandStep};
use serde_json::{Value, json};
use vapor_events::{EventType, Subject};

impl CommandStep<'_> {
    /// The move owns both revisions, the current child and its waiting work.
    /// A journal effect cannot import a child from an unrelated mission.
    pub(super) fn adopt(&self, conn: &SqliteConn, args: &Value) -> LocalResult {
        let Some(child) = args["child"]
            .as_str()
            .filter(|s| s.starts_with("session/") || s.starts_with("mission/"))
        else {
            return Ok(Err("invalid"));
        };
        let Some(from) = args["from"].as_str().and_then(|s| {
            if s == "root" {
                Some(s)
            } else {
                s.strip_prefix("mission/")
            }
        }) else {
            return Ok(Err("invalid"));
        };
        let owners = conn.query_cached(
            "SELECT c.mission,c.name,c.generation,c.kind,a.origin_host,a.definition_hash,a.status,
             p.origin_host,p.definition_hash FROM mission_children c JOIN mission_actors a ON a.id=?2
             LEFT JOIN mission_actors p ON p.id=c.mission WHERE c.child=?1",
            &[child.into(), self.mission.into()],
        )?;
        let Some(row) = owners.first() else {
            return Ok(Err("moved"));
        };
        if row.get_string(0) != from || from == self.mission {
            return Ok(Err("moved"));
        }
        if !matches!(row.get_string(6).as_str(), "active" | "paused") {
            return Ok(Err("ending"));
        }
        if row.get_string(5) != "core/default.1"
            || (from != "root"
                && (row.get_string(4) != row.get_string(7)
                    || row.get_string(8) != "core/default.1"))
        {
            return Ok(Err("grant"));
        }
        // These built-in missions inherit the same root settings. Until an editable grant
        // supply exists, any unknown pin or host fails closed above.
        if let Some(id) = child.strip_prefix("mission/")
            && ancestral(conn, id, self.mission)?
        {
            return Ok(Err("ancestor"));
        }
        if from != "root" && !ancestral(conn, self.mission, from)? {
            return Ok(Err("grant"));
        }
        let name = row.get_string(1);
        let generation = row.get_u64(2);
        let conflict = conn.query_cached(
            "SELECT 1 FROM mission_children WHERE mission=?2 AND name=?4
             UNION ALL SELECT 1 FROM mission_mailbox old JOIN mission_mailbox new ON old.key=new.key
              WHERE old.mission=?1 AND new.mission=?2 AND old.subject=?3 AND old.state IN ('held','pending')
             UNION ALL SELECT 1 FROM mission_timers old JOIN mission_timers new ON old.kind=new.kind AND old.key=new.key
              WHERE old.owner=?1 AND new.owner=?2 AND old.subject=?3 LIMIT 1",
            &[
                from.into(),
                self.mission.into(),
                child.into(),
                name.as_str().into(),
            ],
        )?;
        if !conflict.is_empty() {
            return Ok(Err("name_taken"));
        }
        let data = json!({"child":child,"name":name,"from":from,"to":self.mission,"generation":generation});
        let move_seq = super::local::record_event(
            conn,
            self.mission,
            &format!("fx={}:{}.0", self.claim, self.step),
            EventType::parse("mission.moved")?,
            Subject::parse(child)?,
            data,
            self.at,
        )?;
        if move_seq == 0 {
            return Err("move event already recorded without its effect".into());
        }
        let bounds = conn.query_cached(
            "SELECT coalesce(min(seq),?2) FROM events WHERE subject=?1 AND seq<?2
             AND seq>coalesce((SELECT seq FROM event_cursors WHERE consumer='kernel'),0)",
            &[child.into(), move_seq.into()],
        )?;
        let boundary = bounds[0].get_u64(0);
        conn.execute_cached(
            "UPDATE mission_children SET mission=?3 WHERE mission=?1 AND child=?2",
            &[from.into(), child.into(), self.mission.into()],
        )?;
        conn.execute_cached(
            "UPDATE mission_actors SET parent=?2,revision=revision+1 WHERE 'mission/'||id=?1",
            &[child.into(), self.mission.into()],
        )?;
        conn.execute_cached(
            "UPDATE mission_child_stays SET to_log_seq=?3,left_at=?4,left_reason='moved'
             WHERE mission=?1 AND child=?2 AND to_log_seq IS NULL",
            &[from.into(), child.into(), boundary.into(), self.at.into()],
        )?;
        conn.execute_cached(
            "INSERT INTO mission_child_stays(child,mission,name,from_log_seq,generation,joined_at,joined_by)
             VALUES(?1,?2,?3,?4,?5,?6,'adopt')",
            &[
                child.into(),
                self.mission.into(),
                name.into(),
                boundary.into(),
                generation.into(),
                self.at.into(),
            ],
        )?;
        conn.execute_cached(
            "UPDATE mission_mailbox SET mission=?3 WHERE mission=?1 AND subject=?2 AND state IN ('pending','held')",
            &[from.into(), child.into(), self.mission.into()],
        )?;
        conn.execute_cached(
            "UPDATE mission_timers SET owner=?3 WHERE owner=?1 AND subject=?2",
            &[from.into(), child.into(), self.mission.into()],
        )?;
        conn.execute_cached(
            "UPDATE mission_actors SET revision=revision+1,updated=max(updated,?2) WHERE id=?1",
            &[from.into(), self.at.into()],
        )?;
        let old = conn.query_cached(
            "SELECT key FROM mission_effects WHERE mission=?1 AND state='planned'
             AND ('session/'||target=?2 OR subject=?2)",
            &[from.into(), child.into()],
        )?;
        for row in old {
            settle(
                conn,
                from,
                &row.get_string(0),
                "failed",
                Some("moved"),
                None,
                self.at,
            )?;
        }
        Ok(Ok(json!({"child":child,"from":from,"to":self.mission})))
    }
}

fn ancestral(conn: &SqliteConn, ancestor: &str, id: &str) -> Result<bool, String> {
    let rows = conn.query_cached(
        "WITH RECURSIVE chain(id) AS (SELECT ?1 UNION SELECT a.parent FROM mission_actors a
         JOIN chain ON a.id=chain.id WHERE a.id!='root') SELECT 1 FROM chain WHERE id=?2 LIMIT 1",
        &[id.into(), ancestor.into()],
    )?;
    Ok(!rows.is_empty())
}

pub(crate) fn route_move(
    conn: &SqliteConn,
    seq: u64,
    subject: &str,
    body: &str,
    source: &str,
    at: u64,
) -> Result<(), String> {
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return Ok(());
    };
    let (Some(from), Some(to), Some(child)) = (
        body["from"].as_str(),
        body["to"].as_str(),
        body["child"].as_str(),
    ) else {
        return Ok(());
    };
    if subject != child || source != format!("mission/{to}") {
        return Ok(());
    }
    for (mission, kind) in [(from, "child.left"), (to, "child.joined")] {
        let added = conn.execute_cached(
            "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,log_seq,
             subject,body,first_at,last_at) SELECT ?1,'normal',?2,?3,'child','kernel',?4,?5,?6,?7,?7
             WHERE EXISTS(SELECT 1 FROM mission_actors WHERE id=?1) ON CONFLICT(mission,key) DO NOTHING",
            &[
                mission.into(),
                format!("{kind}/{seq}").into(),
                kind.into(),
                seq.into(),
                child.into(),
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
    }
    Ok(())
}
