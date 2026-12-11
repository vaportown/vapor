// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exact, host-local Mission Fuel projections. Source records and pass identities never
//! cross the read boundary. Personal layout, renderers and replay have no write capability.
mod paired;
use super::forum_quotes::TextCheck;
use super::session_views::{checked_epoch, displayable, reader_hash};
use super::{SqlVal, SqliteConn, VaporStore, hex_encode, normalize_device_hex16};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};
use vapor_proto::fuel_views::*;
use vapor_proto::session_views::paired::PairedSessionAudience;
use vapor_proto::session_views::{MAX_MEMBERS, opaque_id};

const INSERT_VIEW: &str = "INSERT INTO _vapor_fuel_views(id,parent,start,width,buckets,salt,receipt)
    SELECT 'f-'||lower(hex(randomblob(16))),id,?3,?4,?5,randomblob(32),'p-'||lower(hex(randomblob(16)))
    FROM _vapor_view_grants WHERE id=?1 AND host=?2 AND credential_hash IS NOT NULL
      AND (SELECT count(*) FROM (SELECT 1 FROM _vapor_fuel_views LIMIT 1024))<1024 RETURNING id,receipt";
const SELECT_VIEW: &str = "SELECT f.start,f.width,f.buckets,f.salt,g.project,f.preview
    FROM _vapor_fuel_views f CROSS JOIN _vapor_view_grants g
    WHERE f.id=?1 AND g.id=f.parent AND g.host=?2 AND
    ((?3 IS NOT NULL AND f.receipt=?3) OR (f.receipt IS NULL AND ((?4 IS NOT NULL AND f.credential_hash=?4) OR (?5 AND f.credential_hash IS NULL))))";
const SOURCES: &str = "SELECT m.id,m.revision,w.reviewed_revision,m.name,m.project_label,r.started,r.actual,s.incarnation,v.revision
    FROM _vapor_fuel_members w CROSS JOIN _vapor_fuel_views f CROSS JOIN _vapor_view_members m
    CROSS JOIN _vapor_view_sources s CROSS JOIN _vapor_fuel_births b CROSS JOIN mission_runs r
    LEFT JOIN _vapor_fuel_prices v ON v.task=r.id
    WHERE w.view=?1 AND f.id=w.view AND m.id=w.member AND m.grant_id=f.parent AND m.receipt IS NULL
      AND s.task=m.task AND s.incarnation=m.incarnation AND s.live=1 AND s.project=?2
      AND b.task=s.task AND b.incarnation=s.incarnation AND r.id=b.task AND r.host=?3 AND r.launch_claimed=1
    ORDER BY w.member LIMIT 256";

struct Bucket {
    id: String,
    digest: hmac::Context,
    measured: u128,
    known: u16,
    unknown: u16,
}

fn opaque(prefix: &str, tag: hmac::Tag) -> String {
    format!("{prefix}{}", hex_encode(&tag.as_ref()[..16]))
}

struct Projection {
    series: FuelSeries,
    members: usize,
    preview: Vec<u8>,
}

