// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    SqliteConn, VaporStore, checked_epoch, insert_grant, normalize_device_hex16, project_members,
    text_key,
};
use vapor_proto::session_views::{paired::*, *};

/// Only the local person creating a paired view can choose to retire it
/// when the final row is forgotten. Never infer this from a label or row count.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PairedViewLifetime {
    Reusable,
    WhileShared,
}

/// Resolve both the current host grant and the precise device audience in the same snapshot.
fn grant(
    conn: &SqliteConn,
    request: &SessionViewRequest,
    target: &PairedSessionAudience,
) -> Result<Option<(String, String)>, String> {
    let rows = conn.query_cached("SELECT g.cursor,g.project FROM _vapor_view_grants g JOIN _vapor_view_paired p ON p.grant_id=g.id
        WHERE g.id=?1 AND g.host=?2 AND g.credential_hash IS NULL AND p.issuer=?3 AND p.audience=?4 AND p.account_id=?5 AND p.host_device_id=?6 AND p.device_id=?7",
        &[request.grant_id.as_str().into(),target.host_id.as_str().into(),target.issuer.as_str().into(),target.audience.as_str().into(),
          target.account_id.as_str().into(),target.host_device_id.as_str().into(),target.device_id.as_str().into()])?;
    Ok(rows
        .first()
        .map(|row| (row.get_string(0), row.get_string(1))))
}

/// A host-local index for removing one sharing decision while the phone
/// or the issuer is offline. No task text or other rows are exposed.
#[derive(serde::Serialize)]
pub struct SharedSessionRow {
    pub device_id: String,
    pub view_id: String,
    pub row_id: String,
    pub has_other_rows: bool,
}

