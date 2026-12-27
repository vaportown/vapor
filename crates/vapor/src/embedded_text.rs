// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Text the CLI decompresses only on request.

use crate::completions::Shell;

fn decode(bytes: &[u8], size: usize) -> Result<String, String> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size)
        .ok()
        .filter(|text| text.len() == size)
        .and_then(|text| String::from_utf8(text).ok())
        .ok_or_else(|| "Cannot read an embedded Vapor resource. Reinstall Vapor.".into())
}

macro_rules! generated_text {
    ($name:literal) => {
        decode(
            include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".z")),
            include!(concat!(env!("OUT_DIR"), "/", $name, ".len")),
        )
    };
}

pub(crate) fn help() -> Result<String, String> {
    generated_text!("help")
}

pub(crate) fn mission_help() -> Result<String, String> {
    generated_text!("mission_help")
}

pub(crate) fn work_help() -> Result<String, String> {
    generated_text!("work_help")
}

pub(crate) fn shepherd_help() -> Result<String, String> {
    generated_text!("shepherd_help")
}

pub(crate) fn session_sample() -> Result<vapor_proto::home::Home, String> {
    serde_json::from_slice(generated_text!("sessions")?.as_bytes())
        .map_err(|_| "Cannot read the sample sessions. Reinstall Vapor.".into())
}

pub(crate) fn completion(shell: Shell) -> Result<String, String> {
    match shell {
        Shell::Bash => generated_text!("bash"),
        Shell::Zsh => generated_text!("zsh"),
        Shell::Fish => generated_text!("fish"),
    }
}

pub(crate) fn guide() -> Result<String, String> {
    const SIZE: usize = include_bytes!("guide.md").len();
    decode(include_bytes!(concat!(env!("OUT_DIR"), "/guide.z")), SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_completions_match_the_generator_byte_for_byte() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            assert_eq!(
                completion(shell).unwrap(),
                crate::completions::generate(shell)
            );
        }
    }

    #[test]
    fn embedded_sessions_match_the_terminal_fixture() {
        assert_eq!(session_sample().unwrap(), vapor_home::sample::busy());
    }

    #[test]
    fn embedded_text_matches_its_source_byte_for_byte() {
        assert_eq!(guide().unwrap(), include_str!("guide.md"));
        assert_eq!(work_help().unwrap(), include_str!("work_help.txt"));
        assert_eq!(mission_help().unwrap(), include_str!("mission_help.txt"));
        assert_eq!(shepherd_help().unwrap(), include_str!("shepherd_help.txt"));
    }

    #[test]
    fn reject_truncation_invalid_utf8_and_either_size_mismatch() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/guide.z"));
        let size = include_bytes!("guide.md").len();
        assert!(decode(&bytes[..bytes.len() - 1], size).is_err());
        assert!(decode(bytes, size + 1).is_err());
        assert!(decode(bytes, size - 1).is_err());
        let bad_text = miniz_oxide::deflate::compress_to_vec_zlib(&[0xff], 1);
        assert!(decode(&bad_text, 1).is_err());
    }
}
