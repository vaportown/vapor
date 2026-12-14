// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! VAPORBK1 | 32-byte salt | (u32 length | ciphertext | 16-byte tag)*.
//! Big-endian lengths exclude tags. The final frame must seal zero bytes.
//! A new random recovery key and salt are generated for every capture. HKDF
//! binds the format to the key. The nonce binds frame order and AAD binds
//! format and length. Frame boundaries are independent of file boundaries.

use ring::{
    aead::{self, Aad, BoundKey, Nonce, NonceSequence, OpeningKey, SealingKey, UnboundKey},
    error::Unspecified,
    hkdf,
    rand::{SecureRandom, SystemRandom},
};
use std::io::{self, Read, Write};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"VAPORBK1";
const FRAME: usize = 1 << 20;
const TAG: usize = 16;

pub(super) fn fresh_key() -> io::Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut key[..])
        .map_err(|_| io::Error::other("could not generate the recovery key"))?;
    Ok(key)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the backup is incomplete, damaged, or uses another key",
    )
}

// spec[impl crypto.at-rest.aes256]
fn derive(key: &[u8; 32], salt: &[u8; 32]) -> io::Result<UnboundKey> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(key);
    Ok(prk
        .expand(&[MAGIC], &aead::AES_256_GCM)
        .map_err(|_| invalid())?
        .into())
}

struct Sequence(u32);
impl NonceSequence for Sequence {
    fn advance(&mut self) -> Result<Nonce, Unspecified> {
        self.0 = self.0.checked_add(1).ok_or(Unspecified)?;
        let mut nonce = [0; aead::NONCE_LEN];
        nonce[8..].copy_from_slice(&self.0.to_be_bytes());
        Ok(Nonce::assume_unique_for_key(nonce))
    }
}

fn aad(length: [u8; 4]) -> Aad<[u8; 12]> {
    let mut bytes = [0; 12];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..].copy_from_slice(&length);
    Aad::from(bytes)
}

pub(super) struct Seal<W> {
    output: W,
    key: SealingKey<Sequence>,
    frame: Zeroizing<Vec<u8>>,
}

impl<W: Write> Seal<W> {
    pub fn new(mut output: W, key: &[u8; 32]) -> io::Result<Self> {
        let salt = fresh_key()?;
        output.write_all(MAGIC)?;
        output.write_all(&salt[..])?;
        Ok(Self {
            output,
            key: SealingKey::new(derive(key, &salt)?, Sequence(0)),
            frame: Zeroizing::new(Vec::with_capacity(FRAME + TAG)),
        })
    }

    fn seal_frame(&mut self) -> io::Result<()> {
        let length = (self.frame.len() as u32).to_be_bytes();
        self.key
            .seal_in_place_append_tag(aad(length), &mut *self.frame)
            .map_err(|_| io::Error::other("could not encrypt the backup"))?;
        self.output.write_all(&length)?;
        self.output.write_all(&self.frame)?;
        self.frame.clear();
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.flush()?;
        self.seal_frame()?;
        self.output.flush()
    }
}

impl<W: Write> Write for Seal<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(FRAME - self.frame.len());
        self.frame.extend_from_slice(&bytes[..n]);
        if self.frame.len() == FRAME {
            self.seal_frame()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.frame.is_empty() {
            self.seal_frame()?;
        }
        self.output.flush()
    }
}

#[derive(Eq, PartialEq)]
enum State {
    Reading,
    Finished,
    Rejected,
}

pub(super) struct Open<R> {
    input: R,
    key: OpeningKey<Sequence>,
    frame: Zeroizing<Vec<u8>>,
    position: usize,
    state: State,
}

