// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A reviewed copy attached to a paired dispatch. The relay cannot name a file,
//! choose a path, or receive any other object from this host's file library.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

pub(crate) const FEATURE: &str = "dispatch-capture-v1";
const MAX_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Jpeg,
    Pdf,
    Text,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    kind: Format,
    data: String,
}

// spec[impl files.definition.explicit-act]
// spec[impl files.ingest.bytes-not-paths]
impl Capture {
    fn decode(self) -> io::Result<(Create, Vec<u8>)> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
        if self.data.is_empty() || self.data.len() > MAX_BYTES.div_ceil(3) * 4 {
            return Err(invalid());
        }
        let bytes = STANDARD.decode(self.data).map_err(|_| invalid())?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        // Treat the contents as untrusted. These checks reject mismatches before
        // import. They do not authorize rendering the contents as an image.
        let (kind, name, mime) = match self.kind {
            Format::Jpeg if bytes.starts_with(b"\xff\xd8\xff") && bytes.ends_with(b"\xff\xd9") => {
                (FileKind::Image, "photo.jpg", "image/jpeg")
            }
            Format::Pdf if bytes.starts_with(b"%PDF-") => {
                (FileKind::Pdf, "document.pdf", "application/pdf")
            }
            Format::Text if std::str::from_utf8(&bytes).is_ok() && !bytes.contains(&0) => {
                (FileKind::Other, "document.txt", "text/plain")
            }
            _ => return Err(invalid()),
        };
        if vapor_files::screening::screen(kind, name, bytes.len() as u64, bytes.as_slice())?
            .is_some()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((
            Create {
                kind,
                name: name.into(),
                mime: Some(mime.into()),
                way: Way::Imported,
                holder: None,
            },
            bytes,
        ))
    }

    pub(crate) async fn import(self, state: DaemonState) -> Result<FileId, HttpError> {
        let permit = state.file_upload_slots().try_acquire_owned().map_err(|_| {
            error(
                StatusCode::TOO_MANY_REQUESTS,
                "all local file writers are busy",
            )
        })?;
        run(state, move |service, state| {
            let _permit = permit;
            let (create, bytes) = self.decode()?;
            let policy = size::Policy::load(&service.store)?;
            if bytes.len() as u64 > policy.cap {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    size::TooLarge {
                        size: bytes.len() as u64,
                        cap: policy.cap,
                        lower_bound: false,
                    },
                ));
            }
            let row = create.admit(
                service,
                state,
                &Caller::Person,
                bytes.as_slice(),
                &policy,
                || DaemonState::now_secs() as i64,
            )?;
            let file: manifest::FileMeta = serde_json::from_value(row)?;
            Ok(file.id)
        })
        .await
    }
}

pub(crate) async fn grant_to_session(
    state: DaemonState,
    id: FileId,
    session_record: String,
) -> Result<(), HttpError> {
    run(state, move |service, _| {
        service
            .db
            .execute(
                "INSERT OR IGNORE INTO local_file_grant(file_id,session) VALUES(?1,?2)",
                vapor_os::rusqlite::params![id.as_str(), session_record],
            )
            .map_err(service::sql)?;
        Ok(())
    })
    .await
}

#[test]
fn dispatch_capture_rejects_invalid_text_before_admission() {
    for invalid in [
        &b""[..],
        b"null\0byte",
        b"\xff",
        b"password=supersecretpassword",
        &vec![b'x'; 262_145],
    ] {
        let capture = Capture {
            kind: Format::Text,
            data: STANDARD.encode(invalid),
        };
        assert!(capture.decode().is_err());
    }
}
