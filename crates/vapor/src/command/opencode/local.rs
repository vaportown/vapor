// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Installed Ollama weights only. A cloud alias is not a local model even
//! when the server answering /api/tags is on the loopback interface.

use super::{api, choose, confirm, model_query};
use hyper::{Response, StatusCode, body::Incoming};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
pub(super) use vapor_providers::opencode::local::{Device, valid};
use vapor_providers::opencode::{
    local::{Installed, NO_TEXT, NO_TOOLS, TOO_SHORT, UNREADABLE, UNSUPPORTED},
    usage::LOCAL,
};

const MISSING: &str =
    "No local Ollama model found. Start Ollama and install a model with tool support.";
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
    loop {
        let models = timeout(DISCOVERY, list()).await.map_err(|_| SLOW)??;
        let ids = models.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let id = if let Some(id) = pin {
            id
        } else if let [id] = ids.as_slice() {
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
    let value: Value = serde_json::from_slice(&data).map_err(|_| UNREADABLE)?;
    let mut models: Vec<_> = value["models"]
        .as_array()
        .ok_or(MISSING)?
        .iter()
        .filter_map(Installed::parse)
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    if models.is_empty() || models.windows(2).any(|w| w[0].id == w[1].id) {
        return Err(MISSING);
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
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
