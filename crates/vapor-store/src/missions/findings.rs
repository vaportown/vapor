// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] Accept a set of reports under the same writer lock
//! that excludes another owner, a changed brief, or a concurrent completion.
use super::*;

/// [missions.stop] Serialize a change to notification-only mode with
/// accepting work. In either order, open repairs keep their manager.
pub(super) fn check_notify_only(
    row: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    use serde::Deserialize;
    use vapor_proto::missions::{Disposition, Findings};
    let items = row
        .get("findings")
        .map(Findings::deserialize)
        .transpose()
        .map_err(|_| "Vapor cannot read the saved findings.")?;
    if row.get("expected_findings").is_some_and(|v| !v.is_null())
        || items.is_some_and(|items| items.values().any(|item| item.state == Disposition::Open))
    {
        return Err("Resolve outstanding findings before switching to notifications only.".into());
    }
    Ok(())
}

pub struct Handoff {
    pub source: String,
    pub target: String,
    pub previous: Option<String>,
    pub keys: Vec<String>,
}

fn saved_manager(conn: &SqliteConn, id: &str) -> Result<String, String> {
    let rows = conn.query_cached(
        "SELECT CAST(manager AS BLOB) FROM missions WHERE id=?1",
        &[id.into()],
    )?;
    Ok(manager_text(rows.first().ok_or("The mission is missing.")?, 0).into())
}

enum Acceptance<'a> {
    Manual {
        by: Author,
        replace: Option<&'a str>,
    },
    Route {
        report: u64,
        owner: u64,
    },
}

impl VaporStore {
    /// The caller authenticates the person or the receiving mission's chat.
    /// Only the decision layer interprets the manager records.
    pub fn take_findings(
        &self,
        from: &str,
        to: &str,
        replace_owner: Option<&str>,
        by: Author,
        now: Secs,
        apply: impl FnOnce(
            (&MissionRecord, &str),
            (&MissionRecord, &str),
            Option<&str>,
        ) -> Result<Option<Handoff>, String>,
    ) -> Result<bool, String> {
        self.accept_findings(
            from,
            to,
            Acceptance::Manual {
                by,
                replace: replace_owner,
            },
            now,
            apply,
        )
    }

    /// [missions.stop] The daemon supplies the exact pair it checked
    /// for disabled jobs and folder restrictions. Only the decision layer
    /// can select findings covered by the current acceptance.
    pub fn accept_routed_findings(
        &self,
        report: &MissionRecord,
        owner: &MissionRecord,
        now: Secs,
        apply: impl FnOnce(
            (&MissionRecord, &str),
            (&MissionRecord, &str),
        ) -> Result<Option<Handoff>, String>,
    ) -> Result<bool, String> {
        self.accept_findings(
            &report.id,
            &owner.id,
            Acceptance::Route {
                report: report.revision,
                owner: owner.revision,
            },
            now,
            |a, b, _| apply(a, b),
        )
    }

