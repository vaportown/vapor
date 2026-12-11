// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use std::io::{Read, Write};

fn route(args: &[String]) -> Option<&'static str> {
    let [op, input] = args else { return None };
    if input != "--stdin" {
        return None;
    }
    Some(match op.as_str() {
        "prepare" => "/v2/field/fuel-marks/prepare",
        "save" => "/v2/field/fuel-marks/save",
        "search" => "/v2/field/fuel-marks/search",
        "status" => "/v2/field/fuel-marks/status",
        "forget" => "/v2/field/fuel-marks/forget",
        _ => return None,
    })
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let path = route(args)
        .ok_or("usage: vapor field fuel-marks (prepare|save|status|search|forget) --stdin")?;
    let home = crate::client::local_person_home("Saving Fuel points in Field")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(16 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Could not read the Field request")?;
    if body.len() > 16 * 1024 || serde_json::from_slice::<serde_json::Value>(&body).is_err() {
        return Err("Invalid Field request".into());
    }
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let answer = client
        .actor_response(
            "POST",
            path,
            Some(&body),
            None,
            None,
            Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
        )
        .await
        .map_err(|_| "The local host could not complete the Field request.")?;
    if answer.len() > 32 * 1024 || serde_json::from_slice::<serde_json::Value>(&answer).is_err() {
        return Err("Field result unavailable".into());
    }
    std::io::stdout()
        .lock()
        .write_all(&answer)
        .map_err(|_| "Could not write the Field result")?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_the_five_person_routes_with_stdin() {
        for op in ["prepare", "save", "status", "search", "forget"] {
            assert_eq!(
                route(&[op.into(), "--stdin".into()]),
                Some(format!("/v2/field/fuel-marks/{op}").as_str())
            );
        }
        assert!(route(&["status".into()]).is_none());
        assert!(route(&["/v2/meta".into(), "--stdin".into()]).is_none());
        assert!(route(&["save".into(), "--host".into(), "other".into()]).is_none());
    }
}
