// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Completed, explicitly saved transcripts. Private reads never join shared
//! tab data, the event log, synchronization, or search documents.
use super::{
    VaporStore,
    sqlite_ffi::{SqlVal, SqliteConn},
};
use serde::{Deserialize, Serialize};
use vapor_proto::panel::{Kind, Subject};

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Meeting {
    pub subject: Subject,
    pub id: String,
    pub title: String,
    pub source: String,
    pub started_at: Option<u64>,
    pub duration_secs: Option<u64>,
    pub transcript: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SavedMeeting {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    #[serde(flatten)]
    pub meeting: Meeting,
    pub created_at: u64,
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            }
        })
}

impl Meeting {
    pub fn valid(&self) -> bool {
        self.subject.valid()
            && self.subject.kind == Kind::Session
            && valid_id(&self.id)
            && !self.title.is_empty()
            && self.title.trim() == self.title
            && self.title.chars().count() <= 128
            && !self.title.chars().any(|c| {
                c.is_control() || matches!(c, '\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            && self.transcript.len() <= 1024 * 1024
            && !self.transcript.trim().is_empty()
            && !self
                .transcript
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
            && matches!(self.source.as_str(), "mac" | "ios" | "menu" | "terminal")
            && self.started_at.is_none_or(|s| s < 253_402_300_800)
            && self.duration_secs.is_none_or(|s| s <= 604800)
    }
}

fn key(s: &Subject, id: &str) -> Result<[SqlVal; 3], String> {
    if !s.valid() || s.kind != Kind::Session || !valid_id(id) {
        return Err("invalid".into());
    }
    Ok([s.host_id.as_str().into(), s.id.as_str().into(), id.into()])
}

fn read(db: &SqliteConn, s: &Subject, id: &str) -> Result<Option<SavedMeeting>, String> {
    let rows = db.query(
        "SELECT metadata,transcript FROM meeting_notes WHERE host=?1 AND session=?2 AND id=?3",
        &key(s, id)?,
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let mut saved = row.json::<SavedMeeting>(0).map_err(|_| "storage")?;
    saved.meeting.transcript = row.get_string(1);
    if saved.meeting.id != id || saved.meeting.subject != *s || !saved.meeting.valid() {
        return Err("storage".into());
    }
    Ok(Some(saved))
}

impl VaporStore {
    fn notes_tx<T>(
        &self,
        action: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.conn.with_tx(|db| {
            db.exec_batch(
                "CREATE TABLE IF NOT EXISTS meeting_notes (
                host TEXT NOT NULL,session TEXT NOT NULL,id TEXT NOT NULL,
                created INTEGER NOT NULL,metadata TEXT NOT NULL,transcript TEXT NOT NULL,
                PRIMARY KEY(host,session,id))",
            )?;
            action(db)
        })
    }

    // spec[impl app.notes.save]
    pub fn save_meeting(&self, meeting: Meeting, now: u64) -> Result<SavedMeeting, String> {
        self.save_note(meeting, now, false).map(|(saved, _)| saved)
    }

    /// Only the first confirmed insert can contribute to automatic saving.
    /// An identical retry returns its previous receipt across consent changes.
    pub fn save_note(
        &self,
        mut meeting: Meeting,
        now: u64,
        personal: bool,
    ) -> Result<(SavedMeeting, bool), String> {
        if !meeting.valid() || now > i64::MAX as u64 {
            return Err("invalid".into());
        }
        self.notes_tx(move |db| {
            if let Some(saved) = read(db, &meeting.subject, &meeting.id)? {
                return if saved.meeting == meeting && saved.personal == personal {
                    Ok((saved, false))
                } else {
                    Err("conflict".into())
                };
            }
            let [host, session, id] = key(&meeting.subject, &meeting.id)?;
            let transcript = std::mem::take(&mut meeting.transcript);
            let mut saved = SavedMeeting {
                personal,
                meeting,
                created_at: now,
            };
            let metadata = serde_json::to_string(&saved).map_err(|_| "invalid")?;
            db.execute(
                "INSERT INTO meeting_notes(host,session,id,created,metadata,transcript)
                         VALUES(?1,?2,?3,?4,?5,?6)",
                &[
                    host,
                    session,
                    id,
                    now.into(),
                    metadata.into(),
                    transcript.as_str().into(),
                ],
            )?;
            saved.meeting.transcript = transcript;
            Ok((saved, true))
        })
    }

    pub fn read_meeting(&self, s: &Subject, id: &str) -> Result<Option<SavedMeeting>, String> {
        self.notes_tx(|db| read(db, s, id))
    }

    pub fn meetings(&self, s: &Subject, offset: u64) -> Result<Vec<SavedMeeting>, String> {
        if !s.valid() || s.kind != Kind::Session {
            return Err("invalid".into());
        }
        self.meeting_page(&s.host_id, Some(&s.id), offset)
    }

    /// Metadata only. The local person can find the original subject even
    /// when the conversation has been removed from the session index.
    // spec[impl writing.meeting.recovery]
    pub fn meeting_library(&self, host: &str, offset: u64) -> Result<Vec<SavedMeeting>, String> {
        self.meeting_page(host, None, offset)
    }

    fn meeting_page(
        &self,
        host: &str,
        session: Option<&str>,
        offset: u64,
    ) -> Result<Vec<SavedMeeting>, String> {
        if host.is_empty() || host.len() > 256 || offset > i64::MAX as u64 {
            return Err("invalid".into());
        }
        self.notes_tx(|db| {
            let rows = match session {
                Some(id) => db.query(
                    "SELECT metadata, session, id, created FROM meeting_notes WHERE host=?1 AND session=?2
                           ORDER BY created DESC,id LIMIT 100 OFFSET ?3",
                    &[host.into(), id.into(), offset.into()],
                )?,
                None => db.query(
                    "SELECT metadata, session, id, created FROM meeting_notes WHERE host=?1
                           ORDER BY created DESC,session,id LIMIT 100 OFFSET ?2",
                    &[host.into(), offset.into()],
                )?,
            };
            rows.iter()
                .map(|row| {
                    let note = row.json::<SavedMeeting>(0).map_err(|_| "storage")?;
                    let subject = &note.meeting.subject;
                    if !subject.valid()
                        || subject.kind != Kind::Session
                        || subject.host_id != host
                        || subject.id != row.get_string(1)
                        || note.meeting.id != row.get_string(2)
                        || !valid_id(&note.meeting.id)
                        || i64::try_from(note.created_at).ok() != Some(row.get_i64(3))
                        || !note.meeting.transcript.is_empty()
                    {
                        return Err("storage".into());
                    }
                    Ok(note)
                })
                .collect()
        })
    }

    pub fn forget_meeting(&self, s: &Subject, id: &str) -> Result<bool, String> {
        self.notes_tx(|db| {
            Ok(db.execute(
                "DELETE FROM meeting_notes WHERE host=?1 AND session=?2 AND id=?3",
                &key(s, id)?,
            )? == 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    // spec[verify writing.meeting.recovery]
    fn personal_library_pages_only_this_hosts_metadata_without_a_session() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let note = |host: &str, session: String| Meeting {
            subject: Subject {
                host_id: host.into(),
                kind: Kind::Session,
                id: session,
            },
            id: "33333333-4444-5555-6666-777777777777".into(),
            title: "Review".into(),
            source: "terminal".into(),
            started_at: Some(5),
            duration_secs: Some(17),
            transcript: "Private words".into(),
        };
        // Even equal timestamps and IDs must have a stable page boundary.
        for index in 0..101 {
            db.save_meeting(note("fixture", format!("gone-{index:03}")), 30)
                .unwrap();
        }
        db.save_meeting(note("elsewhere", "gone-000".into()), 50)
            .unwrap();
        let latest = note("fixture", "latest".into());
        db.save_meeting(latest.clone(), 40).unwrap();
        let page = db.meeting_library("fixture", 0).unwrap();
        assert_eq!(page.len(), 100);
        assert_eq!(page[0].meeting.subject, latest.subject);
        assert_eq!(page[99].meeting.subject.id, "gone-098");
        assert!(
            page.iter()
                .all(|v| v.meeting.transcript.is_empty() && v.meeting.subject.host_id == "fixture")
        );
        let page = db.meeting_library("fixture", 100).unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].meeting.subject.id, "gone-099");
        assert_eq!(page[1].meeting.subject.id, "gone-100");
        assert!(db.meeting_library("fixture", u64::MAX).is_err());
    }

    #[test]
    // spec[verify app.notes.save]
    fn save_replay_read_and_remove_a_long_meeting_only_in_its_session() {
        let fixture = crate::mission_shadow::tests::Fixture::new();
        let path = fixture.path();
        let open = || VaporStore::open(&path, "fixture").unwrap();
        let db = open();
        let s = Subject {
            host_id: "fixture".into(),
            id: "selected".into(),
            kind: Kind::Session,
        };
        let mut m = Meeting {
            subject: s.clone(),
            id: "33333333-4444-5555-6666-777777777777".into(),
            title: "Project review".into(),
            source: "menu".into(),
            started_at: Some(10),
            duration_secs: Some(7200),
            transcript: "Private words.\n".repeat(32000),
        };
        let saved = db.save_meeting(m.clone(), 7210).unwrap();
        drop(db);
        let db = open();
        assert!(db.save_meeting(m.clone(), 7300).unwrap() == saved);
        assert!(db.read_meeting(&s, &m.id).unwrap() == Some(saved));
        let list = db.meetings(&s, 0).unwrap();
        assert!(list.len() == 1 && list[0].meeting.transcript.is_empty());
        let other = Subject {
            id: "another".into(),
            ..s.clone()
        };
        assert!(!db.forget_meeting(&other, &m.id).unwrap());
        assert!(db.meetings(&other, 0).unwrap().is_empty());
        assert!(db.read_meeting(&other, &m.id).unwrap().is_none());
        m.transcript.push('x');
        assert!(matches!(db.save_meeting(m.clone(),7400),Err(e) if e=="conflict"));
        assert!(db.forget_meeting(&s, &m.id).unwrap());
        assert!(db.read_meeting(&s, &m.id).unwrap().is_none());
        m.transcript = " ".into();
        assert!(!m.valid());
        m.transcript = "x".repeat(1024 * 1024 + 1);
        assert!(!m.valid());
    }
}