impl VaporStore {
    /// This is for access management only. Never use a listing as authority.
    pub fn shared_session_rows(
        &self,
        subject: &vapor_proto::session_approval::Subject,
    ) -> Result<Vec<SharedSessionRow>, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !subject.valid() || normalize_device_hex16(&subject.host_id) != db.clock.device_hex16() {
            return Err("Invalid session".into());
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Err("Unavailable".into());
        }
        // At most one row per grant, with at most 1024 grants on this host.
        let rows = db.conn.query_cached(
            "SELECT p.device_id,g.id,m.id,
                 EXISTS(SELECT 1 FROM _vapor_view_members m2 WHERE m2.grant_id=g.id AND m2.id<>m.id)
             FROM _vapor_view_members m
             JOIN _vapor_view_grants g ON g.id=m.grant_id
             JOIN _vapor_view_paired p ON p.grant_id=g.id
             JOIN _vapor_view_sources s ON s.task=m.task AND s.incarnation=m.incarnation
             JOIN core_tasks t ON t.id=s.task
             WHERE m.task=?1 AND g.host=?2 AND s.origin='h:'||?2
             AND m.mode='live' AND m.receipt IS NULL AND g.project=s.project
             AND g.credential_hash IS NULL AND p.issuer=?3 AND p.audience=?4
             AND t.deleted=0 AND json_extract(t.record_json,'$.session_id')=?5
             AND json_extract(t.record_json,'$.created_at_secs')=?6
             ORDER BY p.device_id,g.id LIMIT 1024",
            &[
                subject.task_id.as_str().into(),
                subject.host_id.as_str().into(),
                PAIRED_ISSUER.into(),
                PAIRED_AUDIENCE.into(),
                subject.session_id.as_str().into(),
                subject.created_at_secs.into(),
            ],
        )?;
        Ok(rows
            .iter()
            .map(|r| SharedSessionRow {
                device_id: r.get_string(0),
                view_id: r.get_string(1),
                row_id: r.get_string(2),
                has_other_rows: r.get_i64(3) != 0,
            })
            .collect())
    }

    /// Resolve a single approved live row on this host. Never disclose a saved
    /// snapshot, a pending admission or a task imported from another machine.
    /// The read audience identifies the row and cannot itself authorize input.
    pub fn paired_input_row(
        &self,
        subject: &vapor_proto::session_approval::Subject,
        phone: &str,
        expected: Option<(&str, &str)>,
        check: &crate::forum_quotes::TextCheck<'_>,
    ) -> Result<Option<(String, String, PairedSessionAudience)>, String> {
        if !subject.valid() || !device_identifier(phone) {
            return Ok(None);
        }
        let host = subject.host_id.as_str();
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(host) != db.clock.device_hex16() {
            return Ok(None);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(None);
        }
        let (view, row) = expected.unwrap_or(("", ""));
        let rows = db.conn.query_cached(
            "SELECT g.id,m.id,p.account_id,p.host_device_id,m.name,m.project_label
             FROM _vapor_view_members m
             JOIN _vapor_view_grants g ON g.id=m.grant_id
             JOIN _vapor_view_paired p ON p.grant_id=g.id
             JOIN _vapor_view_sources s ON s.task=m.task AND s.incarnation=m.incarnation
             JOIN core_tasks t ON t.id=s.task
             JOIN task_history_origins o ON o.task_rowid=t.rowid AND o.origin=s.origin
             WHERE m.task=?1 AND g.host=?2 AND s.origin='h:'||?2 AND p.device_id=?3
             AND m.mode='live' AND m.receipt IS NULL AND s.live=1 AND g.project=s.project
             AND g.credential_hash IS NULL AND p.issuer=?4 AND p.audience=?5
             AND t.deleted=0 AND json_extract(t.record_json,'$.session_id')=?6
             AND json_extract(t.record_json,'$.created_at_secs')=?7
             AND s.state IN ('working','waiting','idle')
             AND (?8='' OR (m.id=?8 AND g.id=?9)) LIMIT 2",
            &[
                subject.task_id.as_str().into(),
                host.into(),
                phone.into(),
                PAIRED_ISSUER.into(),
                PAIRED_AUDIENCE.into(),
                subject.session_id.as_str().into(),
                subject.created_at_secs.into(),
                row.into(),
                view.into(),
            ],
        )?;
        let [one] = rows.as_slice() else {
            return Ok(None);
        };
        let who = PairedSessionAudience {
            issuer: PAIRED_ISSUER.into(),
            audience: PAIRED_AUDIENCE.into(),
            account_id: one.get_string(2),
            host_id: host.into(),
            host_device_id: one.get_string(3),
            device_id: phone.into(),
        };
        if !who.valid()
            || !super::displayable(&one.get_string(4), check)?
            || !super::displayable(one.get_opt_string(5).as_deref().unwrap_or(""), check)?
        {
            return Ok(None);
        }
        Ok(Some((one.get_string(0), one.get_string(1), who)))
    }

    pub fn create_paired_session_view(
        &self,
        data: &CreateSessionView,
        target: &PairedSessionAudience,
    ) -> Result<Option<SessionViewLocator>, String> {
        self.create_paired_session_view_with_lifetime(data, target, PairedViewLifetime::Reusable)
    }

    pub fn create_paired_session_view_with_lifetime(
        &self,
        data: &CreateSessionView,
        target: &PairedSessionAudience,
        lifetime: PairedViewLifetime,
    ) -> Result<Option<SessionViewLocator>, String> {
        if !target.valid()
            || target.host_id != data.host_id
            || !text_key(&data.project, 1024)
            || data.project == "*"
            || !identifier(&data.instance_id)
        {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&data.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        db.conn.with_tx(|tx|{
            if !checked_epoch(tx)? {return Ok(None);}
            let Some(grant_id)=insert_grant(tx,data,None)? else {return Ok(None)};
            tx.execute_cached("INSERT INTO _vapor_view_paired(grant_id,issuer,audience,account_id,host_device_id,device_id) VALUES(?1,?2,?3,?4,?5,?6)",
                &[grant_id.as_str().into(),target.issuer.as_str().into(),target.audience.as_str().into(),target.account_id.as_str().into(),target.host_device_id.as_str().into(),target.device_id.as_str().into()])?;
            if lifetime == PairedViewLifetime::WhileShared {
                tx.execute_cached("INSERT INTO _vapor_view_while_shared(grant_id) VALUES(?1)", &[grant_id.as_str().into()])?;
            }
            Ok(Some(SessionViewLocator { version:1,issuer:PAIRED_ISSUER.into(),audience:PAIRED_AUDIENCE.into(),host_id:data.host_id.clone(),grant_id }))
        })
    }

    pub fn read_paired_session_view(
        &self,
        request: &SessionViewRequest,
        target: &PairedSessionAudience,
        check: &crate::forum_quotes::TextCheck<'_>,
    ) -> Result<SessionViewResult, String> {
        if !request.valid() || !target.valid() || request.host_id != target.host_id {
            return Ok(SessionViewResult::Unavailable);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&target.host_id) != db.clock.device_hex16() {
            return Ok(SessionViewResult::Unavailable);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(SessionViewResult::Unavailable);
        }
        let Some((cursor, project)) = grant(&db.conn, request, target)? else {
            return Ok(SessionViewResult::Unavailable);
        };
        project_members(
            &db.conn,
            db.clock.device_hex16(),
            request,
            cursor,
            project,
            check,
        )
    }

    pub fn paired_session_cursor_current(
        &self,
        request: &SessionViewRequest,
        target: &PairedSessionAudience,
        cursor: &str,
    ) -> Result<bool, String> {
        if !request.valid() || !target.valid() || request.host_id != target.host_id {
            return Ok(false);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&target.host_id) != db.clock.device_hex16() {
            return Ok(false);
        }
        let _snapshot = db.conn.read_snapshot()?;
        Ok(checked_epoch(&db.conn)?
            && grant(&db.conn, request, target)?.is_some_and(|(now, _)| now == cursor))
    }
}

