// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{DEFAULT_MAX_BYTES, FileId, address};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vapor_os::object_dir::{ObjectDir, read_only};

pub mod backup;

const BLOCK: usize = 1 << 20;

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 * bytes.len());
    for b in bytes {
        write!(&mut out, "{b:02x}").expect("formatting into String");
    }
    out
}

pub(crate) fn unique() -> io::Result<String> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("system random unavailable"))?;
    Ok(hex(&bytes))
}

pub struct Objects {
    root: PathBuf,
    pub(crate) files: ObjectDir,
    objects: ObjectDir,
    pub(crate) incoming: Arc<ObjectDir>,
    unknown: ObjectDir,
}
impl Objects {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let files = ObjectDir::open(data_dir, "files")?;
        Ok(Self {
            root: data_dir.join("files/objects"),
            objects: files.child("objects".as_ref())?,
            incoming: Arc::new(files.child("incoming".as_ref())?),
            unknown: files.child("unknown".as_ref())?,
            files,
        })
    }
    pub fn open_existing(data_dir: &Path) -> io::Result<Option<Self>> {
        let Some(files) = ObjectDir::open_existing(data_dir, "files")? else {
            return Ok(None);
        };
        let Some(objects) = files.child_existing("objects".as_ref())? else {
            return Ok(None);
        };
        let Some(incoming) = files.child_existing("incoming".as_ref())? else {
            return Ok(None);
        };
        let Some(unknown) = files.child_existing("unknown".as_ref())? else {
            return Ok(None);
        };
        Ok(Some(Self {
            root: data_dir.join("files/objects"),
            objects,
            incoming: Arc::new(incoming),
            unknown,
            files,
        }))
    }
    /// Stage a bounded byte stream. The database writer selects the final path and
    /// commits the manifest only after publish has made the complete object durable.
    pub fn ingest(&self, reader: impl Read, key: &[u8; 32], cap: u64) -> io::Result<Staged> {
        let name = unique()?;
        let file = {
            let _lock = self.files.lock()?;
            let file = self.incoming.create(name.as_ref())?;
            if !vapor_os::object_dir::try_own(&file)? {
                return Err(io::Error::other("staging file is busy"));
            }
            file
        };
        let mut stage = Staged {
            dir: Arc::clone(&self.incoming),
            temp: Some(name),
            file,
            facts: None,
        };
        let facts = Facts::copy(reader, &mut stage.file, key, cap)?;
        stage.facts = Some(facts);
        Ok(stage)
    }
    pub fn verified(
        &self,
        digest: &str,
        mime: &str,
        expected_bytes: u64,
    ) -> io::Result<(File, PathBuf)> {
        let _lock = self.files.lock()?;
        self.verify_locked(digest, mime, expected_bytes)
    }
    fn verify_locked(
        &self,
        digest: &str,
        mime: &str,
        expected_bytes: u64,
    ) -> io::Result<(File, PathBuf)> {
        let (bucket, leaf) = match self.existing_location(digest, mime)? {
            Some(pair) => pair,
            None => self.location(digest, mime)?,
        };
        let mut file = bucket.read(leaf.as_ref())?;
        if read_only(&file)? {
            file.sync_all()?;
        }
        if file.metadata()?.len() != expected_bytes
            || !matches_digest(&mut file, digest, expected_bytes)?
        {
            self.quarantine(&bucket, leaf.as_ref())?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "stored bytes differ from the manifest; kept in unknown",
            ));
        }
        Ok((file, self.root.join(&digest[..2]).join(leaf)))
    }
    pub(crate) fn empty_for_binding(&self) -> io::Result<bool> {
        Ok(self.objects.entries()?.is_empty() && self.unknown.entries()?.is_empty())
    }
    pub(crate) fn admission_lock(&self) -> io::Result<File> {
        self.files.lock()
    }
    fn quarantine(&self, source: &ObjectDir, leaf: &OsStr) -> io::Result<()> {
        source.move_to(leaf, &self.unknown, unique()?.as_ref())?;
        self.unknown.sync()?;
        source.sync()
    }
    fn check_digest_leaf(digest: &str, mime: &str) -> io::Result<String> {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid object digest",
            ));
        }
        let ext = extension(mime);
        Ok(format!("{digest}.{ext}"))
    }
    fn existing_location(
        &self,
        digest: &str,
        mime: &str,
    ) -> io::Result<Option<(ObjectDir, String)>> {
        let leaf = Self::check_digest_leaf(digest, mime)?;
        Ok(self
            .objects
            .child_existing(digest[..2].as_ref())?
            .map(|bucket| (bucket, leaf)))
    }
    fn location(&self, digest: &str, mime: &str) -> io::Result<(ObjectDir, String)> {
        let leaf = Self::check_digest_leaf(digest, mime)?;
        Ok((self.objects.child(digest[..2].as_ref())?, leaf))
    }
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "application/pdf" => "pdf",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "text/markdown" => "md",
        "text/html" => "html",
        "text/plain" => "txt",
        "application/json" => "json",
        "application/x-ndjson" => "jsonl",
        "audio/x-caf" => "caf",
        "audio/mp4" => "m4a",
        "application/gzip" => "gz",
        _ => "bin",
    }
}

