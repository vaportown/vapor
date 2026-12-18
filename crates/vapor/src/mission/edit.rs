// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::time::Duration;
use vapor_proto::missions::edit::{
    MAX_REQUEST, MAX_RESPONSE, Reply, Request, TIMEOUT_SECS, capabilities,
};

fn parse(text: &[u8]) -> Option<Request> {
    if text.len() > MAX_REQUEST || text.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice::<Request>(text)
        .ok()
        .filter(Request::valid)
}

fn response(r: &Request, status: u16, body: &[u8]) -> Option<Reply> {
    if status != 200
        || body.len() > MAX_RESPONSE
        || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
    {
        return None;
    }
    serde_json::from_slice::<Reply>(body)
        .ok()
        .filter(|s| s.valid_for(r))
}

// spec[impl mission.edit.chat]
pub(crate) async fn send(client: &VaporClient, r: &Request) -> Option<Reply> {
    if !r.valid()
        || !client.endpoint().is_some_and(|ep| ep.is_local())
        || [
            "VAPOR_HOST_ID",
            crate::client::AUTH_TOKEN_ENV,
            crate::client::CLOUD_TOKEN_ENV,
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
    {
        return None;
    }
    let home = crate::client::local_person_home("Mission edits").ok()?;
    let token = crate::trigger_cli::write_token(true, None, None, Some(&home)).ok()?;
    let path = format!(
        "/v2/missions/{}/edit",
        crate::client::encode_path_segment(&r.id)
    );
    let body = serde_json::to_vec(r)
        .ok()
        .filter(|s| s.len() <= MAX_REQUEST)?;
    let (status, answer) = client
        .v2_send(
            "POST",
            &path,
            Some(&body),
            Some(&token),
            Duration::from_secs(TIMEOUT_SECS + 5),
        )
        .await
        .ok()?;
    response(r, status, &answer)
}

pub(super) async fn cli(flag: &str) -> Result<i32, String> {
    if flag == "--capabilities" {
        println!("{}", capabilities());
        return Ok(0);
    }
    let request = parse(&read_input_bytes()?).ok_or("Invalid Mission edit request.")?;
    let client = VaporClient::from_env()?;
    let reply=send(&client,&request).await.ok_or("Unable to verify the edit on this Mission’s local host. Check the Mission before retrying.")?;
    println!(
        "{}",
        serde_json::to_string(&reply).map_err(|_| "Invalid Mission response.")?
    );
    Ok(0)
}

#[test]
fn cli_binds_every_reply_to_the_request_and_phase() {
    use serde_json::{Value, to_vec};
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../vapor-proto/fixtures/mission-edit-v1.json"
    ))
    .unwrap();
    for (action, result) in [("preview", "proposal"), ("apply", "applied")] {
        let r = parse(&to_vec(&fixture[action]).unwrap()).unwrap();
        for key in [result, "stale", "unsure", "unavailable"] {
            let body = to_vec(&fixture[key]).unwrap();
            assert!(response(&r, 200, &body).is_some());
            assert!(response(&r, 403, &body).is_none());
            let mut wrong = fixture[key].clone();
            wrong["id"] = "another".into();
            assert!(response(&r, 200, &to_vec(&wrong).unwrap()).is_none());
        }
        let other = if result == "proposal" {
            "applied"
        } else {
            "proposal"
        };
        assert!(response(&r, 200, &to_vec(&fixture[other]).unwrap()).is_none());
        let mut padded = to_vec(&fixture[result]).unwrap();
        padded.resize(MAX_RESPONSE, b' ');
        assert!(response(&r, 200, &padded).is_some());
        padded.push(b' ');
        assert!(response(&r, 200, &padded).is_none());
    }
    assert!(parse(&vec![b' '; MAX_REQUEST + 1]).is_none());
}
