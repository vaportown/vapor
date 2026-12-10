// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bind the local manifest to its object directory and name key before interpreting
//! any unknown entry. An unrelated or lost database must not reorganize a library.

use crate::objects::Objects;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::io::{self, Read, Write};
use vapor_os::{
    object_dir::read_only,
    rusqlite::{Connection, OptionalExtension, TransactionBehavior},
};

pub(crate) struct Binding([u8; 64]);

fn mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the file directory, manifest, and name key do not match",
    )
}
fn sql(err: vapor_os::rusqlite::Error) -> io::Error {
    io::Error::other(err)
}
fn database_binding(db: &Connection) -> io::Result<Option<Vec<u8>>> {
    db.query_row(
        "SELECT binding FROM file_library_binding WHERE singleton=1",
        [],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}
impl Binding {
    pub(crate) fn check(&self, db: &Connection) -> io::Result<()> {
        if database_binding(db)?.as_deref() == Some(&self.0[..]) {
            Ok(())
        } else {
            Err(mismatch())
        }
    }
    pub(crate) fn open(objects: &Objects, db: &mut Connection, key: &[u8; 32]) -> io::Result<Self> {
        let _lock = objects.admission_lock()?;
        crate::manifest::initialize(db)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS file_library_binding(singleton INTEGER PRIMARY KEY CHECK(singleton=1),binding BLOB NOT NULL CHECK(length(binding)=64));").map_err(sql)?;
        let before = database_binding(&tx)?;
        let disk = match objects.files.read("library-id".as_ref()) {
            Ok(file) => {
                read_only(&file)?;
                let mut buf = Vec::new();
                file.take(65).read_to_end(&mut buf)?;
                Some(buf)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        if before.is_none() || disk.is_none() {
            let named: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM file_manifest)", [], |r| {
                    r.get(0)
                })
                .map_err(sql)?;
            if named || !objects.empty_for_binding()? {
                return Err(mismatch());
            }
        } else if before != disk {
            return Err(mismatch());
        }
        let hk = hmac::Key::new(hmac::HMAC_SHA256, key);
        let tag = |id: &[u8]| {
            let mut h = hmac::Context::with_key(&hk);
            h.update(b"vapor-files-local-binding-v1");
            h.update(id);
            h.sign()
        };
        let bytes = match disk.as_ref().or(before.as_ref()) {
            Some(v) => {
                let data: [u8; 64] = v.as_slice().try_into().map_err(|_| mismatch())?;
                if tag(&data[..32]).as_ref() != &data[32..] {
                    return Err(mismatch());
                }
                data
            }
            None => {
                let mut data = [0; 64];
                SystemRandom::new()
                    .fill(&mut data[..32])
                    .map_err(|_| io::Error::other("system random unavailable"))?;
                let mac = tag(&data[..32]);
                data[32..].copy_from_slice(mac.as_ref());
                data
            }
        };
        if disk.is_none() {
            let tmp = super::objects::unique()?;
            let mut f = objects.incoming.create(tmp.as_ref())?;
            f.write_all(&bytes)?;
            read_only(&f)?;
            f.sync_all()?;
            objects
                .incoming
                .move_to(tmp.as_ref(), &objects.files, "library-id".as_ref())?;
            objects.files.sync()?;
            objects.incoming.sync()?;
        }
        if before.is_none() {
            tx.execute(
                "INSERT INTO file_library_binding(singleton,binding) VALUES(1,?1)",
                [bytes.as_slice()],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(Self(bytes))
    }
}