enum Access<'a> {
    Review(&'a str),
    Local(&'a str),
    Paired(&'a PairedSessionAudience),
}

fn project(
    conn: &SqliteConn,
    host: &str,
    view: &str,
    access: Access<'_>,
    check: &TextCheck<'_>,
) -> Result<Option<Projection>, String> {
    let (receipt, hash, paired) = match access {
        Access::Review(receipt) => (Some(receipt), None, false),
        Access::Local(hash) => (None, Some(hash), false),
        Access::Paired(a) => {
            if !a.valid_for_fuel() || a.host_id != host || !paired::bound(conn, view, a)? {
                return Ok(None);
            }
            (None, None, true)
        }
    };
    let config = conn.query_cached(
        SELECT_VIEW,
        &[
            view.into(),
            host.into(),
            receipt.map(str::to_owned).into(),
            hash.map(str::to_owned).into(),
            i64::from(paired).into(),
        ],
    )?;
    let Some(config) = config.first() else {
        return Ok(None);
    };
    let window = FuelWindow {
        start_secs: u64::try_from(config.get_i64(0)).map_err(|_| "invalid Fuel start")?,
        bucket_secs: u32::try_from(config.get_i64(1)).map_err(|_| "invalid Fuel interval")?,
        buckets: u8::try_from(config.get_i64(2)).map_err(|_| "invalid Fuel window")?,
    };
    let end = window.end_secs().ok_or("invalid Fuel window")?;
    let salt = config.get_blob(3);
    if salt.len() != 32 {
        return Ok(None);
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, &salt);
    let mut bins: Vec<_> = (0..window.buckets)
        .map(|i| {
            let id = opaque("m-", hmac::sign(&key, &[i]));
            let mut digest = hmac::Context::with_key(&key);
            digest.update(id.as_bytes());
            Bucket {
                id,
                digest,
                measured: 0,
                known: 0,
                unknown: 0,
            }
        })
        .collect();
    let sources = conn.query_cached(
        SOURCES,
        &[view.into(), config.get_string(4).into(), host.into()],
    )?;
    for row in &sources {
        if (receipt.is_some() && row.get_string(1) != row.get_string(2))
            || !displayable(&row.get_string(3), check)?
            || !displayable(row.get_opt_string(4).as_deref().unwrap_or(""), check)?
        {
            return Ok(None);
        }
        let started = u64::try_from(row.get_i64(5)).map_err(|_| "invalid Fuel start")?;
        if !(window.start_secs..end).contains(&started) {
            continue;
        }
        let index = (started - window.start_secs) / u64::from(window.bucket_secs);
        let bin = &mut bins[index as usize];
        // IDs and incarnations are fixed-length and stay inside this grant-keyed digest.
        // Changing row order or status alone does not change the financial source content.
        bin.digest.update(row.get_string(0).as_bytes());
        bin.digest.update(row.get_string(7).as_bytes());
        if let Some(price_revision) = row.get_opt_string(8) {
            bin.digest.update(price_revision.as_bytes());
        }
        match &row.0[6] {
            SqlVal::Int(actual) if *actual >= 0 => {
                bin.digest.update(&[1]);
                bin.digest.update(&actual.to_be_bytes());
                bin.measured += *actual as u128;
                bin.known += 1;
            }
            SqlVal::Null => {
                bin.digest.update(&[0]);
                bin.unknown += 1;
            }
            _ => return Err("invalid measured Fuel".into()),
        }
    }
    let marks = bins
        .into_iter()
        .enumerate()
        .map(|(i, bin)| FuelMark {
            id: bin.id,
            revision: opaque("v-", bin.digest.sign()),
            start_secs: window.start_secs + i as u64 * u64::from(window.bucket_secs),
            measured_microfuel: bin.measured.to_string(),
            measured_passes: bin.known,
            unpriced_passes: bin.unknown,
        })
        .collect();
    Ok(Some(Projection {
        series: FuelSeries { window, marks },
        members: sources.len(),
        preview: config.get_blob(5),
    }))
}

fn proof(series: &FuelSeries) -> Vec<u8> {
    let mut digest = Sha256::new();
    for mark in &series.marks {
        digest.update(mark.revision.as_bytes());
    }
    digest.finalize().to_vec()
}

fn ready(
    tx: &SqliteConn,
    request: &AdmitFuelWindow,
    check: &TextCheck<'_>,
) -> Result<bool, String> {
    if !opaque_id(&request.grant_id, "f-") || !opaque_id(&request.receipt, "p-") {
        return Ok(false);
    }
    let parent = tx.query_cached(
        "SELECT 1 FROM _vapor_fuel_views WHERE id=?1 AND parent=?2 AND receipt=?3",
        &[
            request.grant_id.as_str().into(),
            request.sessions_grant_id.as_str().into(),
            request.receipt.as_str().into(),
        ],
    )?;
    if parent.is_empty() {
        return Ok(false);
    }
    let Some(p) = project(
        tx,
        &request.host_id,
        &request.grant_id,
        Access::Review(&request.receipt),
        check,
    )?
    else {
        return Ok(false);
    };
    let expected = tx.query_cached(
        "SELECT count(*) FROM _vapor_fuel_members WHERE view=?1",
        &[request.grant_id.as_str().into()],
    )?[0]
        .get_u64(0) as usize;
    if expected == 0
        || expected > MAX_MEMBERS
        || p.members != expected
        || proof(&p.series) != p.preview
    {
        return Ok(false);
    }
    Ok(true)
}

impl VaporStore {
    pub fn prepare_fuel_window(
        &self,
        review: &ReviewFuelWindow,
        check: &TextCheck<'_>,
    ) -> Result<Option<PreparedFuelWindow>, String> {
        self.prepare_fuel(review, None, check)
    }

    fn prepare_fuel(
        &self,
        review: &ReviewFuelWindow,
        target: Option<&PairedSessionAudience>,
        check: &TextCheck<'_>,
    ) -> Result<Option<PreparedFuelWindow>, String> {
        if !review.valid() {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&review.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(None);
            }
            let window = review.window;
            let created = tx.query_cached(
                INSERT_VIEW,
                &[
                    review.sessions_grant_id.as_str().into(),
                    review.host_id.as_str().into(),
                    (window.start_secs as i64).into(),
                    i64::from(window.bucket_secs).into(),
                    i64::from(window.buckets).into(),
                ],
            )?;
            let Some(created) = created.first() else {
                return Ok(None);
            };
            let id = created.get_string(0);
            let receipt = created.get_string(1);
            if let Some(target) = target {
                paired::bind(tx, &id, target)?;
            }
            for row in &review.rows {
                tx.execute_cached(
                    "INSERT INTO _vapor_fuel_members VALUES(?1,?2,?3)",
                    &[
                        id.as_str().into(),
                        row.id.as_str().into(),
                        row.revision.as_str().into(),
                    ],
                )?;
            }
            let projected = project(tx, &review.host_id, &id, Access::Review(&receipt), check)?;
            let Some(p) = projected.filter(|p| p.members == review.rows.len()) else {
                tx.execute_cached("DELETE FROM _vapor_fuel_views WHERE id=?1", &[id.into()])?;
                return Ok(None);
            };
            tx.execute_cached(
                "UPDATE _vapor_fuel_views SET preview=?2 WHERE id=?1",
                &[id.as_str().into(), proof(&p.series).into()],
            )?;
            Ok(Some(PreparedFuelWindow {
                grant_id: id,
                receipt,
                series: p.series,
            }))
        })
    }

    pub fn admit_fuel_window(
        &self,
        request: &AdmitFuelWindow,
        check: &TextCheck<'_>,
    ) -> Result<Option<FuelViewProfile>, String> {
        if !opaque_id(&request.grant_id, "f-") || !opaque_id(&request.receipt, "p-") {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(None);
            }
            let grant = request.grant_id.as_str();
            let paired = tx.query_cached("SELECT 1 FROM _vapor_fuel_paired WHERE view=?1", &[grant.into()])?;
            if !paired.is_empty() || !ready(tx,request,check)? {return Ok(None);}
            let mut random = [0; 32];
            SystemRandom::new().fill(&mut random).map_err(|_| "Fuel credential unavailable")?;
            let credential = format!("vapor-fuel-{}", hex_encode(&random));
            tx.execute_cached(
                "UPDATE _vapor_fuel_views SET receipt=NULL,preview=NULL,credential_hash=?2 WHERE id=?1",
                &[grant.into(), reader_hash(&credential).into()],
            )?;
            Ok(Some(FuelViewProfile {
                version: 1,
                host_id: request.host_id.clone(),
                grant_id: request.grant_id.clone(),
                credential,
            }))
        })
    }

    pub fn read_fuel_window(
        &self,
        request: &ReadFuelWindow,
        token: &str,
        check: &TextCheck<'_>,
    ) -> Result<Option<FuelSeries>, String> {
        if !fuel_credential(token) || !opaque_id(&request.grant_id, "f-") {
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
            Access::Local(&reader_hash(token)),
            check,
        )?
        .map(|p| p.series))
    }

    /// Resolve one source for a host-authenticated Field or effect operation. Callers
    /// must authorize that operation and its current recipient independently. This is
    /// an in-process store primitive. No device endpoint accepts a citation as authority.
    pub fn resolve_reviewed_fuel_mark(
        &self,
        reference: &FuelMarkReference,
        check: &TextCheck<'_>,
    ) -> Result<Option<ResolvedFuelMark>, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _snapshot = db.conn.read_snapshot()?;
        resolve_mark_in_snapshot(&db.conn, db.clock.device_hex16(), reference, check)
    }

    pub fn revoke_fuel_window(&self, request: &RevokeFuelWindow) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(false);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(false);
            }
            let removed = tx.execute_cached(
                "DELETE FROM _vapor_fuel_views WHERE id=?1 AND parent IN
                 (SELECT id FROM _vapor_view_grants WHERE id=_vapor_fuel_views.parent AND host=?2)",
                &[
                    request.grant_id.as_str().into(),
                    request.host_id.as_str().into(),
                ],
            )?;
            Ok(removed == 1)
        })
    }
}

