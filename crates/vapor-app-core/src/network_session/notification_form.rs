// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure, host-authorized record and submission admission for the Mac and paired phone form.
use super::{SurfaceError, invalid};
use vapor_notify::form::{self, Submission};

#[uniffi::export]
pub fn notification_form_record(id: String, record: Vec<u8>) -> Result<Vec<u8>, SurfaceError> {
    let r = form::detail(&id, &record).map_err(invalid)?;
    serde_json::to_vec(&r).map_err(|_| invalid(form::UNAVAILABLE))
}

#[uniffi::export]
pub fn notification_form_answer(
    host_id: String,
    id: String,
    record: Vec<u8>,
    submission: Vec<u8>,
    surface: String,
) -> Result<Vec<u8>, SurfaceError> {
    let r = form::detail(&id, &record).map_err(invalid)?;
    let s = Submission::decode(&submission).map_err(invalid)?;
    if !matches!(surface.as_str(), "mac" | "ios") || s.host_id != host_id || !s.admits(&r, &surface)
    {
        return Err(invalid(form::UNAVAILABLE));
    }
    serde_json::to_vec(&s).map_err(|_| invalid(form::UNAVAILABLE))
}
