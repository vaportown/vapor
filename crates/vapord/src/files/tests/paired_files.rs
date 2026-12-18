// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::paired_preview::{ApprovedRead, Host, ReadAuthority, Reference};
use sha2::{Digest as _, Sha256};
use std::cell::Cell;
use vapor_app_core::sealed_files::{PreviewReader, PreviewTransport};
use vapor_files::sealed::{Digest, Error, PREVIEW_BLOCK, PairAuthority, Pairing, PreviewKind};

struct Device {
    pair: Pairing,
    connected: Cell<bool>,
}

impl PairAuthority for Device {
    fn paired_key(&self, pair: &Pairing) -> Option<&Digest> {
        (self.connected.get() && pair == &self.pair).then_some(&[7; 32])
    }
}

struct Consent {
    device: Device,
    read: ApprovedRead,
    enabled: Cell<bool>,
}

impl PairAuthority for Consent {
    fn paired_key(&self, pair: &Pairing) -> Option<&Digest> {
        self.device.paired_key(pair)
    }
}
impl ReadAuthority for Consent {
    fn approved_read(&self, pair: &Pairing, file: &FileId) -> Option<ApprovedRead> {
        (self.enabled.get() && pair == &self.read.pair && file == &self.read.file)
            .then(|| self.read.clone())
    }
}

struct Setup {
    fixture: Fixture,
    host: Host,
    consent: Consent,
}

impl Setup {
    async fn new(bytes: &[u8]) -> Self {
        Self::import(bytes, INGEST, PreviewKind::Text).await
    }

    async fn import(bytes: &[u8], path: &str, kind: PreviewKind) -> Self {
        let fixture = Fixture::new();
        let task = fixture.adopt("paired-wrapper").await;
        let state = &fixture.state;
        let (code, _, body) = fetch(
            &fixture.app,
            Method::POST,
            path,
            Some("test-person"),
            &[OCTET],
            Body::from(bytes.to_vec()),
        )
        .await;
        assert_eq!(code, StatusCode::CREATED);
        let row: manifest::FileMeta = serde_json::from_slice(&body).unwrap();
        let pair = Pairing {
            host: [1; 32],
            peer: [2; 32],
            session: [3; 32],
        };
        let host = Host::new(state.clone());
        let read = ApprovedRead {
            grant_id: [8; 32],
            pair,
            host: state.host_id().0.clone(),
            record: task.id,
            wrapper: "paired-wrapper".into(),
            file: row.id,
            kind,
            sha256: Sha256::digest(bytes).into(),
        };
        let consent = Consent {
            device: Device {
                pair,
                connected: Cell::new(true),
            },
            read,
            enabled: Cell::new(true),
        };
        Self {
            fixture,
            host,
            consent,
        }
    }

    async fn allow_session(&self) {
        let read = &self.consent.read;
        capture::grant_to_session(
            self.fixture.state.clone(),
            read.file.clone(),
            read.record.clone(),
        )
        .await
        .unwrap();
    }

    fn issue(&mut self) -> vapor_files::sealed::Result<Reference> {
        let read = &self.consent.read;
        self.host.issue(&self.consent, &read.pair, &read.file, 10)
    }
}

