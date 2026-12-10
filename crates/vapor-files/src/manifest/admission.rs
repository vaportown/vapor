// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::fmt;

const DEVICE_BYTES: u64 = 2 << 30;
const ACTOR_BYTES: u64 = 500 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionLimit {
    Device,
    Actor,
}

impl fmt::Display for AdmissionLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Device => "this device reached its daily 2 GiB file admission allowance",
            Self::Actor => {
                "this session or agent reached its daily 500 MiB file admission allowance"
            }
        })
    }
}

impl std::error::Error for AdmissionLimit {}

/// The writer supplies the authenticated actor, host and clock. Only the exact
/// local person has no separate actor limit; its bytes count toward the host.
pub fn check_admission(
    db: &Connection,
    id: &FileId,
    bytes: u64,
    actor: &str,
    host: &str,
    now: i64,
) -> io::Result<()> {
    label(actor)?;
    label(host)?;
    if now < 0 {
        return Err(invalid("negative admission timestamp"));
    }
    // A single SELECT puts the receipt and sums in one snapshot for preflight.
    let (receipt, device_bytes, actor_bytes) = db.query_row(
        "SELECT (SELECT bytes FROM file_admission WHERE day=?1 AND host=?2 AND actor=?3 AND file_id=?4),
            COALESCE((SELECT SUM(bytes) FROM file_admission WHERE day=?1 AND host=?2),0),
            COALESCE((SELECT SUM(bytes) FROM file_admission WHERE day=?1 AND actor=?3),0)",
        params![now / 86_400, host, actor, id.as_str()],
        |row| Ok((row.get::<_,Option<i64>>(0)?, unsigned(row,1)?, unsigned(row,2)?)),
    ).map_err(sql)?;
    if let Some(receipt) = receipt {
        return if u64::try_from(receipt).ok() == Some(bytes) {
            Ok(())
        } else {
            Err(conflict("file size differs from its admission receipt"))
        };
    }
    let limit = if bytes > DEVICE_BYTES.saturating_sub(device_bytes) {
        Some(AdmissionLimit::Device)
    } else if actor != "person" && bytes > ACTOR_BYTES.saturating_sub(actor_bytes) {
        Some(AdmissionLimit::Actor)
    } else {
        None
    };
    if let Some(limit) = limit {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, limit));
    }
    Ok(())
}

pub(super) fn record(db: &Connection, file: &NewFile<'_>) -> io::Result<()> {
    db.execute(
        "INSERT INTO file_admission(day,host,actor,file_id,bytes) VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(day,host,actor,file_id) DO NOTHING",
        params![
            file.made_at / 86_400,
            file.origin,
            file.made_by,
            file.id.as_str(),
            file.bytes as i64
        ],
    )
    .map_err(sql)?;
    Ok(())
}
