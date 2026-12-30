// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Personal OpenRouter OAuth connection. Its random incarnation and bearer
//! are replaced as a single credential. No plaintext file fallback.

use super::{TEST_BUILD, Zeroizing};
use std::io;

const ID_LEN: usize = 32;
const MAX: usize = ID_LEN + 1024;
/// `scripts/runtime-sizes.py` refuses a release that holds this text.
const IN_TESTS: &str = "A build for tests opens no password store.";

pub struct Login(Zeroizing<Vec<u8>>);

fn invalid() -> io::Error {
    io::Error::other("OpenRouter sign-in is unavailable in the system password store.")
}

/// Refuses in a build for tests.
fn outside_tests() -> io::Result<()> {
    if TEST_BUILD {
        return Err(io::Error::other(std::hint::black_box(IN_TESTS)));
    }
    Ok(())
}

impl Login {
    pub fn new(id: &str, bearer: &[u8]) -> io::Result<Self> {
        if id.len() != ID_LEN
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || !(16..=1024).contains(&bearer.len())
            || !bearer
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b))
        {
            return Err(invalid());
        }
        let mut value = Zeroizing::new(Vec::with_capacity(id.len() + bearer.len()));
        value.extend_from_slice(id.as_bytes());
        value.extend_from_slice(bearer);
        Ok(Self(value))
    }

    fn decode(value: Zeroizing<Vec<u8>>) -> io::Result<Self> {
        let (id, secret) = value.split_at_checked(ID_LEN).ok_or_else(invalid)?;
        Self::new(std::str::from_utf8(id).map_err(|_| invalid())?, secret)
    }

    pub fn id(&self) -> &str {
        std::str::from_utf8(&self.0[..ID_LEN]).expect("hex connection ID")
    }

    pub fn bearer(&self) -> &[u8] {
        &self.0[ID_LEN..]
    }

    /// Verify that the credential helper is installed before opening the
    /// browser. A locked store can subsequently refuse access.
    pub fn store_installed() -> bool {
        !TEST_BUILD && platform::installed()
    }

    pub fn save(&self) -> io::Result<()> {
        outside_tests()?;
        platform::save(&self.0)
    }

    pub fn load() -> io::Result<Option<Self>> {
        outside_tests()?;
        platform::load(false)?.map(Self::decode).transpose()
    }

    /// A background reader may never open a password dialog.
    pub fn load_unattended() -> io::Result<Option<Self>> {
        outside_tests()?;
        platform::load(true)?.map(Self::decode).transpose()
    }

    /// [limit.other-client] Only after the person has enabled paid fallback.
    /// Keep previews and other background work on their own lookup policy.
    pub fn load_for_fallback() -> io::Result<Option<Self>> {
        #[cfg(target_os = "linux")]
        {
            outside_tests()?;
            platform::search_unlocked()
        }
        #[cfg(not(target_os = "linux"))]
        Self::load_unattended()
    }

    pub fn forget() -> io::Result<()> {
        outside_tests()?;
        platform::forget()
    }
}

