// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Random identifiers and private, atomic file writes.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use vapor_os::private_file::{self, Create};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// `N` random bytes from the system's source. Where that cannot be read, a hash of the
/// clock, the process id, and a counter: unique, if not secret.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out));
    if read.is_err() {
        let mut filled = 0;
        while filled < N {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let digest = Sha256::new()
                .chain_update(nanos.to_le_bytes())
                .chain_update(std::process::id().to_le_bytes())
                .chain_update(SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes())
                .finalize();
            let take = (N - filled).min(digest.len());
            out[filled..filled + take].copy_from_slice(&digest[..take]);
            filled += take;
        }
    }
    out
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

/// A random (version 4) UUID in its hyphenated form.
pub fn uuid_v4() -> String {
    let mut b = random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Whether `text` is a hyphenated UUID.
pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// `sha256(salt || value)` as lowercase hex: the C2 rule for a grouping key that must
/// not be revealed. The salt never leaves the machine.
pub fn salted_sha256(salt: &str, value: &str) -> String {
    hex(&Sha256::new()
        .chain_update(salt.as_bytes())
        .chain_update(value.as_bytes())
        .finalize())
}

fn temp_name(path: &Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("telemetry");
    path.with_file_name(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Read an update marker only from a short, private file owned by this user.
pub(crate) fn load_receipt<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = private_file::open_regular(path).ok()?;
    if !private_file::owned_private_regular(&file).ok()? {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(513).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 512 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<std::path::PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        private_file::create_dir(parent, true)?;
    }
    let tmp = temp_name(path);
    let written = private_file::open(&tmp, Create::New).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(tmp)
}

/// Replaces `path` with `bytes` in one step, the file readable only by this user.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = write_temp(path, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Writes `bytes` to `path` only when nothing is there yet, in one step. `Ok(false)`
/// when another process got there first.
pub fn create_private_if_absent(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let tmp = write_temp(path, bytes)?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_version_four_and_distinct() {
        let (a, b) = (uuid_v4(), uuid_v4());
        assert!(is_uuid(&a), "{a}");
        assert_eq!(&a[14..15], "4");
        assert_ne!(a, b);
    }

    #[test]
    fn salted_hash_depends_on_the_salt() {
        assert_ne!(salted_sha256("a", "x"), salted_sha256("b", "x"));
        assert_eq!(salted_sha256("a", "x").len(), 64);
    }
}
