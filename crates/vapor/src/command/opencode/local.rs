// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Installed Ollama weights only. A cloud alias is not a local model even
//! when the server answering /api/tags is on the loopback interface.

use super::{api, choose, confirm, model_query};
use hyper::{Response, StatusCode, body::Incoming};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
pub(super) use vapor_providers::opencode::local::{Device, valid};
use vapor_providers::opencode::{
    local::{Installed, NO_TEXT, NO_TOOLS, TOO_SHORT, UNREADABLE, UNSUPPORTED, parse_tags},
    usage::LOCAL,
};

const MISSING: &str = "No local Ollama model found. Install one with tool support. On a 32 GB Mac, try ollama pull muse-glimmer-1.5:30b (19 GB).";
const CHANGED: &str =
    "The selected Ollama model changed. Run vapor opencode --local to select it again.";
const WITHDRAWN: &str = "This model is no longer available.";
const SLOW: &str = "Ollama took too long to report its models. Check Ollama and try again.";
// /api/show reports model capacity. The server may load a smaller window.
// Read a short rejection only on the local error path, never on a stream.
// Neither upstream text nor request details may reach the terminal.
pub(super) async fn rejection(response: Response<Incoming>) -> &'static str {
    if response.status() == StatusCode::BAD_REQUEST
        && let Ok(Ok(data)) = timeout(
            Duration::from_secs(1),
            api::bounded(response.into_body(), 4096),
        )
        .await
        && active_context_exceeded(&data)
    {
        return "This prompt exceeds Ollama's active context. Run ollama ps to check the size. Start a shorter conversation or increase the context in Ollama.";
    }
    LOCAL
}

fn active_context_exceeded(body: &[u8]) -> bool {
    // Ollama 0.40.25 gives this error a null code. The type by itself
    // also covers unsupported options and malformed requests.
    let Ok(reply) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let error = &reply["error"];
    error["type"] == "invalid_request_error"
        && error["message"].as_str().is_some_and(|message| {
            message.starts_with(
                "the prompt is longer than the context length currently available to the model",
            )
        })
}

async fn verify(weights: &Installed) -> Result<Device, &'static str> {
    let body = serde_json::to_vec(&json!({"model":weights.id})).map_err(|_| UNSUPPORTED)?;
    let response = api::ollama("/api/show", Some(body.into())).await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Err(WITHDRAWN);
    }
    if !response.status().is_success() {
        return Err(UNREADABLE);
    }
    let data = api::bounded(response.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|_| UNREADABLE)?;
    weights.checked(&serde_json::from_slice(&data).map_err(|_| UNREADABLE)?)
}

pub(super) async fn recheck(device: &Device) -> Result<(), &'static str> {
    let current = list().await?;
    if !current.contains(&device.weights) || verify(&device.weights).await? != *device {
        return Err(CHANGED);
    }
    Ok(())
}

pub(super) async fn select(pin: Option<&str>) -> Result<Option<Device>, String> {
    // Bound discovery only. Do not time the person's choice or
    // loading the model. Never probe every model just to list it.
    const DISCOVERY: Duration = Duration::from_secs(10);
    // A retired pin needs an explicit replacement even if only one model remains.
    let replace = pin.is_some_and(vapor_core::choice::deepseek_flash);
    let pin = pin.filter(|_| !replace);
    loop {
        let models = timeout(DISCOVERY, list()).await.map_err(|_| SLOW)??;
        let ids = models.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let id = if let Some(id) = pin {
            id
        } else if let [id] = ids.as_slice()
            && !replace
        {
            id
        } else {
            eprintln!("Ollama · installed on this computer");
            let Some(id) = choose(&ids, model_query)? else {
                return Ok(None);
            };
            id
        };
        let model = models
            .iter()
            .find(|m| m.id == id)
            .ok_or("That model is unavailable. Run vapor opencode --local.")?;
        let reason = match timeout(DISCOVERY, verify(model)).await.map_err(|_| SLOW)? {
            Ok(device) => return Ok(Some(device)),
            Err(reason) => reason,
        };
        let message = format!("Ollama · {id}\n{reason}");
        if pin.is_some()
            || models.len() == 1
            || !matches!(reason, NO_TEXT | NO_TOOLS | TOO_SHORT | WITHDRAWN)
        {
            return Err(message);
        }
        eprintln!("{message}");
        if !confirm("Choose another local model? [y/N]")? {
            return Ok(None);
        }
    }
}