#[derive(Default, Debug, serde::Serialize)]
pub struct Audit {
    pub quarantined: usize,
    pub repaired_modes: usize,
    pub active_ingests: usize,
}

impl Objects {
    pub(crate) fn audit(&self, db: &vapor_os::rusqlite::Connection) -> io::Result<Audit> {
        let _lock = self.admission_lock()?;
        let mut audit = Audit::default();
        for prefix in self.objects.entries()? {
            if prefix.to_str().is_none_or(|x| {
                x.len() != 2
                    || !x
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) {
                self.quarantine(&self.objects, &prefix)?;
                audit.quarantined += 1;
                continue;
            }
            let (bucket, repaired) = match self.objects.existing_child(&prefix) {
                Ok(pair) => pair,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotADirectory | io::ErrorKind::InvalidData
                    ) =>
                {
                    self.quarantine(&self.objects, &prefix)?;
                    audit.quarantined += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            audit.repaired_modes += usize::from(repaired);
            for name in bucket.entries()? {
                let known = match name.to_str().and_then(|name| name.split_once('.')) {
                    Some((digest, ext))
                        if digest.len() == 64
                            && digest.starts_with(prefix.to_str().unwrap_or("")) =>
                    {
                        crate::manifest::known_object(db, digest)?
                            .is_some_and(|mime| extension(&mime) == ext)
                    }
                    _ => false,
                };
                if !known {
                    self.quarantine(&bucket, &name)?;
                    audit.quarantined += 1;
                    continue;
                }
                match bucket.read(&name) {
                    Ok(file) => audit.repaired_modes += usize::from(read_only(&file)?),
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        self.quarantine(&bucket, &name)?;
                        audit.quarantined += 1;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        for name in self.incoming.entries()? {
            match self.incoming.read(&name) {
                Ok(file) if !vapor_os::object_dir::try_own(&file)? => {
                    audit.active_ingests += 1;
                    continue;
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => (),
                Err(e) => return Err(e),
            }
            self.quarantine(&self.incoming, &name)?;
            audit.quarantined += 1;
        }
        Ok(audit)
    }
}

fn matches_digest(file: &mut File, expected: &str, bytes: u64) -> io::Result<bool> {
    let mut hash = Sha256::new();
    let n = io::copy(&mut file.take(bytes.saturating_add(1)), &mut hash)?;
    file.rewind()?;
    Ok(n == bytes && hex(&hash.finalize()) == expected)
}

pub struct Facts {
    pub id: FileId,
    pub sha256: String,
    pub bytes: u64,
    pub blocks: Vec<String>,
}

pub struct Staged {
    dir: Arc<ObjectDir>,
    temp: Option<String>,
    file: File,
    facts: Option<Facts>,
}
impl Staged {
    pub fn facts(&self) -> &Facts {
        self.facts
            .as_ref()
            .expect("copy completed before admission")
    }
}
impl Facts {
    /// Hash exactly the bytes transferred, including the empty file's single block.
    fn copy(
        mut reader: impl Read,
        mut writer: impl Write,
        key: &[u8; 32],
        cap: u64,
    ) -> io::Result<Self> {
        let cap = cap.min(DEFAULT_MAX_BYTES);
        let mut buf = vec![0u8; BLOCK];
        let mut bytes = 0u64;
        let mut hash = Sha256::new();
        let mut blocks = Vec::new();
        loop {
            let mut part = 0usize;
            // A short read is not a block boundary. Read one byte beyond the cap to
            // distinguish an exact fit from an endless input without storing that byte.
            while part < BLOCK {
                let end = (cap - bytes + 1).min(BLOCK as u64) as usize;
                match reader.read(&mut buf[part..end]) {
                    Ok(0) => break,
                    Ok(n) => {
                        part += n;
                        if bytes + part as u64 > cap {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("file exceeds the import limit of {cap} bytes"),
                            ));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            if part == 0 && !blocks.is_empty() {
                break;
            }
            let chunk = &buf[..part];
            writer.write_all(chunk)?;
            hash.update(chunk);
            blocks.push(address(
                "b_",
                b"vapor-block-v1",
                key,
                &Sha256::digest(chunk).into(),
                32,
            ));
            bytes += part as u64;
            if part < BLOCK {
                break;
            }
        }
        let digest: [u8; 32] = hash.finalize().into();
        Ok(Facts {
            id: FileId::from_digest(key, &digest),
            sha256: hex(&digest),
            bytes,
            blocks,
        })
    }
}
impl Staged {
    pub fn reader(&self) -> io::Result<File> {
        let mut source = self
            .dir
            .read(self.temp.as_deref().expect("staged name").as_ref())?;
        if !vapor_os::object_dir::same_file(&self.file, &source)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incoming file was replaced",
            ));
        }
        source.rewind()?;
        Ok(source)
    }
    /// A duplicate already on disk is checked before it can back another manifest entry.
    #[cfg(test)]
    fn publish(self, objects: &Objects, mime: &str) -> io::Result<Facts> {
        let _lock = objects.admission_lock()?;
        self.publish_locked(objects, mime)
    }
    // spec[impl files.immutable]
    pub(crate) fn publish_locked(mut self, objects: &Objects, mime: &str) -> io::Result<Facts> {
        if !Arc::ptr_eq(&self.dir, &objects.incoming) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staged file belongs to another store",
            ));
        }
        let facts = self.facts.take().expect("completed stage");
        let (bucket, leaf) = objects.location(&facts.sha256, mime)?;
        read_only(&self.file)?;
        self.file.sync_all()?;
        let name = self.temp.as_ref().expect("staged name");
        match self.dir.move_to(name.as_ref(), &bucket, leaf.as_ref()) {
            Ok(()) => {
                self.temp = None;
                let installed = bucket.read(leaf.as_ref())?;
                if !vapor_os::object_dir::same_file(&self.file, &installed)? {
                    objects.quarantine(&bucket, leaf.as_ref())?;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "incoming file was replaced before publication",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        objects.verify_locked(&facts.sha256, mime, facts.bytes)?;
        bucket.sync()?;
        objects.objects.sync()?;
        self.dir.sync()?;
        Ok(facts)
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(name) = &self.temp {
            let _ = self.dir.discard(name.as_ref(), &self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(unique().unwrap());
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Short<R>(R);
    impl<R: Read> Read for Short<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(107);
            self.0.read(&mut buf[..n])
        }
    }
    #[test]
    fn interrupted_short_and_complete_streams_have_one_admission_boundary() {
        let d = Temp::new();
        let objects = Objects::open(&d.0).unwrap();
        let key = [5; 32];
        let data = vec![73; BLOCK + 1];
        assert!(
            objects
                .ingest(Short(data.as_slice()), &key, BLOCK as u64)
                .is_err()
        );
        assert!(objects.incoming.entries().unwrap().is_empty());
        for n in [0usize, 1, BLOCK, BLOCK + 1] {
            let st = objects.ingest(Short(&data[..n]), &key, n as u64).unwrap();
            assert_eq!(st.facts().bytes, n as u64);
            assert_eq!(st.facts().blocks.len(), n.div_ceil(BLOCK).max(1));
            let f = st.publish(&objects, "text/plain").unwrap();
            let duplicate = objects.ingest(&data[..n], &key, n as u64).unwrap();
            assert_eq!(duplicate.facts().id, f.id);
            assert_eq!(duplicate.facts().blocks, f.blocks);
            duplicate.publish(&objects, "text/plain").unwrap();
            let (source, _) = objects.verified(&f.sha256, "text/plain", n as u64).unwrap();
            assert_eq!(source.metadata().unwrap().len(), n as u64);
        }
        assert!(objects.incoming.entries().unwrap().is_empty());
    }
    #[test]
    // spec[verify files.immutable]
    fn keyed_ids_and_corrupt_objects_are_never_substituted() {
        let d = Temp::new();
        let objects = Objects::open(&d.0).unwrap();
        let raw = b"bounded bytes";
        let first = objects.ingest(raw.as_slice(), &[1; 32], 1024).unwrap();
        let other = objects.ingest(raw.as_slice(), &[2; 32], 1024).unwrap();
        assert_ne!(first.facts().id, other.facts().id);
        assert_ne!(first.facts().blocks, other.facts().blocks);
        let f = first.publish(&objects, "text/plain").unwrap();
        let (_, path) = objects.verified(&f.sha256, "text/plain", f.bytes).unwrap();
        let fake = path.with_extension("swap");
        fs::write(&fake, vec![0; raw.len()]).unwrap();
        fs::rename(&fake, &path).unwrap();
        assert!(objects.verified(&f.sha256, "text/plain", f.bytes).is_err());
        assert!(!path.exists());
        assert_eq!(objects.unknown.entries().unwrap().len(), 1);
        other.publish(&objects, "text/plain").unwrap();
        assert!(objects.verified(&f.sha256, "text/plain", f.bytes).is_ok());
    }
}