// spec[verify files.preview.from-paired-host]
#[tokio::test]
async fn two_paired_viewers_need_distinct_approval_to_open_the_session_image() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let png = STANDARD.decode(nearby::PNG).unwrap();
    let mut s = Setup::import(
        &png,
        "/v2/files?kind=image&way=imported&name=point.png&mime=image%2Fpng",
        PreviewKind::Png,
    )
    .await;
    s.allow_session().await;
    s.consent.enabled.set(false);
    assert!(matches!(s.issue(), Err(Error::Denied)));
    s.consent.enabled.set(true);
    let item = s.issue().unwrap();
    let pair = s.consent.read.pair;
    let second = Pairing {
        peer: [4; 32],
        ..pair
    };
    let other = Consent {
        device: Device {
            pair: second,
            connected: Cell::new(true),
        },
        read: s.consent.read.clone(),
        enabled: Cell::new(true),
    };
    assert!(other.paired_key(&second).is_some());
    assert!(s.host.issue(&other, &second, &other.read.file, 11).is_err());
    assert!(s.host.transport(&other, &second, &item, || 11).is_err());

    let ticket = serde_json::to_vec(item.ticket()).unwrap();
    let parse = || serde_json::from_slice(&ticket).unwrap();
    assert!(PreviewReader::new(&second, parse()).is_err());
    let mut reader = PreviewReader::new(&pair, parse()).unwrap();
    let viewer = Device {
        pair,
        connected: Cell::new(true),
    };
    let mut link = s.host.transport(&s.consent, &pair, &item, || 11).unwrap();
    let read = reader
        .read_preview_range(&viewer, &mut link, 0, png.len())
        .unwrap();
    assert_eq!(&*read, png);
    drop(read);
    s.consent.enabled.set(false);
    assert!(
        reader
            .read_preview_range(&viewer, &mut link, 0, png.len())
            .is_err()
    );
    drop(link);
    // The host retained the original bytes and no preview operation changed them.
    let service = Service::open(&s.fixture.state).unwrap();
    let meta = manifest::get(&service.db, &s.consent.read.file)
        .unwrap()
        .unwrap();
    let (_, path) = service.library.read(&meta).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), png);
}

// spec[verify files.preview.host-reference]
// spec[verify files.preview.range-encrypted]
#[tokio::test]
async fn approved_id_crosses_two_encrypted_blocks_and_rechecks_cached_bytes() {
    let text = b"Camera notes.\n".repeat(PREVIEW_BLOCK / 14 + 2);
    let mut s = Setup::new(&text).await;
    assert!(matches!(s.issue(), Err(Error::Denied)));
    s.allow_session().await;
    let item = s.issue().unwrap();
    let pair = s.consent.read.pair;
    let ticket = item.ticket();
    let encoded = serde_json::to_string(ticket).unwrap();
    for value in [
        s.consent.read.file.as_str(),
        "note.md",
        "paired-wrapper",
        "Camera notes",
    ] {
        assert!(!encoded.contains(value));
    }
    let mut other = pair;
    other.peer = [4; 32];
    assert!(s.host.transport(&s.consent, &other, &item, || 11).is_err());
    other = pair;
    other.session = [5; 32];
    assert!(s.host.transport(&s.consent, &other, &item, || 11).is_err());
    let phone = Device {
        pair,
        connected: Cell::new(true),
    };
    let mut reader = PreviewReader::new(&pair, serde_json::from_str(&encoded).unwrap()).unwrap();
    let mut transport = s.host.transport(&s.consent, &pair, &item, || 11).unwrap();
    let block = transport.range(ticket, 0).unwrap();
    assert_eq!(block.object.bytes.len(), PREVIEW_BLOCK + 28);
    let at = PREVIEW_BLOCK - 8;
    let bytes = reader
        .read_preview_range(&phone, &mut transport, at as u64, 16)
        .unwrap();
    assert_eq!(&bytes[..], &text[at..at + 16]);
    s.consent.enabled.set(false);
    assert!(
        reader
            .read_preview_range(&phone, &mut transport, at as u64, 16)
            .is_err()
    );
    s.consent.enabled.set(true);
    assert!(transport.range(ticket, 0).is_err());
}

#[tokio::test]
async fn reject_another_host_wrapper_file_revision_or_format() {
    let mut s = Setup::new(b"Bring a map.").await;
    s.allow_session().await;
    let original = s.consent.read.clone();
    let wrong = FileId::from_digest(&[3; 32], &[5; 32]);
    assert!(
        s.host
            .issue(&s.consent, &original.pair, &wrong, 10)
            .is_err()
    );
    s.consent.read.host = "other".into();
    assert!(s.issue().is_err());
    s.consent.read = original.clone();
    s.consent.read.wrapper = "replaced".into();
    assert!(s.issue().is_err());
    s.consent.read = original.clone();
    s.consent.read.sha256 = [0; 32];
    assert!(matches!(s.issue(), Err(Error::Changed)));
    s.consent.read = original.clone();
    s.consent.read.kind = PreviewKind::Png;
    assert!(s.issue().is_err());
    s.consent.read = original;
    s.consent.device.connected.set(false);
    assert!(s.issue().is_err());
    s.consent.device.connected.set(true);
    let item = s.issue().unwrap();
    let pair = s.consent.read.pair;
    let second = s.issue().unwrap();
    let mut wire = s.host.transport(&s.consent, &pair, &item, || 11).unwrap();
    assert!(wire.range(second.ticket(), 0).is_err());
    assert!(wire.range(item.ticket(), 0).is_ok());
    s.consent.device.connected.set(false);
    assert!(wire.range(item.ticket(), 0).is_err());
}

