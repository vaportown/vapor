// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_person_home};
use serde::de::DeserializeOwned;
use std::io::Read;
use vapor_proto::{selection_effects::*, session_views::opaque_id};

const LIMIT: usize = 8192;
const INVALID: &str = "Invalid selection request";
const INVALID_REPLY: &str = "Invalid selection receipt from the host";

enum Review {
    Preview(PrepareSelection),
    Status(String),
}

fn decode<T: DeserializeOwned>(bytes: &[u8], error: &'static str) -> Result<T, String> {
    if bytes.len() > LIMIT {
        return Err(error.into());
    }
    serde_json::from_slice(bytes).map_err(|_| error.into())
}

fn review(op: &str, bytes: &[u8]) -> Result<(&'static str, Review), String> {
    match op {
        "prepare" => {
            let r: PrepareSelection = decode(bytes, INVALID)?;
            let SelectionSource::FieldForumQuote { quote_id, revision } = &r.source;
            if !request_id(&r.request_id)
                || !identity_text(&r.host_id, 256)
                || !identity_text(&r.project, 1024)
                || !identity_text(&r.recipient.task_id, 256)
                || !request_id(quote_id)
                || !request_id(revision)
            {
                return Err(INVALID.into());
            }
            Ok(("/v2/selection-effects/prepare", Review::Preview(r)))
        }
        "confirm" => {
            let r: ConfirmSelection = decode(bytes, INVALID)?;
            if !identity_text(&r.host_id, 256)
                || !request_id(&r.request_id)
                || !opaque_id(&r.receipt, "p-")
            {
                return Err(INVALID.into());
            }
            Ok((
                "/v2/selection-effects/confirm",
                Review::Status(r.request_id),
            ))
        }
        "status" | "cancel" => {
            let r: SelectionKey = decode(bytes, INVALID)?;
            if !identity_text(&r.host_id, 256) || !request_id(&r.request_id) {
                return Err(INVALID.into());
            }
            let path = if op == "status" {
                "/v2/selection-effects/status"
            } else {
                "/v2/selection-effects/cancel"
            };
            Ok((path, Review::Status(r.request_id)))
        }
        _ => Err("usage: vapor field selection (prepare|confirm|status|cancel) --stdin".into()),
    }
}

impl Review {
    fn receipt(&self, bytes: &[u8]) -> Result<String, String> {
        match self {
            Self::Preview(request) => {
                let response: SelectionPreview = decode(bytes, INVALID_REPLY)?;
                if !response.matches(request) {
                    return Err(INVALID_REPLY.into());
                }
                serde_json::to_string(&response)
            }
            Self::Status(request_id) => {
                let response: SelectionStatus = decode(bytes, INVALID_REPLY)?;
                if response.request_id != *request_id {
                    return Err(INVALID_REPLY.into());
                }
                serde_json::to_string(&response)
            }
        }
        .map_err(|_| INVALID_REPLY.into())
    }
}

pub(super) async fn run(op: &str) -> Result<i32, String> {
    let home = local_person_home("Selection review")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the selection request")?;
    let (path, review) = review(op, &body)?;
    let answer = VaporClient::new(DEFAULT_DAEMON_URL, None)?
        .actor_response(
            "POST",
            path,
            Some(&body),
            None,
            None,
            Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
        )
        .await?;
    println!("{}", review.receipt(&answer)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_refuses_mixed_recipient_keys_and_mismatched_or_unsafe_host_output() {
        let id = "11111111111111111111111111111111";
        let input = format!(
            r#"{{"host_id":"desk","project":"demo","request_id":"{id}","recipient":{{"session_id":"existing"}},"source":{{"kind":"field_forum_quote","quote_id":"{id}","revision":"{id}"}}}}"#
        );
        let (_, expected) = review("prepare", input.as_bytes()).unwrap();
        for invalid in [
            input.replace(
                r#""session_id":"existing""#,
                r#""session_id":"existing","task_id":"other""#,
            ),
            input.replace(
                r#""project":"demo""#,
                r#""project":"demo","project":"other""#,
            ),
        ] {
            assert!(review("prepare", invalid.as_bytes()).is_err());
        }
        let preview = format!(
            r#"{{"request_id":"{id}","receipt":"p-{id}","expires_at":577,"destination":{{"task_id":"existing","provider":"codex","model":null,"payer":"example"}},"line":"Vapor: Selected passage"}}"#
        );
        assert!(expected.receipt(preview.as_bytes()).is_ok());
        for invalid in [
            preview.replace("existing", "other"),
            preview.replace("example", "exam\u{202e}ple"),
            preview.replace("Selected passage", "Selected @passage"),
            preview.replace(r#""line":"#, r#""line":"other","line":"#),
        ] {
            assert!(expected.receipt(invalid.as_bytes()).is_err());
        }
        let (_, status) = review(
            "status",
            format!(r#"{{"host_id":"desk","request_id":"{id}"}}"#).as_bytes(),
        )
        .unwrap();
        assert!(
            status
                .receipt(br#"{"request_id":"unrelated","phase":"delivered"}"#)
                .is_err()
        );
        assert!(status.receipt(&vec![b' '; LIMIT + 1]).is_err());
    }
}
