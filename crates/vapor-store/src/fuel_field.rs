// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A device-local Field citation. Preparing it keeps the comment in volatile memory.
//! Reading or confirming the citation resolves its original mark in the same snapshot.
pub mod wire;

use super::forum_quotes::{
    FieldKind, QuoteSurface, TextCheck, valid_field_id, valid_project, valid_request_id,
};
use super::fuel_views::resolve_mark_in_snapshot;
use super::session_views::{checked_epoch, reader_hash};
use super::{SqliteConn, StoreInner, VaporStore, normalize_device_hex16, scrub_text_secrets};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use vapor_proto::fuel_views::{FuelMark, FuelMarkReference, ResolvedFuelMark};
use vapor_proto::session_views::opaque_id;

const MAX_PREVIEWS: usize = 64;
const LIFETIME: Duration = Duration::from_secs(600);
const PAGE: usize = 8;
const PAGE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelSelection {
    pub request_id: String,
    pub source: FuelMarkReference,
    pub comment: String,
    pub surface: QuoteSurface,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FuelPreview {
    pub request_id: String,
    pub receipt: String,
    pub mark: FuelMark,
    pub end_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldFuelState {
    Prepared,
    Saved,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FieldFuelRow")]
pub struct FieldFuelItem {
    #[serde(flatten)]
    pub selection: FieldFuelSelection,
    pub mark: FuelMark,
    pub end_secs: u64,
}

// The wire row is flat. Deserializing via a flattened selection would silently
// drop keys outside that selection, even when the selection denies unknown fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldFuelRow {
    request_id: String,
    source: FuelMarkReference,
    comment: String,
    surface: QuoteSurface,
    mark: FuelMark,
    end_secs: u64,
}

impl From<FieldFuelRow> for FieldFuelItem {
    fn from(row: FieldFuelRow) -> Self {
        Self {
            selection: FieldFuelSelection {
                request_id: row.request_id,
                source: row.source,
                comment: row.comment,
                surface: row.surface,
            },
            mark: row.mark,
            end_secs: row.end_secs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelPage {
    pub items: Vec<FieldFuelItem>,
    pub next_before: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelSearch {
    pub host_id: String,
    pub project: String,
    #[serde(default)]
    pub q: String,
    pub before: Option<i64>,
    pub origin_session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelKey {
    pub host_id: String,
    pub request_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveFieldFuel {
    pub host_id: String,
    pub request_id: String,
    pub receipt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelStatus {
    pub state: FieldFuelState,
}

impl FieldFuelKey {
    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id) && valid_request_id(&self.request_id)
    }
}
impl SaveFieldFuel {
    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id)
            && valid_request_id(&self.request_id)
            && opaque_id(&self.receipt, "p-")
    }
}
impl FieldFuelSearch {
    fn normalized_term(&self) -> String {
        self.q.trim().to_lowercase()
    }

    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id)
            && valid_project(&self.project)
            && self.q.len() <= 256
            && self.before.is_none_or(|v| v > 0)
            && self
                .origin_session_id
                .as_ref()
                .is_none_or(|v| valid_field_id(v))
    }
}

impl FieldFuelItem {
    // The host and its clients apply the same literal filter to each saved point.
    fn matches_term(&self, term: &str) -> Result<bool, &'static str> {
        let fuel = self
            .mark
            .measured_microfuel
            .parse::<u128>()
            .map_err(|_| "Invalid Fuel")?;
        Ok(term.is_empty()
            || self.selection.comment.to_lowercase().contains(term)
            || format!("{}.{:06} fuel", fuel / 1_000_000, fuel % 1_000_000).contains(term))
    }
}

pub(super) struct Preview {
    selection: FieldFuelSelection,
    receipt: String,
    expires: Instant,
}
pub(super) type Previews = HashMap<String, Preview>;

fn digest(host: &str, id: &str) -> String {
    reader_hash(&format!("vapor.field.fuel.v1\0{host}\0{id}"))
}
fn forgotten(conn: &SqliteConn, key: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM _vapor_field_fuel_forgotten WHERE request_digest=?1",
            &[key.into()],
        )?
        .is_empty())
}
fn saved(conn: &SqliteConn, key: &str) -> Result<Option<(FieldFuelSelection, String)>, String> {
    let rows = conn.query_cached("SELECT selection,receipt_hash FROM _vapor_field_fuel WHERE request_digest=?1 AND length(CAST(selection AS BLOB))<=16384",&[key.into()])?;
    rows.first()
        .map(|row| {
            Ok((
                row.json(0).map_err(|_| "Invalid Field citation")?,
                row.get_string(1),
            ))
        })
        .transpose()
}

