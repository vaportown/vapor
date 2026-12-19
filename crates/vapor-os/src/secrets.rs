// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where connection secrets are kept, and the one type that holds a secret in memory.
//!
//! A connection is a credential the person registers with Vapor. Its value, and
//! everything that decides where the value may be sent, live in one protected item in
//! the platform's secret store, never in `vapor.db`. This module is the store's only
//! door:
//!
//! - [`SecretBytes`] holds a secret (a value, or a whole protected item). It implements
//!   neither `Debug`, `Display`, `Clone`, nor `Serialize`, and zeroes its memory when it
//!   is dropped. A repository test fails when a file outside the few that handle
//!   values names it.
//! - [`SecretStore`] is the store: put, get, delete, and list items by key.
//! - [`open_for_daemon`] picks the store once, at run time. A build for tests (this
//!   crate's own, or any build with the `test-store` feature, which every workspace
//!   test build has through the daemon's dev-dependencies) only ever returns the
//!   in-memory store: the function that opens a platform store panics in such a build
//!   before it asks the operating system anything.
//! - [`read_hidden`] and [`read_stdin`] read a value the person types or pipes, without
//!   echo and without a buffer this module does not zero.
//! - [`protect_process`] keeps a process that holds secrets out of core dumps and away
//!   from debuggers, where the platform allows it.
//!
//! Platform stores: the file store (one `0600` file per item in a
//! `0700` folder) on Linux. The macOS keychain item, the Linux Secret Service, and the
//! Windows DPAPI file are not built yet; on those platforms [`open_for_daemon`]
//! answers [`io::ErrorKind::Unsupported`].

#[cfg(any(target_os = "linux", all(test, unix)))]
mod file;
mod harden;
#[cfg(any(test, feature = "test-store"))]
mod memory;
pub mod openrouter;
mod prompt;

use std::io;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
pub use zeroize::{Zeroize, Zeroizing};

pub use harden::{Protection, protect_process};
pub use prompt::{has_terminal, read_hidden, read_stdin};

/// Whether this build is a test build: one where [`open_for_daemon`] returns only the
/// in-memory store and a platform store cannot be opened.
pub const TEST_BUILD: bool = cfg!(any(test, feature = "test-store"));

/// The run-time flag a test build reads to pick its store. Only `memory` (the default
/// when it is unset) is honoured. Release builds do not contain this name.
#[cfg(any(test, feature = "test-store"))]
pub const TEST_STORE_ENV: &str = "VAPOR_TEST_SECRET_STORE";

/// The longest secret [`read_hidden`] and [`read_stdin`] accept, in bytes.
pub const MAX_VALUE_BYTES: usize = 8 * 1024;

/// The longest protected item a store accepts, in bytes.
pub const MAX_ITEM_BYTES: usize = 64 * 1024;