impl<R: Read> Open<R> {
    pub fn new(mut input: R, key: &[u8; 32]) -> io::Result<Self> {
        let mut magic = [0; 8];
        let mut salt = [0; 32];
        input.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown backup format",
            ));
        }
        input.read_exact(&mut salt)?;
        Ok(Self {
            input,
            key: OpeningKey::new(derive(key, &salt)?, Sequence(0)),
            frame: Zeroizing::new(Vec::with_capacity(FRAME + TAG)),
            position: 0,
            state: State::Reading,
        })
    }

    fn open_frame(&mut self) -> io::Result<()> {
        // A caller can retry Read after any error. Do not let it read the
        // staging buffer after a failed authentication or an interrupted frame.
        self.state = State::Rejected;
        let mut length = [0; 4];
        self.input.read_exact(&mut length)?;
        let size = u32::from_be_bytes(length) as usize;
        if size > FRAME {
            return Err(invalid());
        }
        self.frame.resize(size + TAG, 0);
        self.input.read_exact(&mut self.frame)?;
        self.key
            .open_in_place(aad(length), &mut self.frame)
            .map_err(|_| invalid())?;
        self.frame.truncate(size);
        self.position = 0;
        if size == 0 {
            if self.input.read(&mut [0])? != 0 {
                return Err(invalid());
            }
            self.state = State::Finished;
        } else {
            self.state = State::Reading;
        }
        Ok(())
    }

    /// The authenticated database determines the exact payload size. A valid
    /// prefix, extra authenticated content, or trailing garbage all fail.
    pub fn finish(mut self) -> io::Result<()> {
        if self.read(&mut [0])? != 0 || self.state != State::Finished {
            return Err(invalid());
        }
        Ok(())
    }
}

impl<R: Read> Read for Open<R> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if self.state == State::Rejected {
            return Err(invalid());
        }
        if dest.is_empty() || self.state == State::Finished {
            return Ok(0);
        }
        if self.position == self.frame.len() {
            self.open_frame()?;
        }
        let n = dest.len().min(self.frame.len() - self.position);
        dest[..n].copy_from_slice(&self.frame[self.position..self.position + n]);
        self.position += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_exhaustion_is_permanent() {
        let mut counter = Sequence(u32::MAX - 1);
        assert!(counter.advance().is_ok());
        assert!(counter.advance().is_err());
        assert!(counter.advance().is_err());
    }

    #[test]
    fn every_truncated_prefix_and_changed_byte_fails_verification() {
        let key = fresh_key().unwrap();
        let mut archive = Vec::new();
        let mut seal = Seal::new(&mut archive, &key).unwrap();
        seal.write_all(b"fixture").unwrap();
        seal.finish().unwrap();
        let check = |bytes: &[u8]| -> io::Result<()> {
            let mut source = Open::new(bytes, &key)?;
            source.read_exact(&mut [0; 7])?;
            source.finish()
        };
        check(&archive).unwrap();
        for index in 0..archive.len() {
            assert!(check(&archive[..index]).is_err());
            archive[index] ^= 1;
            assert!(check(&archive).is_err());
            archive[index] ^= 1;
        }
    }

    // spec[verify crypto.at-rest.aes256]
    #[test]
    fn missing_or_reordered_frames_fail_before_exposing_their_plaintext() {
        let key = fresh_key().unwrap();
        let mut archive = Vec::new();
        let mut seal = Seal::new(&mut archive, &key).unwrap();
        seal.write_all(b"one").unwrap();
        seal.flush().unwrap();
        seal.write_all(b"two").unwrap();
        seal.finish().unwrap();
        let mut output = [0; 6];
        let mut source = Open::new(&archive[..], &key).unwrap();
        source.read_exact(&mut output).unwrap();
        source.finish().unwrap();
        assert_eq!(&output, b"onetwo");
        let header = 8 + 32;
        let width = 4 + 3 + TAG;
        archive[header..header + 2 * width].rotate_left(width);
        let mut source = Open::new(&archive[..], &key).unwrap();
        let mut unread = [0; 3];
        assert!(source.read_exact(&mut unread).is_err());
        assert_eq!(unread, [0; 3]);
        assert!(source.read_exact(&mut unread).is_err());
        assert_eq!(unread, [0; 3]);
        archive[header..header + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(
            Open::new(&archive[..], &key)
                .unwrap()
                .read(&mut unread)
                .is_err()
        );
    }
}