impl FieldFuelSelection {
    pub fn valid(&self) -> bool {
        let s = &self.source;
        valid_request_id(&self.request_id)
            && valid_field_id(&s.host_id)
            && valid_project(&s.project)
            && opaque_id(&s.grant_id, "f-")
            && opaque_id(&s.mark_id, "m-")
            && opaque_id(&s.revision, "v-")
            && self.comment.len() <= 4096
            && !self.comment.contains('\0')
            && scrub_text_secrets(&self.comment).1 == 0
            && self.surface.revision > 0
            && [
                &self.surface.instance_id,
                &self.surface.view_id,
                &self.surface.component_id,
            ]
            .into_iter()
            .all(|v| vapor_proto::valid_forum_post_id(v))
            && self
                .surface
                .field
                .as_ref()
                .is_none_or(|v| valid_field_id(&v.id))
    }

    fn resolve(
        &self,
        conn: &SqliteConn,
        device: &str,
        check: &TextCheck<'_>,
    ) -> Result<Option<ResolvedFuelMark>, String> {
        if !self.valid() {
            return Ok(None);
        }
        // Check the individual strings as well as their JSON encoding. Escaping must
        // never hide a blocked string from the current person's retention policy.
        let wire = serde_json::to_string(self).map_err(|_| "Invalid Field selection")?;
        if wire.len() > 16 * 1024 {
            return Ok(None);
        }
        for text in [
            &self.comment,
            &self.source.host_id,
            &self.source.project,
            &self.source.grant_id,
            &self.source.mark_id,
            &self.source.revision,
            &self.surface.view_id,
            &self.surface.instance_id,
            &self.surface.component_id,
            &self.request_id,
            &wire,
        ] {
            if !check(text)? {
                return Ok(None);
            }
        }
        if let Some(field) = &self.surface.field
            && !check(&field.id)?
        {
            return Ok(None);
        }
        let Some(resolved) = resolve_mark_in_snapshot(conn, device, &self.source, check)? else {
            return Ok(None);
        };
        if !check(&resolved.mark.measured_microfuel)?
            || !check(&serde_json::to_string(&resolved.mark).map_err(|_| "Invalid Fuel mark")?)?
        {
            return Ok(None);
        }
        Ok(Some(resolved))
    }
}

