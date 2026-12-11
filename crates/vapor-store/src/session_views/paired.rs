// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    SqliteConn, VaporStore, checked_epoch, insert_grant, normalize_device_hex16, project_members,
    text_key,
};
use vapor_proto::session_views::{paired::*, *};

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

impl VaporStore {
    pub fn create_paired_session_view(
        &self,
        data: &CreateSessionView,
        target: &PairedSessionAudience,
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
