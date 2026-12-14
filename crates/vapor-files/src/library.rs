// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Admission of one finished file into the local library. This module has no transport.

use crate::manifest::{self, FileMeta, NewFile};
use crate::objects::{Objects, Staged};
use crate::screening::{self, Hold};
use crate::{FileKind, Placement, Way};
use std::io::{self, Read};
use std::path::Path;
use vapor_os::rusqlite::Connection;

pub struct Library {
    objects: Objects,
    name_key: [u8; 32],
    binding: crate::binding::Binding,
}

#[derive(Clone, Copy)]
pub struct Admission<'a> {
    pub kind: FileKind,
    pub way: Way,
    pub mime: &'a str,
    pub name: &'a str,
    pub actor: &'a str,
    pub host: &'a str,
    pub now: i64,
    pub holder: Option<&'a str>,
    pub signed_in_page: bool,
}

impl Library {
    /// The caller supplies the name key for this library. No address may leave a
    /// standalone library until it has been associated with its account's key.
    pub fn open(data_dir: &Path, db: &mut Connection, name_key: [u8; 32]) -> io::Result<Self> {
        if let Some(existing) = Self::try_open_existing(data_dir, db, name_key)? {
            return Ok(existing);
        }
        let objects = Objects::open(data_dir)?;
        let binding = crate::binding::Binding::open(&objects, db, &name_key)?;
        Ok(Self {
            objects,
            name_key,
            binding,
        })
    }
    /// Opens an already-initialized and `0700`-verified library without creating folders,
    /// taking `files.lock()`, or starting a SQLite write transaction.
    pub fn try_open_existing(
        data_dir: &Path,
        db: &Connection,
        name_key: [u8; 32],
    ) -> io::Result<Option<Self>> {
        let Some(objects) = Objects::open_existing(data_dir)? else {
            return Ok(None);
        };
        let Some(binding) = crate::binding::Binding::try_open_existing(&objects, db, &name_key)?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            objects,
            name_key,
            binding,
        }))
    }
    pub fn audit(&self, db: &Connection) -> io::Result<crate::Audit> {
        self.binding.check(db)?;
        self.objects.audit(db)
    }
    pub fn stage(&self, reader: impl Read, cap: u64) -> io::Result<Staged> {
        self.objects.ingest(reader, &self.name_key, cap)
    }
    /// Receive a stream that Vapor made, pasted or fetched, or a descriptor from
    /// open_for_import. Only a completely read stream is eligible for registration.
    pub fn ingest(
        &self,
        db: &mut Connection,
        reader: impl Read,
        entry: Admission<'_>,
        cap: u64,
    ) -> io::Result<(FileMeta, Option<Hold>)> {
        let staged = self.stage(reader, cap)?;
        self.admit(db, staged, entry)
    }
    pub fn admit(
        &self,
        db: &mut Connection,
        staged: Staged,
        entry: Admission<'_>,
    ) -> io::Result<(FileMeta, Option<Hold>)> {
        self.admit_with(db, staged, entry, |_, _, _, _| Ok(()))
    }
    /// The caller can write local event and notification intents in the same SQLite
    /// transaction as admission. No intent survives a failed registration.
    pub fn admit_with(
        &self,
        db: &mut Connection,
        staged: Staged,
        entry: Admission<'_>,
        record: impl FnOnce(
            &Connection,
            &FileMeta,
            manifest::AdmissionChange,
            Option<Hold>,
        ) -> io::Result<()>,
    ) -> io::Result<(FileMeta, Option<Hold>)> {
        self.binding.check(db)?;
        crate::check_name(entry.name)?;
        if entry.signed_in_page && entry.kind == FileKind::Page {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "signed-in page originals require a verified stripped capture",
            ));
        }
        if entry.mime.is_empty()
            || entry.mime.len() > 128
            || !entry.mime.is_ascii()
            || !entry.mime.contains('/')
            || entry
                .mime
                .bytes()
                .any(|b| !(b.is_ascii_alphanumeric() || b"/.-+".contains(&b)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid media type",
            ));
        }
        let seen = screening::staged(entry.kind, entry.name, &staged)?;
        let placement = if seen.is_some() || entry.signed_in_page {
            Placement::OriginOnly
        } else {
            entry.kind.placement()
        };
        // Serializes publication and registration. A crash can leave a complete
        // unreferenced object, which is kept for inspection on the next scan.
        let _lock = self.objects.admission_lock()?;
        manifest::check_admission(
            db,
            &staged.facts().id,
            staged.facts().bytes,
            entry.actor,
            entry.host,
            entry.now,
        )?;
        let original = manifest::known_object(db, &staged.facts().sha256)?;
        let mime = original.as_deref().unwrap_or(entry.mime);
        let facts = staged.publish_locked(&self.objects, mime)?;
        let meta = manifest::insert_with(
            db,
            NewFile {
                id: &facts.id,
                kind: entry.kind,
                way: entry.way,
                placement,
                mime,
                bytes: facts.bytes,
                sha256: &facts.sha256,
                blocks: &facts.blocks,
                name: entry.name,
                made_by: entry.actor,
                origin: entry.host,
                made_at: entry.now,
                holder: entry.holder,
            },
            |tx, meta, change| record(tx, meta, change, seen),
        )?;
        Ok((meta, seen))
    }
    pub fn read(&self, meta: &FileMeta) -> io::Result<(std::fs::File, std::path::PathBuf)> {
        self.objects.verified(&meta.sha256, &meta.mime, meta.bytes)
    }

    /// Only the bound origin library can supply bytes for a staged transfer.
    #[cfg(feature = "sealed-files")]
    pub(crate) fn transfer_source(
        &self,
        db: &Connection,
        id: &crate::FileId,
    ) -> crate::sealed::Result<(FileMeta, std::fs::File)> {
        let meta = self.transfer_metadata(db, id)?;
        let (file, _) = self.read(&meta)?;
        Ok((meta, file))
    }

    /// Recheck placement, trash, and library binding when resuming a transfer.
    #[cfg(feature = "sealed-files")]
    pub fn transfer_metadata(
        &self,
        db: &Connection,
        id: &crate::FileId,
    ) -> crate::sealed::Result<FileMeta> {
        use crate::sealed::Error;
        self.binding.check(db)?;
        let meta = manifest::get(db, id)?.ok_or(Error::Denied)?;
        if &meta.id != id || meta.placement == Placement::OriginOnly || meta.trash.is_some() {
            return Err(Error::Denied);
        }
        Ok(meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;
    use vapor_store::sqlite_ffi::open_raw_for_tests;

    fn admission<'a>(name: &'a str) -> Admission<'a> {
        Admission {
            kind: FileKind::Markdown,
            way: Way::Imported,
            mime: "text/markdown",
            name,
            actor: "person",
            host: "test-host",
            now: 100,
            holder: None,
            signed_in_page: false,
        }
    }
    // spec[verify files.store.checked]
    #[test]
    fn a_backup_locks_publication_and_detects_a_removed_or_replaced_object() {
        use crate::backup::Capture;
        use std::io::Write;
        struct Interrupt<'a> {
            dir: &'a Path,
            object: &'a Path,
            remove: bool,
            calls: u8,
        }
        impl Write for Interrupt<'_> {
            fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 2 {
                    // Binding was written. The object is open and its bytes
                    // have been read, but the copy has not yet finished.
                    assert!(
                        matches!(Capture::lock(self.dir), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
                    );
                    if !self.remove {
                        return Err(io::Error::other("interrupted backup"));
                    }
                    fs::rename(self.object, self.dir.join("removed"))?;
                    fs::write(self.object, chunk)?;
                }
                Ok(chunk.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let root = tempdir().unwrap();
        let dir = root.path();
        let mut db = open_raw_for_tests(":memory:").unwrap();
        db.execute_batch(
            "CREATE TABLE file_standalone_key(singleton INTEGER PRIMARY KEY, key BLOB);
                          INSERT INTO file_standalone_key VALUES(1,zeroblob(32));",
        )
        .unwrap();
        let library = Library::open(dir, &mut db, [0; 32]).unwrap();
        let (meta, _) = library
            .ingest(&mut db, b"test".as_slice(), admission("note.md"), 4)
            .unwrap();
        let (_, object) = library.read(&meta).unwrap();
        for remove in [false, true] {
            let mut output = Interrupt {
                dir,
                object: &object,
                remove,
                calls: 0,
            };
            assert!(Capture::lock(dir).unwrap().write(&db, &mut output).is_err());
            assert_eq!(output.calls, 2);
            assert_eq!(fs::read(&object).unwrap(), b"test");
            assert!(Capture::lock(dir).is_ok());
        }
        assert_eq!(fs::read(dir.join("removed")).unwrap(), b"test");
    }

    #[test]
    fn only_a_bound_manifest_may_reconcile_the_object_directory() {
        let t = tempdir().unwrap();
        let mut a = open_raw_for_tests(":memory:").unwrap();
        let mut other = open_raw_for_tests(":memory:").unwrap();
        let library = Library::open(t.path(), &mut a, [8; 32]).unwrap();
        let (f, hold) = library
            .ingest(
                &mut a,
                b"public words".as_slice(),
                admission("note.md"),
                1024,
            )
            .unwrap();
        assert!(hold.is_none());
        let (_, object) = library.read(&f).unwrap();
        let stray = object.with_file_name("unexpected");
        fs::write(&stray, b"retain this object").unwrap();
        let active = library.stage(b"in progress".as_slice(), 1024).unwrap();
        assert!(Library::open(t.path(), &mut other, [8; 32]).is_err());
        assert!(Library::open(t.path(), &mut a, [9; 32]).is_err());
        assert!(library.audit(&other).is_err());
        assert!(object.exists() && stray.exists());
        let audit = library.audit(&a).unwrap();
        assert_eq!((audit.active_ingests, audit.quarantined), (1, 1));
        assert!(object.exists() && !stray.exists());
        assert_eq!(
            fs::read(
                fs::read_dir(t.path().join("files/unknown"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path()
            )
            .unwrap(),
            b"retain this object"
        );
        drop(active);
        drop(library);
        let l = Library::open(t.path(), &mut a, [8; 32]).unwrap();
        assert_eq!(l.read(&f).unwrap().0.metadata().unwrap().len(), 12);
    }
    #[test]
    fn clearance_applies_to_the_same_bytes_and_manifest_as_publication() {
        let t = tempdir().unwrap();
        let mut db = open_raw_for_tests(":memory:").unwrap();
        let l = Library::open(t.path(), &mut db, [3; 32]).unwrap();
        let mut args = admission("original.html");
        args.kind = FileKind::Page;
        args.signed_in_page = true;
        let signed = l.ingest(&mut db, b"<script>mark</script>".as_slice(), args, 1024);
        assert_eq!(signed.unwrap_err().kind(), io::ErrorKind::Unsupported);
        let staged = l.stage(b"a short fixture".as_slice(), 1024).unwrap();
        let source = fs::read_dir(t.path().join("files/incoming"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(&source, b"b short fixture").unwrap();
        assert!(l.admit(&mut db, staged, admission("note.md")).is_err());
        let swapped = l.stage(b"plain".as_slice(), 1024).unwrap();
        let source = fs::read_dir(t.path().join("files/incoming"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let replacement = t.path().join("replacement");
        fs::write(&replacement, b"alter").unwrap();
        fs::rename(replacement, source).unwrap();
        assert!(l.admit(&mut db, swapped, admission("note.md")).is_err());
        assert!(manifest::list(&db, &Default::default()).unwrap().is_empty());
        let (f, hold) = l
            .ingest(
                &mut db,
                b"API_KEY=synthetic".as_slice(),
                admission("key.md"),
                1024,
            )
            .unwrap();
        assert_eq!(hold, Some(Hold::Credential));
        assert_eq!(f.placement, Placement::OriginOnly);
    }
}