/// Bytes that are a secret. Zeroed on drop; never printed, cloned, or serialized.
pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    /// Takes ownership of bytes already held in a zeroing buffer.
    pub fn from_zeroizing(bytes: Zeroizing<Vec<u8>>) -> Self {
        Self(bytes)
    }

    /// Copies `bytes` into a new buffer of exactly their length, so no larger
    /// allocation is left behind by growth.
    pub fn copy_of(bytes: &[u8]) -> Self {
        let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
        out.extend_from_slice(bytes);
        Self(out)
    }

    /// Decodes standard base64, padded or not. `None` when `text` is not base64.
    pub fn from_base64(text: &str) -> Option<Self> {
        let engine = &base64::engine::general_purpose::STANDARD_NO_PAD;
        let text = text.trim_end_matches('=');
        let mut out = Zeroizing::new(vec![0u8; base64::decoded_len_estimate(text.len())]);
        let len = engine.decode_slice(text.as_bytes(), &mut out[..]).ok()?;
        out.truncate(len);
        Some(Self(out))
    }

    /// `len` bytes from the operating system's secure random source.
    pub fn random(len: usize) -> io::Result<Self> {
        let mut out = Zeroizing::new(vec![0u8; len]);
        fill_random(&mut out)?;
        Ok(Self(out))
    }

    /// The bytes, for the few callers that must read them.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Standard base64 with padding, in a zeroing string of exactly its length.
    pub fn to_base64(&self) -> Zeroizing<String> {
        let engine = &base64::engine::general_purpose::STANDARD;
        let len = base64::encoded_len(self.0.len(), true).unwrap_or(0);
        let mut out = Zeroizing::new(String::with_capacity(len));
        engine.encode_string(&self.0[..], &mut out);
        out
    }

    /// Whether both hold the same bytes. Compares every byte whatever the first
    /// difference, but the lengths first: for two entries the same person typed, not
    /// for checking a guess against a stored secret (use [`Self::same_under`]).
    pub fn same_as(&self, other: &SecretBytes) -> bool {
        if self.0.len() != other.0.len() {
            return false;
        }
        same_bytes(&self.0, &other.0)
    }

    /// Whether both hold the same bytes, decided by comparing their HMAC-SHA-256 under
    /// `key` in constant time: two digests of fixed length, so neither the time taken
    /// nor the answer's path depends on where the bytes differ or on their lengths.
    pub fn same_under(&self, other: &SecretBytes, key: &SecretBytes) -> bool {
        let mine = Zeroizing::new(hmac_sha256(key.expose(), &self.0));
        let theirs = Zeroizing::new(hmac_sha256(key.expose(), &other.0));
        same_bytes(&mine[..], &theirs[..])
    }

    /// The first 8 hex digits of HMAC-SHA-256 over these bytes under `key`: a keyed
    /// fingerprint the person can compare on this host, useless for testing guesses
    /// anywhere else.
    pub fn fingerprint(&self, key: &SecretBytes) -> String {
        hmac_sha256(key.expose(), &self.0)[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Compares two slices of equal length without stopping at the first difference.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0 && a.len() == b.len()
}

/// HMAC-SHA-256 (RFC 2104), with every keyed buffer zeroed when dropped.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};
    let mut block = Zeroizing::new([0u8; 64]);
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = Zeroizing::new([0x36u8; 64]);
    let mut outer_pad = Zeroizing::new([0x5cu8; 64]);
    for i in 0..64 {
        inner_pad[i] ^= block[i];
        outer_pad[i] ^= block[i];
    }
    let inner = Sha256::new()
        .chain_update(&inner_pad[..])
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(&outer_pad[..])
        .chain_update(inner)
        .finalize()
        .into()
}

/// Fills `out` from the operating system's secure random source.
pub fn fill_random(out: &mut [u8]) -> io::Result<()> {
    use rand::TryRngCore as _;
    rand::rngs::OsRng
        .try_fill_bytes(out)
        .map_err(|_| io::Error::other("the system's random source failed"))
}

/// Which store holds the protected items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// In memory, for test builds only.
    Memory,
    /// One private file per item.
    File,
}

impl Backend {
    /// The name the daemon's status route reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::File => "file",
        }
    }
}

/// A store of protected items, by key. Keys are 1 to 96 bytes of lowercase ASCII
/// letters, digits, `_`, and `-`; anything else is refused with
/// [`io::ErrorKind::InvalidInput`]. Errors never carry an item's bytes.
pub trait SecretStore: Send + Sync {
    /// Which store this is.
    fn backend(&self) -> Backend;
    /// Creates or replaces the item at `key`.
    fn put(&self, key: &str, item: &SecretBytes) -> io::Result<()>;
    /// The item at `key`, if there is one.
    fn get(&self, key: &str) -> io::Result<Option<SecretBytes>>;
    /// Deletes the item at `key`. Returns whether it was there.
    fn delete(&self, key: &str) -> io::Result<bool>;
    /// Every key, sorted.
    fn keys(&self) -> io::Result<Vec<String>>;
}

/// Whether `key` may name an item.
pub fn valid_key(key: &str) -> bool {
    (1..=96).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn check_key(key: &str) -> io::Result<()> {
    if valid_key(key) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a secret store key is 1 to 96 lowercase letters, digits, '_', or '-'",
        ))
    }
}

fn check_item(item: &SecretBytes) -> io::Result<()> {
    if item.len() > MAX_ITEM_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a protected item is at most 64 KiB",
        ));
    }
    Ok(())
}

/// Opens the store the daemon keeps its connections in. `data_folder` is the folder
/// that holds the daemon's `vapor.db`; the file store keeps its items in a
/// `connections` folder beside it.
///
/// In a test build this is always the in-memory store: [`TEST_STORE_ENV`] may be
/// unset or `memory`, and any other value is refused. No test build reaches a platform
/// store from here.
pub fn open_for_daemon(data_folder: Option<&Path>) -> io::Result<Arc<dyn SecretStore>> {
    #[cfg(any(test, feature = "test-store"))]
    {
        let _ = data_folder;
        test_store(std::env::var(TEST_STORE_ENV).ok().as_deref())
    }
    #[cfg(not(any(test, feature = "test-store")))]
    {
        platform_store(data_folder)
    }
}