impl VaporStore {
    /// A second prepare of the same request returns the same preview. A changed
    /// comment, source or presentation needs a new request and person decision.
    pub fn prepare_field_fuel(
        &self,
        selection: FieldFuelSelection,
        check: &TextCheck<'_>,
    ) -> Result<Option<FuelPreview>, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let StoreInner {
            conn,
            clock,
            fuel_previews,
            ..
        } = &mut *guard;
        let now = Instant::now();
        fuel_previews.retain(|_, p| p.expires > now);
        let key = digest(&selection.source.host_id, &selection.request_id);
        let _snapshot = conn.read_snapshot()?;
        if forgotten(conn, &key)? || saved(conn, &key)?.is_some() {
            return Ok(None);
        }
        let Some(resolved) = selection.resolve(conn, clock.device_hex16(), check)? else {
            return Ok(None);
        };
        let receipt = if let Some(prior) = fuel_previews.get(&key) {
            if prior.selection != selection {
                return Ok(None);
            }
            prior.receipt.clone()
        } else {
            if fuel_previews.len() >= MAX_PREVIEWS {
                return Ok(None);
            }
            let id = conn.query_cached("SELECT 'p-' || lower(hex(randomblob(16)))", &[])?[0]
                .get_string(0);
            fuel_previews.insert(
                key,
                Preview {
                    selection: selection.clone(),
                    receipt: id.clone(),
                    expires: now + LIFETIME,
                },
            );
            id
        };
        Ok(Some(FuelPreview {
            request_id: selection.request_id,
            receipt,
            mark: resolved.mark,
            end_secs: resolved.end_secs,
        }))
    }

    /// A receipt is necessary only to commit. A status read can never create a row.
    pub fn field_fuel_state(
        &self,
        host: &str,
        id: &str,
        receipt: Option<&str>,
        check: &TextCheck<'_>,
    ) -> Result<FieldFuelState, String> {
        use FieldFuelState::*;
        if !valid_request_id(id) || receipt.is_some_and(|r| !opaque_id(r, "p-")) {
            return Ok(Unavailable);
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let StoreInner {
            conn,
            clock,
            fuel_previews,
            ..
        } = &mut *guard;
        if normalize_device_hex16(host) != clock.device_hex16() {
            return Ok(Unavailable);
        }
        let key = digest(host, id);
        fuel_previews.retain(|_, p| p.expires > Instant::now());
        let pending = fuel_previews.get(&key);
        let resolve_state = |tx: &SqliteConn| {
            if forgotten(tx, &key)? {
                return Ok(Unavailable);
            }
            if let Some((selection, hash)) = saved(tx, &key)? {
                return Ok(
                    if receipt.is_none_or(|r| reader_hash(r) == hash)
                        && selection.source.host_id == host
                        && selection.request_id == id
                        && selection
                            .resolve(tx, clock.device_hex16(), check)?
                            .is_some()
                    {
                        Saved
                    } else {
                        Unavailable
                    },
                );
            }
            let Some(p) = pending else {
                return Ok(Unavailable);
            };
            if receipt.is_some_and(|r| p.receipt != r)
                || p.selection
                    .resolve(tx, clock.device_hex16(), check)?
                    .is_none()
            {
                return Ok(Unavailable);
            }
            if receipt.is_none() {
                return Ok(Prepared);
            }
            if p.expires <= Instant::now() {
                return Ok(Unavailable);
            }
            let s = &p.selection;
            let origin = s
                .surface
                .field
                .as_ref()
                .filter(|f| f.kind == FieldKind::Session)
                .map(|f| f.id.clone());
            let json = serde_json::to_string(s).map_err(|_| "Invalid Field selection")?;
            tx.execute_cached("INSERT INTO _vapor_field_fuel(request_digest,receipt_hash,host,project,origin_session,grant_id,selection) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                &[key.as_str().into(),reader_hash(&p.receipt).into(),host.into(),s.source.project.as_str().into(),origin.into(),s.source.grant_id.as_str().into(),json.into()])?;
            Ok(Saved)
        };
        let state = if receipt.is_some() {
            conn.with_tx(resolve_state)?
        } else {
            let _snapshot = conn.read_snapshot()?;
            resolve_state(conn)?
        };
        if state == Saved {
            fuel_previews.remove(&key);
        }
        Ok(state)
    }

    pub fn forget_field_fuel(&self, host: &str, id: &str) -> Result<bool, String> {
        if !valid_request_id(id) {
            return Ok(false);
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(host) != guard.clock.device_hex16() {
            return Ok(false);
        }
        let key = digest(host, id);
        let forgotten = guard.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(false);
            }
            tx.execute_cached(
                "DELETE FROM _vapor_field_fuel WHERE request_digest=?1",
                &[key.as_str().into()],
            )?;
            tx.execute_cached(
                "INSERT OR IGNORE INTO _vapor_field_fuel_forgotten VALUES(?1)",
                &[key.as_str().into()],
            )?;
            Ok(true)
        })?;
        if forgotten {
            guard.fuel_previews.remove(&key);
        }
        Ok(forgotten)
    }

    pub fn search_field_fuel(
        &self,
        request: &FieldFuelSearch,
        check: &TextCheck<'_>,
    ) -> Result<Option<FieldFuelPage>, String> {
        if !request.valid() {
            return Ok(None);
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != guard.clock.device_hex16() {
            return Ok(None);
        }
        let conn = &guard.conn;
        let _snapshot = conn.read_snapshot()?;
        if !checked_epoch(conn)? {
            return Ok(None);
        }
        let mut args = vec![
            request.host_id.as_str().into(),
            request.project.as_str().into(),
            request.before.unwrap_or(i64::MAX).into(),
        ];
        let origin = if let Some(id) = &request.origin_session_id {
            args.push(id.as_str().into());
            " AND origin_session=?4"
        } else {
            ""
        };
        let rows=conn.query_cached(&format!("SELECT seq,selection FROM _vapor_field_fuel WHERE host=?1 AND project=?2 AND seq<?3 {origin} AND length(CAST(selection AS BLOB))<=16384 ORDER BY seq DESC LIMIT 9"), &args)?;
        let mut page = FieldFuelPage::default();
        if rows.len() > PAGE {
            page.next_before = Some(rows[PAGE - 1].get_i64(0));
        }
        let term = request.normalized_term();
        let mut bytes = 64; // Page envelope, cursor and item separators.
        for row in rows.into_iter().take(PAGE) {
            let selection: FieldFuelSelection =
                row.json(1).map_err(|_| "Invalid Field citation")?;
            if selection.source.project != request.project
                || selection.source.host_id != request.host_id
            {
                continue;
            }
            let Some(mark) = selection.resolve(conn, guard.clock.device_hex16(), check)? else {
                continue;
            };
            let item = FieldFuelItem {
                selection,
                mark: mark.mark,
                end_secs: mark.end_secs,
            };
            if !item.matches_term(&term)? {
                continue;
            }
            bytes += serde_json::to_vec(&item)
                .map_err(|_| "Invalid Field citation")?
                .len()
                + 1;
            if bytes > PAGE_BYTES {
                page.next_before = Some(row.get_i64(0).saturating_add(1));
                break;
            }
            page.items.push(item);
        }
        Ok(Some(page))
    }
}