/// Use the caller's read or effect transaction so checking a mark and committing
/// an approved effect observe one host state. The device comes from the store clock.
pub(super) fn resolve_mark_in_snapshot(
    conn: &SqliteConn,
    device: &str,
    reference: &FuelMarkReference,
    check: &TextCheck<'_>,
) -> Result<Option<ResolvedFuelMark>, String> {
    if !opaque_id(&reference.grant_id, "f-")
        || !opaque_id(&reference.mark_id, "m-")
        || !opaque_id(&reference.revision, "v-")
    {
        return Ok(None);
    }
    if normalize_device_hex16(&reference.host_id) != device {
        return Ok(None);
    }
    if !checked_epoch(conn)? {
        return Ok(None);
    }
    let row = conn.query_cached(
            "SELECT f.credential_hash FROM _vapor_fuel_views f JOIN _vapor_view_grants g ON g.id=f.parent
             WHERE f.id=?1 AND g.host=?2 AND g.project=?3 AND f.receipt IS NULL AND f.credential_hash IS NOT NULL",
            &[reference.grant_id.as_str().into(), reference.host_id.as_str().into(), reference.project.as_str().into()],
        )?;
    let Some(grant) = row.first() else {
        return Ok(None);
    };
    let Some(p) = project(
        conn,
        &reference.host_id,
        &reference.grant_id,
        Access::Local(&grant.get_string(0)),
        check,
    )?
    else {
        return Ok(None);
    };
    let width = u64::from(p.series.window.bucket_secs);
    Ok(p.series
        .marks
        .into_iter()
        .find(|m| m.id == reference.mark_id && m.revision == reference.revision)
        .map(|mark| ResolvedFuelMark {
            end_secs: mark.start_secs + width,
            mark,
        }))
}
