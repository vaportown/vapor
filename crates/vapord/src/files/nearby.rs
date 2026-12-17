// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local, person-only source for one block in a nearby preview. The native
//! app owns the one-file invitation and checks the connected peer before
//! and after each call. An ID or session credential is never a read grant.

use super::*;
use sha2::{Digest, Sha256};
use vapor_files::{
    Placement, open_for_import,
    preview::{BLOCK_BYTES, MAX_BYTES, PreviewKind},
};
use vapor_os::{import_file::file_version, secrets::Zeroizing};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    host: String,
    task: String,
    session: String,
    provider: vapor_proto::ProviderKind,
    created_at_secs: u64,
    file: FileId,
    sha256: String,
    mime: String,
    bytes: u64,
    #[serde(default, deserialize_with = "block")]
    index: Option<usize>,
}

fn block<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<usize>, D::Error> {
    usize::deserialize(input).map(Some)
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

impl Selection {
    fn current(&self, state: &DaemonState, service: &Service) -> io::Result<manifest::FileMeta> {
        if state.host_id().0 != self.host
            || Caller::live_record(state, &self.session).as_deref() != Some(&self.task)
            || !state.get_task(&self.task).is_some_and(|t| {
                t.provider == self.provider && t.created_at_secs == self.created_at_secs
            })
        {
            return Err(denied());
        }
        let tx = service.db.unchecked_transaction().map_err(service::sql)?;
        Caller::Session {
            record: self.task.clone(),
            wrapper: self.session.clone(),
        }
        .confirm(&tx, &self.host)?;
        let row = named(&tx, &self.file)?;
        if row.origin != self.host
            || row.trash.is_some()
            || row.placement == Placement::OriginOnly
            || row.bytes != self.bytes
            || row.mime != self.mime
            || row.sha256 != self.sha256
            || has_uncleared_hold(&tx, &self.file)?
            || !session_may_see(&tx, &row, &self.task)?
        {
            return Err(denied());
        }
        tx.commit().map_err(service::sql)?;
        Ok(row)
    }

    fn snapshot(&self, state: &DaemonState, service: &Service) -> io::Result<Vec<u8>> {
        if !(1..=MAX_BYTES).contains(&self.bytes)
            || self
                .index
                .is_some_and(|i| i >= (self.bytes as usize).div_ceil(BLOCK_BYTES))
        {
            return Err(denied());
        }
        let row = self.current(state, service)?;
        let kind = PreviewKind::for_file(&row).ok_or_else(denied)?;
        let (_, path) = service.library.read(&row)?;
        let version = file_version(&path, MAX_BYTES)?;
        let mut snapshot = Zeroizing::new(Vec::with_capacity(self.bytes as usize));
        open_for_import(&path, MAX_BYTES)?.write_to(&mut *snapshot)?;
        if snapshot.len() as u64 != self.bytes
            || format!("{:x}", Sha256::digest(&snapshot[..])) != self.sha256
            || kind.screen(&row.name, &snapshot)?.is_some()
            || file_version(&path, MAX_BYTES)? != version
        {
            return Err(denied());
        }
        let current = self.current(state, service)?;
        if current.name != row.name || current.kind != row.kind || current.made_at != row.made_at {
            return Err(denied());
        }
        let Some(index) = self.index else {
            return Ok(Vec::new());
        };
        let start = index * BLOCK_BYTES;
        Ok(snapshot[start..snapshot.len().min(start + BLOCK_BYTES)].to_vec())
    }
}

// spec[impl files.preview.host-reference]
// spec[impl files.preview.secret-held]
pub(super) async fn read(
    State(state): State<DaemonState>,
    Extension(caller): Extension<Caller>,
    body: Result<Json<Selection>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, HttpError> {
    if !matches!(caller, Caller::Person) {
        return Err(failure(denied()));
    }
    let Json(selection) =
        body.map_err(|_| error(StatusCode::BAD_REQUEST, "invalid preview selection"))?;
    let bytes = run(state, move |s, state| selection.snapshot(state, s)).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}
