// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [usage.actions] Read a client's local logins through the daemon.
//! A saved snapshot cannot answer whether the refresh succeeded.

use super::{Duration, ProviderKind, VaporClient, account_room, harness_state, label};
use vapor_proto::{AdditionalUsage, RefreshedLogin};

pub(super) async fn run(provider: ProviderKind, json: bool) -> Result<i32, String> {
    let client = VaporClient::from_env()?;
    let body = serde_json::to_vec(&provider).map_err(|e| e.to_string())?;
    // Allow for the service's 25-second wait for a previous pass, the
    // client's 60-second meter deadline, and saving the readings.
    let (status, body) = crate::shared::send_authenticated(
        &client,
        "POST",
        RefreshedLogin::ROUTE,
        Some(&body),
        Duration::from_secs(100),
    )
    .await?;
    let rows = decode(provider, status, &body)?;
    let complete = !rows.is_empty() && rows.iter().all(|r| r.account.usage.is_some());
    let now = vapor_os::time::now_secs();
    if json {
        let logins: Vec<_> = rows.iter().map(|row| report(row, now)).collect();
        println!(
            "{}",
            serde_json::json!({
                "provider": provider, "complete": complete, "logins": logins,
            })
        );
    } else if rows.is_empty() {
        println!(
            "No local {} login. Run vapor harness ls to see your logins.",
            provider.product_name()
        );
    } else {
        for row in &rows {
            let mut line = format!(
                "{} · {} · {}",
                row.account.id.0,
                state(row),
                account_room(&row.account, now)
            );
            if row.account.usage.is_none() {
                line.push_str(" · No fresh reading");
            }
            if let Some(details) = &row.details {
                line.push_str(&format!(
                    " · {} · {}",
                    details.model,
                    billing(details.additional_usage)
                ));
            }
            println!("{}", label(&line));
        }
    }
    Ok(i32::from(!complete))
}

fn decode(provider: ProviderKind, status: u16, body: &[u8]) -> Result<Vec<RefreshedLogin>, String> {
    match status {
        200 => (),
        404 => return Err("This service can't refresh one client. Check vapor update --check and vapor daemon status.".into()),
        409 => return Err("The login changed or another read is in progress. Try the refresh again.".into()),
        401 | 403 => return Err("This session can't refresh usage on this host.".into()),
        _ => return Err(format!("Vapor couldn't refresh usage (HTTP {status}). Check vapor daemon status.")),
    }
    let invalid = "Vapor couldn't verify the usage refresh reply.";
    let rows: Vec<RefreshedLogin> = serde_json::from_slice(body).map_err(|_| invalid)?;
    if rows.iter().any(|r| {
        r.account.provider != provider || (r.details.is_some() && r.account.usage.is_none())
    }) {
        return Err(invalid.into());
    }
    Ok(rows)
}

fn state(row: &RefreshedLogin) -> &'static str {
    match harness_state(&row.account) {
        "ready" if row.account.usage.is_none() => "unverified",
        other => other,
    }
}

fn report(row: &RefreshedLogin, now: u64) -> serde_json::Value {
    let login = &row.account;
    // Do not print the profile path, account facets, or raw client output.
    serde_json::json!({
        "id": login.id, "state": state(row), "fresh": login.usage.is_some(),
        "summary": account_room(login, now),
        "usage": login.usage,
        "model": row.details.as_ref().map(|d| &d.model),
        "additional_usage": row.details.as_ref().map(|d| d.additional_usage),
    })
}

fn billing(extra: AdditionalUsage) -> String {
    let dollars = |cents: u64| format!("${}.{:02}", cents / 100, cents % 100);
    match extra {
        AdditionalUsage::Disabled => "Additional usage off".into(),
        AdditionalUsage::Limited {
            limit_cents: Some(limit),
            used_cents: Some(used),
        } => format!(
            "Additional usage {} of {} this month",
            dollars(used),
            dollars(limit)
        ),
        AdditionalUsage::Limited { .. } => "Additional usage limit unverified".into(),
        AdditionalUsage::Unlimited => "Unlimited additional usage".into(),
        AdditionalUsage::NoPersonalLimit => "No personal limit on additional usage".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_service_or_an_incomplete_response_cannot_report_success() {
        for (status, reply) in [
            (404, "private"),
            (202, "[]"),
            (409, "private"),
            (403, "private"),
            (200, "{}"),
            (200, "private"),
        ] {
            let err = decode(ProviderKind::Grok, status, reply.as_bytes()).unwrap_err();
            assert!(!err.contains("private"));
        }
        assert!(decode(ProviderKind::Grok, 200, b"[]").unwrap().is_empty());
    }
}
