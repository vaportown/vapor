// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A long meeting sends numbered additions. An incomplete or unrecognized
//! line stops the read instead of silently losing a section of the meeting.

use super::SpeechEvent;
use serde::Deserialize;

pub(super) const START: &[u8] = b"meeting-v1\n";
pub(super) const LINE_CAP: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Packet {
    Recording { text: String },
    Confirmed { text: String, sequence: u32 },
    Preview { text: String },
    Finished { text: String, sequence: u32 },
    Error { text: String },
}

pub(super) fn decode(line: &[u8]) -> Option<SpeechEvent> {
    if !line.ends_with(b"\n") || line.len() as u64 > LINE_CAP {
        return None;
    }
    use Packet::*;
    match serde_json::from_slice(line).ok()? {
        Recording { text } if text.is_empty() => Some(SpeechEvent::Recording(text)),
        Preview { text } if text.chars().count() <= 2048 => Some(SpeechEvent::Preview(text)),
        Confirmed { text, sequence }
            if sequence > 0 && (1..=4096).contains(&text.chars().count()) =>
        {
            Some(SpeechEvent::Confirmed {
                sequence,
                words: text,
            })
        }
        Finished { text, sequence } if text.is_empty() => Some(SpeechEvent::Finished(sequence)),
        Error { text } => Some(SpeechEvent::Error(text)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meeting_reader_never_accepts_an_old_helper_or_skips_a_partial_line() {
        for bad in [
            r#"{"kind":"final","text":"prompt"}"#,
            r#"{"kind":"confirmed","text":"body","sequence":0}"#,
            r#"{"kind":"confirmed","text":"body","sequence":2,"extra":"bad"}"#,
            r#"{"kind":"confirmed","text":""}"#,
            r#"{"kind":"finished","text":"other","sequence":1}"#,
        ] {
            assert!(decode(format!("{bad}\n").as_bytes()).is_none());
        }
        let done = r#"{"kind":"finished","text":"","sequence":1}"#;
        assert!(decode(done.as_bytes()).is_none());
        assert_eq!(
            decode(format!("{done}\n").as_bytes()),
            Some(SpeechEvent::Finished(1))
        );
        let too_long = serde_json::json!({"kind":"confirmed","text":"x".repeat(4097),"sequence":1});
        assert!(decode(format!("{too_long}\n").as_bytes()).is_none());
    }
}
