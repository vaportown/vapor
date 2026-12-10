// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Screening determines whether a finished file must stay on its origin.
//! The outcome names the reason and never includes a match or an excerpt.

use crate::FileKind;
use serde::Serialize;
use std::io::{self, BufRead, BufReader, Read};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hold {
    Credential,
    EnvironmentFile,
    PageState,
    TextLineTooLong,
}

fn environment_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == ".env" || name.starts_with(".env.")
}

fn screened_kind(kind: FileKind, bytes: u64) -> bool {
    matches!(
        kind,
        FileKind::Markdown | FileKind::Page | FileKind::Transcript | FileKind::Value
    ) || kind == FileKind::Other && bytes <= 10 * 1024 * 1024
}

pub(crate) fn staged(
    kind: FileKind,
    name: &str,
    source: &crate::Staged,
) -> io::Result<Option<Hold>> {
    use sha2::{Digest, Sha256};
    struct Checked<R> {
        reader: R,
        hash: Sha256,
    }
    impl<R: Read> Read for Checked<R> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.reader.read(out)?;
            self.hash.update(&out[..n]);
            Ok(n)
        }
    }
    if environment_name(name) {
        return Ok(Some(Hold::EnvironmentFile));
    }
    if !screened_kind(kind, source.facts().bytes) {
        return Ok(None);
    }
    let mut checked = Checked {
        reader: source.reader()?.take(source.facts().bytes + 1),
        hash: Sha256::new(),
    };
    let result = screen(kind, name, source.facts().bytes, &mut checked)?;
    // A clearance applies only to the exact staged content. A hold may have
    // stopped on the first match and already prevents transfer.
    if result.is_none() && crate::objects::hex(&checked.hash.finalize()) != source.facts().sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file changed during screening",
        ));
    }
    Ok(result)
}

pub fn screen(
    kind: FileKind,
    name: &str,
    bytes: u64,
    reader: impl Read,
) -> io::Result<Option<Hold>> {
    if environment_name(name) {
        return Ok(Some(Hold::EnvironmentFile));
    }
    if !screened_kind(kind, bytes) {
        return Ok(None);
    }
    let mut pending_field = false;
    let mut source = BufReader::new(reader);
    let mut line = Vec::new();
    const LIMIT: u64 = 65536;
    loop {
        line.clear();
        let n = source
            .by_ref()
            .take(LIMIT + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(None);
        }
        if n as u64 > LIMIT {
            return Ok(Some(Hold::TextLineTooLong));
        }
        let text = String::from_utf8_lossy(&line);
        if vapor_store::scrub::scrub_text_secrets(&text).1 != 0
            || has_sensitive_assignment(&text)
            || sensitive_json_key(&line, &mut pending_field)
        {
            return Ok(Some(Hold::Credential));
        }
        if kind == FileKind::Page {
            let s = text.to_ascii_lowercase();
            if s.contains("<script")
                || s.contains("type=\"hidden\"")
                || s.contains("type='hidden'")
                || (s.contains("<meta") && s.contains("token"))
            {
                return Ok(Some(Hold::PageState));
            }
        }
    }
}

/// JSON allows whitespace (including newlines) between a quoted key and its colon.
fn sensitive_json_key(line: &[u8], pending: &mut bool) -> bool {
    let mut at = 0;
    while at < line.len() {
        let b = line[at];
        if b.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if std::mem::take(pending) && b == b':' {
            return true;
        }
        if b != b'"' {
            at += 1;
            continue;
        }
        let start = at;
        at += 1;
        while at < line.len() {
            match line[at] {
                b'\\' => at = (at + 2).min(line.len()),
                b'"' => {
                    at += 1;
                    *pending =
                        serde_json::from_slice::<std::borrow::Cow<'_, str>>(&line[start..at])
                            .is_ok_and(|name| vapor_store::scrub::sensitive_field_name(&name));
                    break;
                }
                _ => at += 1,
            }
        }
    }
    false
}

fn has_sensitive_assignment(line: &str) -> bool {
    let s = line
        .trim_start()
        .strip_prefix("export ")
        .unwrap_or_else(|| line.trim_start());
    if let Some((name, value)) = s.split_once('=') {
        let name = name.trim().to_ascii_uppercase();
        if !value.trim().is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && [
                "TOKEN",
                "PASSWORD",
                "SECRET",
                "API_KEY",
                "ACCESS_KEY",
                "PRIVATE_KEY",
            ]
            .iter()
            .any(|word| name.ends_with(word))
        {
            return true;
        }
    }
    if let Ok(mut json) = serde_json::from_str::<serde_json::Value>(s) {
        return vapor_store::scrub::scrub_secrets(&mut json) > 0;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn holds_report_only_the_kind_of_match() {
        for (kind, name, text, expected) in [
            (
                FileKind::Other,
                ".env.local",
                "A=B",
                Some(Hold::EnvironmentFile),
            ),
            (
                FileKind::Markdown,
                "note.md",
                "prefix AKIA12345678example",
                Some(Hold::Credential),
            ),
            (
                FileKind::Value,
                "file",
                "export VAPOR_TEST_API_KEY = synthetic",
                Some(Hold::Credential),
            ),
            (
                FileKind::Page,
                "dump.html",
                "<script>var data={}</script>",
                Some(Hold::PageState),
            ),
            (
                FileKind::Transcript,
                "words.txt",
                "{\n  ordinary words\n}",
                None,
            ),
        ] {
            assert_eq!(
                screen(kind, name, text.len() as u64, text.as_bytes()).unwrap(),
                expected
            );
        }
        assert_eq!(
            screen(FileKind::Image, ".ENV.production", 3, b"x=y".as_slice()).unwrap(),
            Some(Hold::EnvironmentFile)
        );
        let multiline = br#"{
            "access_\u0074oken"
            :
            "synthetic"
        }"#;
        assert_eq!(
            screen(
                FileKind::Value,
                "value.json",
                multiline.len() as u64,
                multiline.as_slice()
            )
            .unwrap(),
            Some(Hold::Credential)
        );
        let long = vec![b'x'; 65538];
        assert_eq!(
            screen(
                FileKind::Markdown,
                "file",
                long.len() as u64,
                long.as_slice()
            )
            .unwrap(),
            Some(Hold::TextLineTooLong)
        );
    }
}
