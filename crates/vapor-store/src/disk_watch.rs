// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local disk watch and one notification per low-space incident.

use crate::VaporStore;
use crate::notifications::{self, Write};
use crate::sqlite_ffi::SqliteConn;
use serde::{Deserialize, Serialize};
use vapor_notify::Content;

pub const KEY: &str = "shepherd/disk";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    /// A fresh ID on each enable, even at the same path with the same settings.
    pub generation: String,
    pub directory: String,
    pub identity: (u64, u64),
    pub reserve: u64,
    pub recover: u64,
    pub low_since_ms: Option<u64>,
}

fn read(db: &SqliteConn) -> Result<Option<Watch>, String> {
    db.query("SELECT watch FROM disk_watch WHERE slot=1", &[])?
        .first()
        .map(|row| serde_json::from_str(&row.get_string(0)).map_err(|e| e.to_string()))
        .transpose()
}

impl VaporStore {
    pub fn disk_watch(&self) -> Result<Option<Watch>, String> {
        read(&self.lock().conn)
    }

    /// Return false when a reading was superseded. A dismissed notification
    /// stays dismissed until a recovery clears low_since_ms, even on restart.
    pub fn set_disk_watch(
        &self,
        w: Write<'_>,
        expected: Option<&Watch>,
        next: Option<&Watch>,
        warning: Option<Content>,
    ) -> Result<bool, String> {
        self.lock().conn.with_tx(|db| {
            if read(db)?.as_ref() != expected {
                return Ok(false);
            }
            if let Some(next) = next {
                let json = serde_json::to_string(next).map_err(|e| e.to_string())?;
                db.execute(
                    "INSERT OR REPLACE INTO disk_watch(slot,watch) VALUES(1,?1)",
                    &[json.into()],
                )?;
            } else {
                db.execute("DELETE FROM disk_watch WHERE slot=1", &[])?;
            }
            let was_low = expected.and_then(|w| w.low_since_ms).is_some();
            let low = next.and_then(|w| w.low_since_ms).is_some();
            if low && !was_low {
                let content = warning.ok_or("missing disk warning")?;
                content.check().map_err(|why| format!("{why:?}"))?;
                notifications::open_in(db, &w, &notifications::fresh_id()?, KEY, content)?;
            } else if was_low && !low {
                notifications::clear_in(db, &w, KEY)?;
            }
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_events::{Timestamp, Trust};

    fn write() -> Write<'static> {
        Write {
            host: "here",
            request_id: None,
            writer: "",
            trust: Trust::Internal,
            now: Timestamp::from_millis(2000),
        }
    }

    #[test]
    fn a_partial_warning_rolls_back_and_a_late_reading_cannot_restore_a_paused_watch() {
        let db = VaporStore::open_in_memory("here").unwrap();
        let watch = Watch {
            generation: "first".into(),
            directory: "/tmp".into(),
            identity: (5, 2),
            reserve: 30,
            recover: 40,
            low_since_ms: None,
        };
        let low = Watch {
            low_since_ms: Some(10),
            ..watch.clone()
        };
        assert!(
            db.set_disk_watch(write(), None, Some(&watch), None)
                .unwrap()
        );
        assert!(
            db.set_disk_watch(write(), Some(&watch), Some(&low), None)
                .is_err()
        );
        assert_eq!(db.disk_watch().unwrap(), Some(watch.clone()));
        assert!(
            db.set_disk_watch(write(), Some(&watch), None, None)
                .unwrap()
        );
        let replacement = Watch {
            generation: "second".into(),
            ..watch.clone()
        };
        assert!(
            db.set_disk_watch(write(), None, Some(&replacement), None)
                .unwrap()
        );
        assert!(
            !db.set_disk_watch(write(), Some(&watch), Some(&low), None)
                .unwrap()
        );
        assert_eq!(db.disk_watch().unwrap(), Some(replacement));
        assert!(db.unresolved_notification(KEY).unwrap().is_none());
    }
}
