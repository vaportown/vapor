// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_person_home};
use serde::{Deserialize, de::DeserializeOwned};
use std::io::Read;
use vapor_proto::field_feedback::*;

fn decode<T: DeserializeOwned>(wire: &[u8]) -> Result<T, String> {
    if wire.len() > 8192 {
        return Err("Invalid Field feedback record".into());
    }
    serde_json::from_slice(wire).map_err(|_| "Invalid Field feedback record".into())
}

pub(super) async fn run(op: &str) -> Result<i32, String> {
    let pass = std::env::var_os("VAPOR_TASK_ID").is_some();
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read Field feedback")?;
    let (resource,request)=match (pass,op) {
        (true,"offer") => ("field/offer",serde_json::to_value(decode::<Project>(&bytes)?)),
        (true,"grade") => {
            let a:Answer=decode(&bytes)?;
            if !opaque(&a.receipt_id)||!a.response.valid(){return Err("Invalid Field grade".into())}
            ("field/grade",serde_json::to_value(a))
        }
        (false,"enroll")=>("/v1/field/feedback/enroll",serde_json::to_value(decode::<Enrollment>(&bytes)?)),
        (false,"export")=>("/v1/field/feedback/export",serde_json::to_value(decode::<Project>(&bytes)?)),
        (false,"coverage")=>("/v1/field/feedback/coverage",serde_json::to_value(decode::<Project>(&bytes)?)),
        _=>return Err("The local person manages and exports feedback. Only the assigned Mission pass can request or answer an invitation".into()),
    };
    let request = request.map_err(|_| "Invalid Field feedback request")?;
    let reply = if pass {
        crate::mission_checkpoint::field(resource, request).await?
    } else {
        let home = local_person_home("Field feedback")?;
        let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
        client
            .actor_response(
                "POST",
                resource,
                Some(&bytes),
                None,
                None,
                Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
            )
            .await?
    };
    match op {
        "offer" => {
            let offered: Offer = decode(&reply)?;
            if offered.invitation.as_ref().is_some_and(|i| {
                !opaque(&i.receipt_id)
                    || !opaque(&i.lookup_id)
                    || i.result_count > 16
                    || !(1..=32).contains(&i.eligible_in_pass)
                    || i.enrollment == Mode::Off
                    || i.expires_at == 0
            }) {
                return Err("Invalid Field invitation".into());
            }
            println!(
                "{}",
                serde_json::to_string(&offered).map_err(|_| "Invalid Field invitation")?
            );
        }
        "export" => {
            if reply.len() > 1024 * 1024 {
                return Err("Field cohort exceeds local limit".into());
            }
            let c: Cohort = serde_json::from_slice(&reply).map_err(|_| "Invalid Field cohort")?;
            if !c.valid() {
                return Err("Invalid Field cohort".into());
            }
            println!(
                "{}",
                serde_json::to_string(&c).map_err(|_| "Invalid Field cohort")?
            );
        }
        "coverage" => {
            let summary: Coverage = decode(&reply)?;
            if summary.version != 2 {
                return Err("Unsupported Field coverage version".into());
            }
            println!(
                "{}",
                serde_json::to_string(&summary).map_err(|_| "Invalid Field coverage")?
            );
        }
        _ => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Applied {
                applied: bool,
            }
            if !decode::<Applied>(&reply)?.applied {
                return Err("Field feedback unavailable".into());
            }
            println!("{{\"applied\":true}}");
        }
    }
    Ok(0)
}
