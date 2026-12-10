// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Reading a secret the person types or pipes.
//!
//! Both readers read straight from the file descriptor, one buffer of fixed capacity
//! and no buffered reader in between, so the only copy in this process is the
//! [`SecretBytes`] they return. The terminal's own line buffer is the kernel's.

use std::io;

use zeroize::Zeroizing;

use super::{MAX_VALUE_BYTES, SecretBytes};

fn too_long() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the value is longer than 8 KiB",
    )
}

/// Drops one line ending (`\n` or `\r\n`) from the end of `buf`.
fn trim_line_end(buf: &mut Zeroizing<Vec<u8>>) {
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
}

/// Reads bytes from `read` into one buffer of fixed capacity until `stop` says so or
/// the input ends. Longer than [`MAX_VALUE_BYTES`] is refused.
fn read_into(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    stop_at_newline: bool,
) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut buf = Zeroizing::new(Vec::with_capacity(MAX_VALUE_BYTES + 2));
    let mut byte = Zeroizing::new([0u8; 1]);
    loop {
        match read(&mut byte[..]) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
        if buf.len() > MAX_VALUE_BYTES {
            return Err(too_long());
        }
        buf.push(byte[0]);
        if stop_at_newline && byte[0] == b'\n' {
            break;
        }
    }
    trim_line_end(&mut buf);
    if buf.len() > MAX_VALUE_BYTES {
        return Err(too_long());
    }
    Ok(buf)
}

/// Prints `prompt` on the controlling terminal and reads one line from it with echo
/// off. Echo is restored before this returns, whatever happened.
pub fn read_hidden(prompt: &str) -> io::Result<SecretBytes> {
    #[cfg(unix)]
    {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsRawFd as _;

        let mut tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no terminal to read the value from; pipe it with --value-stdin",
                )
            })?;
        let fd = tty.as_raw_fd();
        // SAFETY: termios is plain data; tcgetattr fills it for an open descriptor.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Err(io::Error::last_os_error());
        }
        struct Restore(i32, libc::termios);
        impl Drop for Restore {
            fn drop(&mut self) {
                // SAFETY: restores the settings read above on the same descriptor.
                unsafe { libc::tcsetattr(self.0, libc::TCSAFLUSH, &self.1) };
            }
        }
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        quiet.c_lflag |= libc::ECHONL;
        // SAFETY: sets settings derived from the ones read above.
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let restore = Restore(fd, saved);
        tty.write_all(prompt.as_bytes())?;
        tty.flush()?;
        let line = read_into(|buf| tty.read(buf), true);
        drop(restore);
        Ok(SecretBytes::from_zeroizing(line?))
    }
    #[cfg(not(unix))]
    {
        let _ = prompt;
        Err(crate::unsupported("reading a hidden value"))
    }
}

/// Reads the whole of standard input as the value, dropping one final line ending.
pub fn read_stdin() -> io::Result<SecretBytes> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        use std::os::fd::FromRawFd as _;
        // SAFETY: descriptor 0 stays open for the process; ManuallyDrop keeps this
        // handle from closing it.
        let mut stdin = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(0) });
        Ok(SecretBytes::from_zeroizing(read_into(
            |buf| stdin.read(buf),
            false,
        )?))
    }
    #[cfg(not(unix))]
    {
        use std::io::Read as _;
        let mut stdin = io::stdin().lock();
        Ok(SecretBytes::from_zeroizing(read_into(
            |buf| stdin.read(buf),
            false,
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(input: &[u8], stop: bool) -> io::Result<Zeroizing<Vec<u8>>> {
        let mut at = 0;
        read_into(
            |buf| {
                if at == input.len() {
                    return Ok(0);
                }
                buf[0] = input[at];
                at += 1;
                Ok(1)
            },
            stop,
        )
    }

    #[test]
    fn a_line_ends_at_its_newline() {
        assert_eq!(&feed(b"abc\r\nrest", true).unwrap()[..], b"abc");
        assert_eq!(&feed(b"abc\n", false).unwrap()[..], b"abc");
        assert_eq!(&feed(b"a\nb\n", false).unwrap()[..], b"a\nb");
        assert_eq!(&feed(b"", true).unwrap()[..], b"");
    }

    #[test]
    fn a_value_past_the_limit_is_refused_without_growing_the_buffer() {
        let at_limit = vec![b'x'; MAX_VALUE_BYTES];
        let read = feed(&at_limit, false).unwrap();
        assert_eq!(read.len(), MAX_VALUE_BYTES);
        assert_eq!(read.capacity(), MAX_VALUE_BYTES + 2);
        let over = vec![b'x'; MAX_VALUE_BYTES + 1];
        assert_eq!(
            feed(&over, false).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
