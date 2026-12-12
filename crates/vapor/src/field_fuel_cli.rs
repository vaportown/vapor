// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use std::io::{Read, Write};
use vapor_store::fuel_field::wire::{self, Operation};

fn route(args: &[String]) -> Option<(Operation, &'static str)> {
    let [op, input] = args else { return None };
    if input != "--stdin" {
        return None;
    }
    Some(match op.as_str() {
        "prepare" => (Operation::Prepare, "/v2/field/fuel-marks/prepare"),
        "save" => (Operation::Save, "/v2/field/fuel-marks/save"),
        "search" => (Operation::Search, "/v2/field/fuel-marks/search"),
        "status" => (Operation::Status, "/v2/field/fuel-marks/status"),
        "forget" => (Operation::Forget, "/v2/field/fuel-marks/forget"),
        _ => return None,
    })
}

// spec[impl fuel.cli.machine-readable]
pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let (op, path) = route(args)
        .ok_or("usage: vapor field fuel-marks (prepare|save|status|search|forget) --stdin")?;
    let home = crate::client::local_person_home("Saving Fuel points in Field")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(16 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Could not read the Field request")?;
    let answer = checked_exchange(op, body, async move |body| {
        let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
        client
            .actor_response(
                "POST",
                path,
                Some(body),
                None,
                None,
                Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
            )
            .await
            .map_err(|_| "The local host could not complete the Field request.".to_owned())
    })
    .await?;
    std::io::stdout()
        .lock()
        .write_all(&answer)
        .map_err(|_| "Could not write the Field result")?;
    Ok(0)
}

/// Admit the request before calling the actor. Only a reply checked against that
/// same request can be written to CLI stdout.
async fn checked_exchange(
    op: Operation,
    input: Vec<u8>,
    send: impl AsyncFnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let body = wire::request(op, input)?;
    let reply = send(&body).await?;
    Ok(wire::reply(op, body, reply)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejects_private_surplus_or_duplicate_input_before_send_and_wrong_scope_on_reply() {
        for body in [
            br#"{"host_id":"studio","project":"a","project":"private_sentinel"}"#.as_slice(),
            br#"{"host_id":"studio","project":"a","private_sentinel":true}"#,
        ] {
            let error = checked_exchange(Operation::Search, body.to_vec(), async |_| {
                panic!("invalid request reached the actor")
            })
            .await
            .unwrap_err();
            assert_eq!(error, "Field request unavailable");
        }
        let id = "1".repeat(32);
        let invalid = serde_json::json!({"items":[{
            "request_id":id,"source":{"host_id":"different","project":"private_sentinel","grant_id":format!("f-{id}"),"mark_id":format!("m-{id}"),"revision":format!("v-{id}")},
            "surface":{"view_id":"sessions","instance_id":"fixture","revision":1,"component_id":"mark"},"comment":"private_sentinel",
            "mark":{"id":format!("m-{id}"),"revision":format!("v-{id}"),"start_secs":100,"measured_microfuel":"10","measured_passes":1,"unpriced_passes":0},"end_secs":200}],"next_before":null});
        let input = br#"{"host_id":"studio","project":"a"}"#.to_vec();
        let error = checked_exchange(Operation::Search, input, async |_| {
            Ok(serde_json::to_vec(&invalid).unwrap())
        })
        .await
        .unwrap_err();
        assert_eq!(error, "Field request unavailable");
    }

    #[test]
    fn accepts_only_the_five_person_routes_with_stdin() {
        for op in ["prepare", "save", "status", "search", "forget"] {
            assert_eq!(
                route(&[op.into(), "--stdin".into()]).map(|(_, path)| path),
                Some(format!("/v2/field/fuel-marks/{op}").as_str())
            );
        }
        assert!(route(&["status".into()]).is_none());
        assert!(route(&["/v2/meta".into(), "--stdin".into()]).is_none());
        assert!(route(&["save".into(), "--host".into(), "other".into()]).is_none());
    }
}