    fn accept_findings(
        &self,
        from: &str,
        to: &str,
        acceptance: Acceptance<'_>,
        now: Secs,
        apply: impl FnOnce(
            (&MissionRecord, &str),
            (&MissionRecord, &str),
            Option<&str>,
        ) -> Result<Option<Handoff>, String>,
    ) -> Result<bool, String> {
        self.write_missions(|conn| {
            let source = get(conn, from)?;
            let target = get(conn, to)?;
            if from == to {
                return Err("Choose a different mission for repairs.".into());
            }
            let (by, replace_owner) = match acceptance {
                Acceptance::Manual { by, replace } => {
                    if !matches!(by, Author::Person | Author::Chat)
                        || (by == Author::Chat && source.folder != target.folder) {
                        return Err("Accept findings from another mission in this folder.".into());
                    }
                    (by, replace)
                }
                Acceptance::Route { report, owner } => {
                    if source.revision != report || target.revision != owner
                        || !source.active_for_handoff() || !target.active_for_handoff() {
                        return Ok(false);
                    }
                    (Author::Vapor, None)
                }
            };
            if let Some(old) = replace_owner
                && (by != Author::Person || old == from || old == to) {
                return Err("Only the person can transfer work to a different owner.".into());
            }
            let read = |id: &str| saved_manager(conn, id);
            let saved = replace_owner.map(read).transpose()?;
            let Some(change) = apply((&source, &read(from)?), (&target, &read(to)?), saved.as_deref())? else {
                return Ok(false);
            };
            if by == Author::Chat && source.status == Status::Active {
                return Err("Wait for the report to stop or accept it from your terminal.".into());
            }
            if target.status == Status::Archived {
                return Err("Reopen the receiving mission before accepting work.".into());
            }
            let previous = replace_owner.map(|id| get(conn, id)).transpose()?;
            if previous.is_some() != change.previous.is_some() {
                return Err("Check the previous owner of the findings.".into());
            }
            if previous.as_ref().is_some_and(|m| m.status == Status::Active) {
                return Err("Pause the previous owner and check its workers before transferring repairs.".into());
            }
            for mission in [&source, &target].into_iter().chain(previous.as_ref()) {
                if let Some(why) = log_problem(conn, mission)? {
                    return Err(why);
                }
            }
            let keys = change.keys.join(", ");
            if let (Some(old), Some(manager)) = (replace_owner, change.previous) {
                conn.execute_cached("UPDATE missions SET manager=?2 WHERE id=?1", &[old.into(), manager.into()])?;
                append(conn, old, &NewEntry {
                    author: Author::Vapor, kind: EntryKind::Note,
                    text: format!("The person transferred findings {keys} from {from} to {to}."),
                    session: None, key: None,
                }, now)?;
            }
            let review = |id: &str, manager: String| {
                conn.execute_cached(
                    "UPDATE missions SET manager=?2, status_line=CASE WHEN done THEN '' ELSE status_line END,
                     done=0, check_at=CASE WHEN status='active' THEN min(check_at,?3) ELSE check_at END WHERE id=?1",
                    &[id.into(), manager.into(), now.into()],
                )
            };
            // A person changing an active report invalidates an in-flight
            // answer, even beyond the usual log page. A stopped report
            // only needs a receipt. Keep its original notice and schedule.
            let (author, kind) = if source.status == Status::Active {
                review(from, change.source)?;
                (by.clone(), EntryKind::Decision)
            } else {
                conn.execute_cached("UPDATE missions SET manager=?2 WHERE id=?1",
                    &[from.into(), change.source.into()])?;
                (Author::Vapor, EntryKind::Note)
            };
            append(conn, from, &NewEntry {
                author, kind,
                text: format!("Mission {to} accepted findings {keys}."),
                session: None, key: None,
            }, now)?;
            review(to, change.target)?;
            withdraw_result(conn, &self.device.host, to, now)?;
            append(conn, to, &NewEntry {
                author: by, kind: EntryKind::Decision,
                text: format!("Accepted findings {keys} from {from}. The brief and permissions are unchanged."),
                session: None, key: None,
            }, now)?;
            Ok(true)
        })
    }
}

impl VaporStore {
    /// [missions.stop] Preview reads a single snapshot. Enrollment and
    /// revocation use the same writer lock as a handoff. Either both logs
    /// have the receipt, or neither endpoint has changed.
    pub fn repair_route<T>(
        &self,
        from: &str,
        to: &str,
        prefix: &str,
        action: vapor_proto::missions::repairs::RouteAction,
        now: Secs,
        evaluate: impl FnOnce(
            (&MissionRecord, &str),
            (&MissionRecord, &str),
        ) -> Result<(T, Option<String>), String>,
    ) -> Result<(T, bool), String> {
        use vapor_proto::missions::repairs::RouteAction;
        let evaluate = |conn: &SqliteConn| {
            if from == to {
                return Err("Choose a different mission for repairs.".into());
            }
            let source = get(conn, from)?;
            let target = get(conn, to)?;
            for mission in [&source, &target] {
                if let Some(why) = log_problem(conn, mission)? {
                    return Err(why);
                }
            }
            let (reply, manager) = evaluate(
                (&source, &saved_manager(conn, from)?),
                (&target, &saved_manager(conn, to)?),
            )?;
            let Some(manager) = manager.filter(|_| action != RouteAction::Preview) else {
                return Ok((reply, false));
            };
            conn.execute_cached(
                "UPDATE missions SET manager=?2 WHERE id=?1",
                &[from.into(), manager.into()],
            )?;
            let text = match action {
                RouteAction::Remove => format!(
                    "Stopped sending P0 and P1 findings matching {prefix} from {from} to {to}. Existing owners keep their work."
                ),
                _ => format!(
                    "Mission {to} can accept current and future P0 and P1 findings matching {prefix} from {from} under the current briefs."
                ),
            };
            for id in [from, to] {
                append(
                    conn,
                    id,
                    &NewEntry {
                        author: Author::Person,
                        kind: EntryKind::Decision,
                        text: text.clone(),
                        session: None,
                        key: None,
                    },
                    now,
                )?;
            }
            Ok((reply, true))
        };
        if action == RouteAction::Preview {
            self.read_missions(evaluate)
        } else {
            self.write_missions(evaluate)
        }
    }
}