/// The pipe contains one result from secret-tool search. Parse the fixed
/// header and the field immediately after our label, never a free text match.
#[cfg(any(target_os = "linux", test))]
fn from_search(bytes: &[u8]) -> io::Result<Login> {
    let mut lines = bytes
        .strip_suffix(b"\n")
        .ok_or_else(invalid)?
        .split(|b| *b == b'\n');
    let header = lines.next().ok_or_else(invalid)?;
    if !header.starts_with(b"[")
        || !header.ends_with(b"]")
        || lines.next() != Some(b"label = Vapor for OpenRouter".as_slice())
    {
        return Err(invalid());
    }
    let value = lines
        .next()
        .and_then(|line| line.strip_prefix(b"secret = "))
        .ok_or_else(invalid)?;
    if lines.any(|line| line.starts_with(b"[") || line.starts_with(b"secret = ")) {
        return Err(invalid());
    }
    Login::decode(Zeroizing::new(value.to_vec()))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn installed() -> bool {
        true
    }

    unsafe extern "C" {
        fn vapor_openrouter_copy(output: *mut u8, capacity: usize, background: i32) -> i32;
        fn vapor_openrouter_write(bytes: *const u8, length: usize) -> i32;
        fn vapor_openrouter_forget() -> i32;
    }

    pub fn load(background: bool) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let mut bytes = Zeroizing::new(vec![0; MAX]);
        // SAFETY: the synchronous copy bounds its write by this live buffer.
        match unsafe { vapor_openrouter_copy(bytes.as_mut_ptr(), bytes.len(), background.into()) } {
            0 => Ok(None),
            n if n > 0 && n as usize <= MAX => {
                bytes.truncate(n as usize);
                Ok(Some(bytes))
            }
            _ => Err(invalid()),
        }
    }
    pub fn save(bytes: &[u8]) -> io::Result<()> {
        // SAFETY: Keychain reads this immutable slice only during the call.
        if unsafe { vapor_openrouter_write(bytes.as_ptr(), bytes.len()) } == 1 {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    pub fn forget() -> io::Result<()> {
        // SAFETY: no input pointers. Removes only the dedicated CLI item.
        if unsafe { vapor_openrouter_forget() } == 1 {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    const TOOL: &str = "/usr/bin/secret-tool";

    pub fn installed() -> bool {
        std::fs::metadata(TOOL)
            .is_ok_and(|meta| meta.is_file() && crate::process::is_executable(&meta) == Some(true))
    }

    fn command(action: &str) -> Command {
        let mut cmd = Command::new(TOOL);
        cmd.arg(action)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if action == "store" {
            cmd.arg("--label=Vapor for OpenRouter");
        }
        cmd.args(["application", "town.vapor.cli", "provider", "openrouter"]);
        cmd
    }
    pub fn load(background: bool) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        // secret-tool lookup can ask the person to unlock the collection.
        if background {
            return Err(io::ErrorKind::Unsupported.into());
        }
        read("lookup", MAX)
    }

    pub fn search_unlocked() -> io::Result<Option<Login>> {
        // search without --unlock skips locked secrets. lookup can prompt.
        // Reserve room for the item's label, dates, and attributes.
        read("search", MAX + 4096)?
            .map(|listing| from_search(&listing))
            .transpose()
    }

    fn read(action: &str, limit: usize) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let mut child = command(action).stdout(Stdio::piped()).spawn()?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(limit + 1));
        let read = child
            .stdout
            .take()
            .ok_or_else(invalid)?
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes);
        let status = child.wait()?;
        read?;
        match status.code() {
            Some(0) if bytes.len() <= limit => Ok(Some(bytes)),
            Some(1) if bytes.is_empty() => Ok(None),
            _ => Err(invalid()),
        }
    }
    pub fn save(bytes: &[u8]) -> io::Result<()> {
        let mut child = command("store").stdin(Stdio::piped()).spawn()?;
        let write = child.stdin.take().ok_or_else(invalid)?.write_all(bytes);
        let status = child.wait()?;
        write?;
        if status.success() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    pub fn forget() -> io::Result<()> {
        if command("clear").status()?.success() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;
    pub fn installed() -> bool {
        false
    }
    pub fn load(_: bool) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        Err(invalid())
    }
    pub fn save(_: &[u8]) -> io::Result<()> {
        Err(invalid())
    }
    pub fn forget() -> io::Result<()> {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_is_one_checked_record_and_tests_never_open_the_vault() {
        let id = "01".repeat(16);
        let value = b"synthetic-bearer-material";
        let original = Login::new(&id, value).unwrap();
        let decoded = Login::decode(original.0.clone()).unwrap();
        assert_eq!(decoded.id(), id);
        assert_eq!(decoded.bearer(), value);
        assert!(Login::new(&id, b"cannot contain\nreturns").is_err());
        assert!(Login::new("short", value).is_err());
        assert!(Login::decode(Zeroizing::new(vec![0; MAX + 1])).is_err());
        assert!(!Login::store_installed());
        assert!(Login::load_unattended().is_err());
        assert!(Login::load_for_fallback().is_err());
        assert!(original.save().is_err() && Login::load().is_err() && Login::forget().is_err());
    }

    // [limit.other-client] A locked Linux item can return metadata without
    // its value. Never take a label, an attribute, or a second item for it.
    #[test]
    fn silent_search_requires_one_unlocked_vapor_item() {
        let prefix = "[/1]\nlabel = Vapor for OpenRouter\n";
        let row = format!("secret = {}synthetic-test-value\n", "ab".repeat(16));
        let listing = format!("{prefix}{row}created = test\nmodified = test\n");
        let found = from_search(listing.as_bytes()).unwrap();
        assert_eq!(found.id(), "ab".repeat(16));
        assert_eq!(found.bearer(), b"synthetic-test-value");
        for invalid in [
            format!("{prefix}created = test\n"),
            format!("{prefix}attribute.example = {row}"),
            listing.replace("Vapor for OpenRouter", "Other"),
            listing.repeat(2),
            format!("{prefix}{row}{row}"),
            format!("{prefix}secret = {}\n", "a".repeat(MAX + 1)),
        ] {
            assert!(from_search(invalid.as_bytes()).is_err());
        }
        for end in 0..prefix.len() + row.len() {
            assert!(from_search(&listing.as_bytes()[..end]).is_err());
        }
    }
}
