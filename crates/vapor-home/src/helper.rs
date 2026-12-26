// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [prompt.voice] Restore the signed helper only when it is about to run.

use std::io;

pub(crate) fn unpack(name: &str, packed: &[u8]) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let (size, data) = packed
        .strip_prefix(name.as_bytes())
        .and_then(|p| p.strip_prefix(&[0]))
        .and_then(|p| p.split_first_chunk::<4>())
        .ok_or_else(invalid)?;
    let size = u32::from_le_bytes(*size) as usize;
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, size)
        .ok()
        .filter(|bytes| !bytes.is_empty() && bytes.len() == size)
        .ok_or_else(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_exactly_one_program_of_the_named_size() {
        let bytes = b"test program\0with binary data";
        let mut packed = b"vapor-voice\0".to_vec();
        let size = packed.len();
        packed.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        packed.extend(miniz_oxide::deflate::compress_to_vec_zlib(bytes, 9));
        assert_eq!(unpack("vapor-voice", &packed).unwrap(), bytes);
        assert!(unpack("vapor-guide", &packed).is_err());
        for end in [0, size, size + 2, packed.len() - 1] {
            assert!(unpack("vapor-voice", &packed[..end]).is_err());
        }
        packed[size] += 1;
        assert!(unpack("vapor-voice", &packed).is_err());
        packed[size] -= 2;
        assert!(unpack("vapor-voice", &packed).is_err());
    }
}