async fn list() -> Result<Vec<Installed>, &'static str> {
    let response = api::ollama("/api/tags", None).await?;
    if !response.status().is_success() {
        return Err(UNREADABLE);
    }
    let data = api::bounded(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| UNREADABLE)?;
    order_installed(parse_tags(&data)?)
}

fn order_installed(mut models: Vec<Installed>) -> Result<Vec<Installed>, &'static str> {
    models.sort_by(|a, b| a.id.cmp(&b.id));
    if models.is_empty() || models.windows(2).any(|w| w[0].id == w[1].id) {
        return Err(MISSING);
    }
    // Present the pinned builds first without changing an explicit choice
    // or starting a session when the person cancels.
    models.sort_by_key(|item| !item.is_glimmer_1_5());
    Ok(models)
}

#[cfg(test)]
fn installed(value: &Value) -> Result<Vec<Installed>, &'static str> {
    let models: Vec<_> = value["models"]
        .as_array()
        .ok_or(MISSING)?
        .iter()
        .filter_map(Installed::parse)
        .collect();
    order_installed(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    // [prompt.models]
    #[test]
    fn deepseek_flash_is_unavailable_in_the_installed_list() {
        let model = |name: &str| json!({"name":name,"size":5,"digest":"a".repeat(64)});
        let names =
            json!({"models":[model("vendor/deepseek-v4.1-flash:q4"), model("other:latest")]});
        let list = installed(&names).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "other:latest");
    }

    #[test]
    fn glimmer_is_suggested_without_automatic_edits_or_ambiguous_tags() {
        let name = "muse-glimmer-1.5:30b";
        let release = json!({"name":name,"size":19300097401_u64,
            "digest":"48d59e0e5f2db7772de3d77408f35ee67da3ee92d29a181ff4fed31e64c1e156"});
        let other = json!({"name":"abc","size":5,"digest":"c".repeat(64)});
        let mut replacement = release.clone();
        replacement["digest"] = json!("c".repeat(64));
        let list = installed(&json!({"models":[other,release]})).unwrap();
        assert_eq!(list[0].id, name);
        let mut latest = release.clone();
        latest["name"] = json!("muse-glimmer-1.5:latest");
        let mut last = other.clone();
        last["name"] = json!("xyz");
        let both = installed(&json!({"models":[last,latest,other,release]})).unwrap();
        assert_eq!(
            both.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            [name, "muse-glimmer-1.5:latest", "abc", "xyz"]
        );
        assert_eq!(
            installed(&json!({"models":[other,release,replacement]})),
            Err(MISSING)
        );
        let default = super::super::SessionPolicy::default();
        for model in list {
            let device = model.checked(&json!({"capabilities":["completion","tools"],
                "model_info":{"model.context_length":32768,"general.parameter_count":32547797760_u64}})).unwrap();
            let policy = super::super::effective_local_policy(default, &device, false);
            assert_eq!(policy.automation.auto_approve, model.id != name);
            assert_eq!(
                policy.automation.continue_turns,
                default.automation.continue_turns
            );
            assert!(
                super::super::effective_local_policy(default, &device, true)
                    .automation
                    .auto_approve
            );
        }
    }

    #[test]
    fn only_a_local_input_limit_explains_the_loaded_context() {
        let reason =
            "the prompt is longer than the context length currently available to the model";
        let body = |kind, message| {
            serde_json::to_vec(&json!({
                "error":{"type":kind,"message":message,"code":null}
            }))
            .unwrap()
        };
        assert!(active_context_exceeded(&body(
            "invalid_request_error",
            format!("{reason}; extra text")
        )));
        assert!(!active_context_exceeded(&body("other", reason.into())));
        for other in [
            "output limit",
            "model not found",
            "context length is invalid",
            "",
        ] {
            assert!(!active_context_exceeded(&body(
                "invalid_request_error",
                other.into()
            )));
        }
        for invalid in [
            b"{".as_slice(),
            b"null",
            b"[]",
            br#"{"error":{"message":7}}"#,
        ] {
            assert!(!active_context_exceeded(invalid));
        }
    }
}
