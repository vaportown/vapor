// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local operations for the wrapper assigned to a Mission pass.
use crate::{VaporClient, client::http_request_async_with_auth};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use vapor_proto::missions::{Mission, MissionCheckpoint, MissionLaunchContext};
use vapor_providers::mission_receipts;

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "missing HOME".into())
}

async fn private_bytes(
    client: &VaporClient,
    run: &str,
    resource: &str,
    mut body: Value,
) -> Result<Vec<u8>, String> {
    if !client.allows_standalone_view() || std::env::var("VAPOR_TASK_ID").as_deref() != Ok(run) {
        return Err("this command requires the local Mission pass wrapper".into());
    }
    let endpoint = client.endpoint().ok_or("Mission pass requires vapord")?;
    let token = mission_receipts::capability(&home()?, run)
        .map_err(|_| "missing Mission pass capability")?;
    body["capability"] = json!(token);
    let collection = match resource {
        "field/read" | "field/write" | "field/search" | "field/offer" | "field/grade" => "passes",
        _ => "runs",
    };
    let response = http_request_async_with_auth(
        endpoint,
        "POST",
        &format!("/v1/missions/{collection}/{run}/{resource}"),
        Some(&serde_json::to_vec(&body).map_err(|e| e.to_string())?),
        client.bearer_token(),
        Duration::from_secs(2),
        Duration::from_secs(10),
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "vapord returned HTTP {} for this Mission pass",
            response.status
        ));
    }
    Ok(response.body)
}

async fn private_post<T: DeserializeOwned>(
    client: &VaporClient,
    run: &str,
    resource: &str,
    body: Value,
) -> Result<T, String> {
    let bytes = private_bytes(client, run, resource, body).await?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub async fn checkpoint(client: &VaporClient, input: MissionCheckpoint) -> Result<Mission, String> {
    private_post(
        client,
        &input.run_id,
        "checkpoint",
        json!({"checkpoint":input}),
    )
    .await
}

pub async fn launch_context(
    client: &VaporClient,
    run: &str,
) -> Result<MissionLaunchContext, String> {
    private_post(
        client,
        run,
        "context?private_mailbox=v1",
        json!({"pid":std::process::id()}),
    )
    .await
}

pub fn wrapper_finished(run: &str, success: bool) -> Result<(), String> {
    mission_receipts::finish_wrapper(&home()?, run, std::process::id(), success)
        .map_err(|e| e.to_string())
}

pub async fn ask(
    client: &VaporClient,
    question: &str,
) -> Result<vapor_proto::ForumQuestion, String> {
    let run = std::env::var("VAPOR_TASK_ID").map_err(|_| "this command requires a Mission pass")?;
    private_post(client, &run, "question", json!({"question":question})).await
}

fn forum_pass() -> Result<Option<String>, String> {
    std::env::var_os("VAPOR_TASK_ID")
        .map(|id| {
            id.into_string()
                .map_err(|_| "Invalid local Mission pass".to_owned())
        })
        .transpose()
}

async fn local_claim<T: DeserializeOwned>(
    path: &str,
    input: &impl serde::Serialize,
) -> Result<T, String> {
    let home = crate::client::local_person_home("Forum claims")?;
    let local = VaporClient::new(crate::client::DEFAULT_DAEMON_URL, None)?;
    let body = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    let result = local
        .actor_request("POST", path, Some(&body), None, None, || {
            crate::trigger_cli::write_token(true, None, None, Some(&home))
        })
        .await?;
    serde_json::from_value(result).map_err(|e| e.to_string())
}

pub async fn forum_claim(
    client: &VaporClient,
    command: &vapor_proto::forum_claim::ClaimCommand,
) -> Result<vapor_proto::forum_claim::ClaimReceipt, String> {
    if let Some(run) = forum_pass()? {
        return private_post(client, &run, "forum-claim", json!({"command":command})).await;
    }
    local_claim("/v1/forum/claims", command).await
}

pub async fn forum_claim_show(
    client: &VaporClient,
    lookup: &vapor_proto::forum_claim::ClaimLookup,
) -> Result<vapor_proto::forum_claim::ClaimView, String> {
    let view: vapor_proto::forum_claim::ClaimView = if let Some(run) = forum_pass()? {
        private_post(client, &run, "forum-claim-show", json!({"lookup":lookup})).await?
    } else {
        local_claim("/v1/forum/claims/read", lookup).await?
    };
    if view.work_item_id != lookup.work_item_id {
        return Err("The host returned a different Forum work item".into());
    }
    Ok(view)
}

/// A wrapped Mission always addresses its own pass and supplies the capability through the normal private path.
pub(crate) async fn field(resource: &str, request: Value) -> Result<Vec<u8>, String> {
    if !matches!(
        resource,
        "field/read" | "field/write" | "field/search" | "field/offer" | "field/grade"
    ) {
        return Err("A Mission pass can only read or write its granted Field memory".into());
    }
    let run = std::env::var("VAPOR_TASK_ID")
        .map_err(|_| "Field memory needs the assigned Mission pass")?;
    let client = VaporClient::from_env()?;
    private_bytes(&client, &run, resource, json!({"request": request})).await
}

pub(crate) fn reminder_submitted(run: &str) -> std::io::Result<()> {
    let home = home().map_err(std::io::Error::other)?;
    mission_receipts::checkpoint_reminder_submitted(&home, run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::missions::PassContext;

    #[test]
    fn only_the_context_shape_marks_a_private_mailbox_delivery() {
        let ordinary = json!(["private_mailbox_v1", "routine", "/work", false]);
        let private = json!({"private_mailbox_v1": ordinary});
        assert!(matches!(
            serde_json::from_value::<MissionLaunchContext>(ordinary.clone()).unwrap(),
            MissionLaunchContext::Ordinary(_)
        ));
        assert!(matches!(
            serde_json::from_value::<MissionLaunchContext>(private.clone()).unwrap(),
            MissionLaunchContext::Private { .. }
        ));
        assert!(serde_json::from_value::<PassContext>(private).is_err());
        assert!(
            serde_json::from_value::<MissionLaunchContext>(json!({"private_mailbox_v2": ordinary}))
                .is_err()
        );
    }
}
