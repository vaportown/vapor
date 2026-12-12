// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local person reviews one phone's rendered form before approving that exact grant.
use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_person_home};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::Read;
use vapor_store::notifications::paired::wire::{
    GrantPage, GrantQuery, Locator, PhoneForm, Prepare, Revoke,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    locator: Locator,
    form: PhoneForm,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Applied {
    applied: bool,
}

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, String> {
    serde_json::from_slice(body).map_err(|_| "Invalid paired notification document".into())
}

pub(super) async fn run(args: &[String]) -> Result<i32, String> {
    const USAGE: &str =
        "Use vapor notification paired <prepare | approve | grants | revoke> --stdin";
    let [op, stdin] = args else {
        return Err(USAGE.into());
    };
    if stdin != "--stdin" || !matches!(op.as_str(), "prepare" | "approve" | "grants" | "revoke") {
        return Err(USAGE.into());
    }
    let home = local_person_home("Paired notification management")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(8193)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the selected input")?;
    if body.len() > 8192 {
        return Err("Paired notification request exceeds 8 KiB".into());
    }
    let mut grants = None;
    let prepare = match op.as_str() {
        "prepare" => {
            let d: Prepare = parsed(&body)?;
            if !d.valid() {
                return Err("Invalid phone review".into());
            }
            Some(d)
        }
        "grants" => {
            let d: GrantQuery = parsed(&body)?;
            if !d.valid() {
                return Err("Invalid notification grant query".into());
            }
            grants = Some(d);
            None
        }
        "approve" if parsed::<Locator>(&body)?.valid() => None,
        "revoke" if parsed::<Revoke>(&body)?.valid() => None,
        _ => return Err("Invalid notification grant".into()),
    };
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let result = client
        .actor_response(
            "POST",
            &format!("/v2/paired-notifications/{op}"),
            Some(&body),
            None,
            None,
            Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
        )
        .await
        .map_err(|_| "The local host could not complete this paired notification operation")?;
    if result.len() > 96 * 1024 {
        return Err("Invalid phone review".into());
    }
    if let Some(d) = prepare {
        let r: Review = parsed(&result)?;
        if !r.locator.valid()
            || !r.form.matches(&r.locator)
            || d.host_id != r.locator.host_id
            || d.device_id != r.locator.device_id
            || d.notification_id != r.locator.notification_id
            || d.seen_updated != r.locator.seen_updated
            || !r.form.request.actions.iter().map(|a| &a.id).eq(&d.actions)
        {
            return Err(
                "The returned review does not match the selected device and notification".into(),
            );
        }
        println!(
            "{}",
            serde_json::to_string(&r).map_err(|_| "Invalid phone review")?
        );
    } else if let Some(query) = grants {
        let page: GrantPage = parsed(&result)?;
        if !page.matches(&query) {
            return Err("The host returned a different page of notification grants".into());
        }
        println!(
            "{}",
            serde_json::to_string(&page).map_err(|_| "Invalid notification grants")?
        );
    } else {
        let r: Applied = parsed(&result)?;
        println!(
            "{}",
            serde_json::to_string(&r).map_err(|_| "Invalid notification receipt")?
        );
    }
    Ok(0)
}
