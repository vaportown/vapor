// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::session_views::PAIRED_ISSUER;
use vapor_proto::session_views::paired::PairedSessionAudience;

pub(super) fn bind(conn: &SqliteConn, view: &str, a: &PairedSessionAudience) -> Result<(), String> {
    conn.execute_cached("INSERT INTO _vapor_fuel_paired(view,issuer,audience,account_id,host_device_id,device_id) VALUES(?1,?2,?3,?4,?5,?6)",
       &[view.into(),a.issuer.as_str().into(),a.audience.as_str().into(),a.account_id.as_str().into(),a.host_device_id.as_str().into(),a.device_id.as_str().into()])?;
    Ok(())
}

pub(super) fn bound(
    conn: &SqliteConn,
    view: &str,
    a: &PairedSessionAudience,
) -> Result<bool, String> {
    Ok(!conn.query_cached("SELECT 1 FROM _vapor_fuel_paired WHERE view=?1 AND issuer=?2 AND audience=?3 AND account_id=?4 AND host_device_id=?5 AND device_id=?6",
       &[view.into(),a.issuer.as_str().into(),a.audience.as_str().into(),a.account_id.as_str().into(),a.host_device_id.as_str().into(),a.device_id.as_str().into()])?.is_empty())
}

impl VaporStore {
    pub fn prepare_paired_fuel_window(
        &self,
        review: &ReviewFuelWindow,
        target: &PairedSessionAudience,
        check: &TextCheck<'_>,
    ) -> Result<Option<PreparedFuelWindow>, String> {
        if !target.valid_for_fuel() || target.host_id != review.host_id {
            return Ok(None);
        }
        self.prepare_fuel(review, Some(target), check)
    }

    pub fn admit_paired_fuel_window(
        &self,
        review: &AdmitFuelWindow,
        target: &PairedSessionAudience,
        check: &TextCheck<'_>,
    ) -> Result<Option<PairedFuelLocator>, String> {
        if !target.valid_for_fuel() || target.host_id != review.host_id {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&review.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? || !bound(tx,&review.grant_id,target)? || !ready(tx,review,check)? {return Ok(None);}
            // Write the NULL hash explicitly, advancing the existing independent admission witness.
            if tx.execute_cached("UPDATE _vapor_fuel_views SET receipt=NULL,preview=NULL,credential_hash=NULL WHERE id=?1 AND receipt=?2",
                &[review.grant_id.as_str().into(),review.receipt.as_str().into()])? != 1 {return Ok(None);}
            Ok(Some(PairedFuelLocator {version:1,issuer:PAIRED_ISSUER.into(),audience:PAIRED_FUEL_AUDIENCE.into(),
                host_id:review.host_id.clone(),grant_id:review.grant_id.clone()}))
        })
    }

    pub fn read_paired_fuel_window(
        &self,
        request: &ReadFuelWindow,
        target: &PairedSessionAudience,
        check: &TextCheck<'_>,
    ) -> Result<Option<FuelSeries>, String> {
        if !target.valid_for_fuel()
            || target.host_id != request.host_id
            || !opaque_id(&request.grant_id, "f-")
        {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(None);
        }
        Ok(project(
            &db.conn,
            &request.host_id,
            &request.grant_id,
            Access::Paired(target),
            check,
        )?
        .map(|p| p.series))
    }
}