/// The store a test build uses, as the flag's value picks it.
#[cfg(any(test, feature = "test-store"))]
fn test_store(flag: Option<&str>) -> io::Result<Arc<dyn SecretStore>> {
    match flag.map(str::trim) {
        None | Some("") | Some("memory") => Ok(Arc::new(memory::MemoryStore::default())),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a test build keeps connections only in memory: set VAPOR_TEST_SECRET_STORE to memory or leave it unset",
        )),
    }
}

/// The platform's store. Panics in a test build, before it touches anything.
#[cfg_attr(any(test, feature = "test-store"), allow(dead_code))]
fn platform_store(data_folder: Option<&Path>) -> io::Result<Arc<dyn SecretStore>> {
    if TEST_BUILD {
        panic!("a test build never opens a platform secret store");
    }
    let folder = data_folder.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "a daemon without a data folder has no connection store",
        )
    })?;
    #[cfg(target_os = "linux")]
    {
        Ok(Arc::new(file::FileStore::at(folder.join("connections"))?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = folder;
        Err(crate::unsupported("the connection store"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_build_opens_only_the_memory_store() {
        const _: () = assert!(TEST_BUILD, "this crate's tests are a test build");
        for flag in [None, Some(""), Some("memory"), Some(" memory ")] {
            let store = test_store(flag).unwrap();
            assert_eq!(store.backend(), Backend::Memory, "{flag:?}");
        }
        for flag in ["file", "keychain", "secret-service", "dpapi", "real"] {
            let err = test_store(Some(flag)).err().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{flag}");
        }
        let store = open_for_daemon(Some(Path::new("/nonexistent"))).unwrap();
        assert_eq!(store.backend(), Backend::Memory);
    }

    // The panic is the function's first statement, so nothing is asked of the system.
    #[test]
    #[should_panic(expected = "never opens a platform secret store")]
    fn a_test_build_panics_before_opening_a_platform_store() {
        let _ = platform_store(Some(Path::new("/nonexistent")));
    }

    #[test]
    fn base64_round_trips_and_refuses_other_text() {
        let value = SecretBytes::copy_of(b"vcanary_0123456789abcdef");
        let text = value.to_base64();
        assert!(SecretBytes::from_base64(&text).unwrap().same_as(&value));
        assert!(SecretBytes::from_base64(text.trim_end_matches('=')).is_some());
        assert!(SecretBytes::from_base64("not base64!").is_none());
        assert!(SecretBytes::from_base64("").unwrap().is_empty());
    }

    #[test]
    fn same_as_compares_length_and_bytes() {
        let a = SecretBytes::copy_of(b"abcdefghijkl");
        assert!(a.same_as(&SecretBytes::copy_of(b"abcdefghijkl")));
        assert!(!a.same_as(&SecretBytes::copy_of(b"abcdefghijkm")));
        assert!(!a.same_as(&SecretBytes::copy_of(b"abcdefghijk")));
    }

    #[test]
    fn same_under_compares_keyed_digests() {
        let key = SecretBytes::copy_of(&[7u8; 32]);
        let a = SecretBytes::copy_of(b"abcdefghijkl");
        assert!(a.same_under(&SecretBytes::copy_of(b"abcdefghijkl"), &key));
        assert!(!a.same_under(&SecretBytes::copy_of(b"abcdefghijkm"), &key));
        assert!(!a.same_under(&SecretBytes::copy_of(b"abcdefghijk"), &key));
        assert!(!a.same_under(&SecretBytes::copy_of(b""), &key));
    }

    #[test]
    fn the_fingerprint_is_keyed_and_short() {
        let value = SecretBytes::copy_of(b"vcanary_0123456789abcdef");
        let one = SecretBytes::copy_of(&[1u8; 32]);
        let two = SecretBytes::copy_of(&[2u8; 32]);
        let fp = value.fingerprint(&one);
        assert_eq!(fp.len(), 8);
        assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fp, value.fingerprint(&one));
        assert_ne!(fp, value.fingerprint(&two));
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test case 6: a key longer than the block is hashed first.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn random_bytes_differ() {
        let a = SecretBytes::random(32).unwrap();
        let b = SecretBytes::random(32).unwrap();
        assert_eq!(a.len(), 32);
        assert!(!a.same_as(&b));
    }

    #[test]
    fn keys_are_checked() {
        for good in ["cn_01jf3k", "rt_abc-def", "a"] {
            assert!(valid_key(good), "{good}");
        }
        for bad in ["", "Upper", "a/b", "../x", "a.json", &"x".repeat(97)] {
            assert!(!valid_key(bad), "{bad}");
        }
    }

    /// Every file that may name the secret type. The value lives in the daemon, which
    /// reads and writes protected items, and passes through the CLI on its way there.
    const MAY_NAME_SECRET_BYTES: &[&str] = &[
        "crates/vapor-os/src/secrets.rs",
        "crates/vapor-os/src/secrets/",
        "crates/vapord/src/connections.rs",
        "crates/vapord/src/connections/",
        "crates/vapor/src/connection_cli.rs",
    ];

    fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// The scan rule: only the listed files name the secret type, and no file outside
    /// this module names the store's platform constructors (which are private, so the
    /// compiler refuses a call from elsewhere; this keeps it that way).
    #[test]
    fn only_listed_files_name_the_secret_type_or_a_platform_store() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        rust_files(&root.join("crates"), &mut files);
        assert!(files.len() > 50, "the scan found the workspace's sources");
        let check = |path: &std::path::PathBuf| {
            let mut named = Vec::new();
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let inside = rel.starts_with("crates/vapor-os/src/secrets");
            let secret = concat!("Secret", "Bytes");
            if text.contains(secret) && !MAY_NAME_SECRET_BYTES.iter().any(|p| rel.starts_with(p)) {
                named.push(format!("{rel} names {secret}"));
            }
            if text.contains(concat!("secrets::", "*")) || text.contains(concat!("secrets::{", "*"))
            {
                named.push(format!("{rel} imports the secrets module whole"));
            }
            if text.contains(concat!("open_for", "_daemon"))
                && !inside
                && rel != "crates/vapord/src/connections.rs"
            {
                named.push(format!("{rel} opens the daemon's secret store"));
            }
            for constructor in [
                concat!("platform", "_store"),
                concat!("File", "Store"),
                concat!("Memory", "Store"),
            ] {
                if !inside && text.contains(constructor) {
                    named.push(format!("{rel} names {constructor}"));
                }
            }
            named
        };
        // The sources are read on a few threads, to keep this test well inside the
        // timed run.
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
        let chunk = files.len().div_ceil(threads);
        let named: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = files
                .chunks(chunk)
                .map(|part| scope.spawn(move || part.iter().flat_map(check).collect::<Vec<_>>()))
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });
        assert!(named.is_empty(), "{named:#?}");
    }

    /// The text of one `[section]` of a manifest, up to the next section.
    fn section<'a>(manifest: &'a str, name: &str) -> &'a str {
        let header = format!("[{name}]");
        let Some(start) = manifest.lines().position(|l| l.trim() == header) else {
            return "";
        };
        let lines: Vec<&str> = manifest.lines().collect();
        let end = lines[start + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map_or(lines.len(), |i| start + 1 + i);
        let from = lines[..=start].iter().map(|l| l.len() + 1).sum::<usize>();
        let to = lines[..end].iter().map(|l| l.len() + 1).sum::<usize>();
        &manifest[from.min(manifest.len())..to.min(manifest.len())]
    }

    /// The scan rule for test builds: every crate that builds the daemon names the
    /// test store in its dev-dependencies, so `cargo test -p <that crate>` builds the
    /// daemon with only the in-memory store, as a workspace test build does.
    #[test]
    fn every_crate_that_builds_the_daemon_tests_with_the_test_store() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut missing = Vec::new();
        let mut builders = 0;
        for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
            let Ok(manifest) = std::fs::read_to_string(entry.path().join("Cargo.toml")) else {
                continue;
            };
            let crate_name = entry.file_name().to_string_lossy().into_owned();
            let builds_daemon = crate_name == "vapord"
                || ["dependencies", "build-dependencies"].iter().any(|s| {
                    section(&manifest, s)
                        .lines()
                        .any(|l| l.trim_start().starts_with("vapord "))
                });
            if !builds_daemon {
                continue;
            }
            builders += 1;
            let dev = section(&manifest, "dev-dependencies");
            let covered = dev
                .lines()
                .any(|l| l.trim_start().starts_with("vapor-os ") && l.contains("\"test-store\""));
            if !covered {
                missing.push(crate_name);
            }
        }
        assert!(
            builders >= 2,
            "the scan found the daemon and a crate that builds it"
        );
        assert!(
            missing.is_empty(),
            "add vapor-os with the test-store feature to the dev-dependencies of {missing:?}"
        );
    }
}