#[cfg(test)]
mod tests {
    use crate::VaporStore;
    use vapor_proto::session_views::{paired::*, *};

    #[test]
    fn paired_grants_are_separate_and_require_the_current_issuer_and_device() {
        let host = "synthetic-host";
        let store = VaporStore::open_in_memory(host).unwrap();
        let target = PairedSessionAudience {
            issuer: PAIRED_ISSUER.into(),
            audience: PAIRED_AUDIENCE.into(),
            account_id: "person".into(),
            host_id: host.into(),
            host_device_id: "mac".into(),
            device_id: "phone".into(),
        };
        let create = CreateSessionView {
            host_id: host.into(),
            project: "fixture".into(),
            instance_id: "sessions".into(),
        };
        let local = store.create_session_view(&create).unwrap().unwrap();
        let paired = store
            .create_paired_session_view(&create, &target)
            .unwrap()
            .unwrap();
        let mut req = SessionViewRequest {
            query: SessionViewQuery::SessionsList,
            host_id: host.into(),
            grant_id: paired.grant_id.clone(),
            offset: 0,
            cursor: None,
            locate: None,
        };
        let check = |_: &str| Ok(true);
        assert_eq!(
            store
                .read_session_view(&req, &local.credential, &check)
                .unwrap(),
            SessionViewResult::Unavailable
        );
        assert!(matches!(
            store
                .read_paired_session_view(&req, &target, &check)
                .unwrap(),
            SessionViewResult::Snapshot { total: 0, .. }
        ));
        for other in [
            PairedSessionAudience {
                device_id: "other".into(),
                ..target.clone()
            },
            PairedSessionAudience {
                host_device_id: "another-host".into(),
                ..target.clone()
            },
            PairedSessionAudience {
                account_id: "other-person".into(),
                ..target.clone()
            },
            PairedSessionAudience {
                issuer: "https://example.org".into(),
                ..target.clone()
            },
        ] {
            assert_eq!(
                store
                    .read_paired_session_view(&req, &other, &check)
                    .unwrap(),
                SessionViewResult::Unavailable
            );
        }
        req.grant_id = local.grant_id;
        assert_eq!(
            store
                .read_paired_session_view(&req, &target, &check)
                .unwrap(),
            SessionViewResult::Unavailable
        );
        req.grant_id = paired.grant_id;
        assert!(
            store
                .revoke_session_view(&RevokeSessionView {
                    host_id: host.into(),
                    grant_id: req.grant_id.clone()
                })
                .unwrap()
        );
        assert_eq!(
            store
                .read_paired_session_view(&req, &target, &check)
                .unwrap(),
            SessionViewResult::Unavailable
        );
    }
}
