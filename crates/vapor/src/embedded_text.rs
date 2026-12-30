// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Text the CLI decompresses only on request.

use crate::completions::Shell;

const REFERENCE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/reference.z"));
const REFERENCE_SIZE: usize = include!(concat!(env!("OUT_DIR"), "/reference.len"));

fn unreadable() -> String {
    "Cannot read an embedded Vapor resource. Reinstall Vapor.".into()
}

fn decode(bytes: &[u8], size: usize) -> Result<String, String> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size)
        .ok()
        .filter(|text| text.len() == size)
        .and_then(|text| String::from_utf8(text).ok())
        .ok_or_else(unreadable)
}

fn section(range: std::ops::Range<usize>) -> Result<String, String> {
    decode(REFERENCE, REFERENCE_SIZE)?
        .get(range)
        .map(str::to_owned)
        .ok_or_else(unreadable)
}

macro_rules! generated_text {
    ($name:literal) => {
        section(include!(concat!(env!("OUT_DIR"), "/", $name, ".range")))
    };
}

pub(crate) fn help() -> Result<String, String> {
    generated_text!("help")
}

pub(crate) fn connections_help() -> Result<String, String> {
    generated_text!("connections_help")
}

pub(crate) fn opencode_help() -> Result<String, String> {
    generated_text!("opencode_help")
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

pub(crate) fn land_help() -> Result<String, String> {
    generated_text!("land_help")
}

pub(crate) fn msg_help() -> Result<String, String> {
    generated_text!("msg_help")
}

pub(crate) fn prs_help() -> Result<String, String> {
    generated_text!("prs_help")
}

pub(crate) fn monitor_help() -> Result<String, String> {
    generated_text!("monitor_help")
}

pub(crate) fn desktop() -> Result<String, String> {
    decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/desktop.z")),
        include!(concat!(env!("OUT_DIR"), "/desktop.len")),
    )
}

pub(crate) fn session_sample() -> Result<vapor_proto::home::Home, String> {
    let sample = decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/sessions.z")),
        include!(concat!(env!("OUT_DIR"), "/sessions.len")),
    )?;
    serde_json::from_slice(sample.as_bytes())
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
    generated_text!("guide")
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
        assert_eq!(
            connections_help().unwrap(),
            include_str!("connections_help.txt")
        );
        assert_eq!(opencode_help().unwrap(), include_str!("opencode_help.txt"));
        assert_eq!(work_help().unwrap(), include_str!("work_help.txt"));
        assert_eq!(mission_help().unwrap(), include_str!("mission_help.txt"));
        assert_eq!(shepherd_help().unwrap(), include_str!("shepherd_help.txt"));
        assert_eq!(land_help().unwrap(), include_str!("land_help.txt"));
        assert_eq!(msg_help().unwrap(), include_str!("msg_help.txt"));
        assert_eq!(prs_help().unwrap(), include_str!("prs_help.txt"));
        assert_eq!(monitor_help().unwrap(), include_str!("monitor_help.txt"));
    }

    #[test]
    fn the_reference_shares_compression_across_commands() {
        let parts = [
            guide().unwrap(),
            connections_help().unwrap(),
            opencode_help().unwrap(),
            mission_help().unwrap(),
            work_help().unwrap(),
            shepherd_help().unwrap(),
            land_help().unwrap(),
            msg_help().unwrap(),
            prs_help().unwrap(),
            monitor_help().unwrap(),
            help().unwrap(),
            completion(Shell::Bash).unwrap(),
            completion(Shell::Zsh).unwrap(),
            completion(Shell::Fish).unwrap(),
        ];
        let separate: usize = parts
            .iter()
            .map(|text| miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 9).len())
            .sum();
        assert_eq!(REFERENCE_SIZE, parts.iter().map(String::len).sum::<usize>());
        assert!(REFERENCE.len() < separate);
        assert!(section(0..REFERENCE_SIZE + 1).is_err());
    }

    #[test]
    fn reject_truncation_invalid_utf8_and_either_size_mismatch() {
        let bytes = REFERENCE;
        let size = REFERENCE_SIZE;
        assert!(decode(&bytes[..bytes.len() - 1], size).is_err());
        assert!(decode(bytes, size + 1).is_err());
        assert!(decode(bytes, size - 1).is_err());
        let bad_text = miniz_oxide::deflate::compress_to_vec_zlib(&[0xff], 1);
        assert!(decode(&bad_text, 1).is_err());
    }
}