#[tokio::test]
async fn range_fails_when_a_session_loses_its_binding_grant_or_file() {
    let mut s = Setup::new(b"Read only.").await;
    s.allow_session().await;
    let service = Service::open(&s.fixture.state).unwrap();
    let pair = s.consent.read.pair;
    let request = |s: &mut Setup, item: &Reference| {
        s.host
            .transport(&s.consent, &pair, item, || 12)
            .unwrap()
            .range(item.ticket(), 0)
    };
    let item = s.issue().unwrap();
    service
        .db
        .execute(
            "DELETE FROM local_file_grant WHERE file_id=?1",
            [s.consent.read.file.as_str()],
        )
        .unwrap();
    assert!(request(&mut s, &item).is_err());
    s.allow_session().await;
    assert!(request(&mut s, &item).is_err());
    // An otherwise identical regrant between polls must not revive a ticket.
    let item = s.issue().unwrap();
    s.consent.read.grant_id = [9; 32];
    assert!(request(&mut s, &item).is_err());
    let item = s.issue().unwrap();
    s.host.revoke_link(pair.host, pair.peer);
    assert!(request(&mut s, &item).is_err());
    let item = s.issue().unwrap();
    let record = s.consent.read.record.clone();
    let change_state =
        |state: &str| {
            service.db.execute(
            "UPDATE core_tasks SET record_json=json_set(record_json,'$.state',?1) WHERE id=?2",
            [state, &record],
        ).unwrap();
        };
    change_state("exited");
    assert!(request(&mut s, &item).is_err());
    change_state("working");
    let item = s.issue().unwrap();
    let meta = manifest::get(&service.db, &s.consent.read.file)
        .unwrap()
        .unwrap();
    let (_, path) = service.library.read(&meta).unwrap();
    let replacement = s.fixture._dir.path().join("replacement");
    std::fs::write(&replacement, b"Different.").unwrap();
    std::fs::rename(&path, s.fixture._dir.path().join("original")).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    assert!(matches!(request(&mut s, &item), Err(Error::Changed)));
}

#[tokio::test]
async fn read_approval_cannot_override_a_hold_origin_only_placement_or_trash() {
    let mut s = Setup::new(b"Synthetic notes.").await;
    s.allow_session().await;
    let mut service = Service::open(&s.fixture.state).unwrap();
    let file = s.consent.read.file.clone();
    let id = file.as_str();
    let item = s.issue().unwrap();
    service
        .db
        .execute(
            "INSERT INTO local_file_intent(kind,file_id,data) VALUES('screen-notice',?1,'{}')",
            [id],
        )
        .unwrap();
    let pair = s.consent.read.pair;
    let mut wire = s.host.transport(&s.consent, &pair, &item, || 11).unwrap();
    assert!(wire.validate(item.ticket()).is_err());
    drop(wire);
    assert!(matches!(s.issue(), Err(Error::Denied)));
    service
        .db
        .execute(
            "DELETE FROM local_file_intent WHERE kind='screen-notice' AND file_id=?1",
            [id],
        )
        .unwrap();
    let placement =
        |mode: &str| {
            service.db.execute(
            "UPDATE file_manifest SET metadata=json_set(metadata,'$.placement',?1) WHERE id=?2",
            [mode, id],
        ).unwrap();
        };
    placement("origin-only");
    assert!(matches!(s.issue(), Err(Error::Denied)));
    placement("on-open");
    s.issue().unwrap();
    manifest::trash(
        &mut service.db,
        &file,
        manifest::TrashBy::Person {
            actor: "person",
            host: "test",
        },
        DaemonState::now_secs() as i64,
    )
    .unwrap();
    assert!(matches!(s.issue(), Err(Error::Denied)));
}
