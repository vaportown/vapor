// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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

    pub fn forget() -> io::Result<()> {
        outside_tests()?;
        platform::forget()
    }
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
        let mut child = command("lookup").stdout(Stdio::piped()).spawn()?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX + 1));
        let read = child
            .stdout
            .take()
            .ok_or_else(invalid)?
            .take((MAX + 1) as u64)
            .read_to_end(&mut bytes);
        let status = child.wait()?;
        read?;
        match status.code() {
            Some(0) if bytes.len() <= MAX => Ok(Some(bytes)),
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
        assert!(original.save().is_err() && Login::load().is_err() && Login::forget().is_err());
    }
}
