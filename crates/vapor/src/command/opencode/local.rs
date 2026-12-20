// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Installed Ollama weights only. A cloud alias is not a local model even
//! when the server answering /api/tags is on the loopback interface.

use super::{api, choose, confirm, model_query};
use hyper::{Response, StatusCode, body::Incoming};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
use vapor_providers::opencode::{request::Review, routing::CONTEXT, usage::LOCAL};

const MISSING: &str =
    "No local Ollama model found. Start Ollama and install a model with tool support.";
const UNREADABLE: &str = "Could not read model details from Ollama. Check Ollama and try again.";
const CHANGED: &str =
    "The selected Ollama model changed. Run vapor opencode --local to select it again.";
const NO_TEXT: &str = "This model cannot generate text.";
const NO_TOOLS: &str = "This model does not support tools.";
const TOO_SHORT: &str = "This model has fewer than 16,384 context tokens.";
const WITHDRAWN: &str = "This model is no longer available.";
const SLOW: &str = "Ollama took too long to report its models. Check Ollama and try again.";
const UNSUPPORTED: &str =
    "Choose installed Ollama weights with text, tools, and at least 16,384 context tokens.";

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

pub(super) fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && !id.to_ascii_lowercase().contains("cloud")
        && id.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        })
}

fn offline(value: &Value) -> bool {
    ["remote_host", "remote_model"]
        .iter()
        .all(|k| matches!(value.get(k), None | Some(Value::Null)) || value[*k] == "")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Installed {
    pub id: String,
    digest: String,
    size: u64,
}

impl Installed {
    fn parse(v: &Value) -> Option<Self> {
        let id = v["name"].as_str().filter(|s| valid(s))?;
        let digest = v["digest"].as_str()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        if hex.len() != 64
            || !hex.bytes().all(|c| c.is_ascii_hexdigit())
            || !offline(v)
            || v.get("model").is_some_and(|m| m != id)
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            digest: digest.into(),
            size: v["size"].as_u64().filter(|n| *n > 0)?,
        })
    }

    fn checked(&self, details: &Value) -> Result<Device, &'static str> {
        if !offline(details) {
            return Err(UNSUPPORTED);
        }
        let capabilities = details["capabilities"]
            .as_array()
            .filter(|entries| entries.iter().all(Value::is_string))
            .ok_or(UNREADABLE)?;
        if !capabilities.iter().any(|c| c == "completion") {
            return Err(NO_TEXT);
        }
        if !capabilities.iter().any(|c| c == "tools") {
            return Err(NO_TOOLS);
        }
        let info = details["model_info"].as_object().ok_or(UNREADABLE)?;
        let context = info
            .iter()
            .filter(|(k, _)| k.ends_with(".context_length"))
            .map(|(_, n)| n.as_u64().unwrap_or_default())
            .min()
            .filter(|n| *n > 0)
            .ok_or(UNREADABLE)?
            .min(CONTEXT);
        if context < 16_384 {
            return Err(TOO_SHORT);
        }
        let parameters = info.get("general.parameter_count").and_then(Value::as_u64);
        // This conservative threshold only restricts the tool menu. Neither
        // parameter count nor a model name can grant automatic authority.
        let review = if parameters.is_some_and(|n| n >= 32_000_000_000) {
            Review::Supervised
        } else {
            Review::ReadOnly
        };
        Ok(Device {
            weights: self.clone(),
            context,
            review,
        })
    }

    async fn verify(&self) -> Result<Device, &'static str> {
        let body = serde_json::to_vec(&json!({"model":self.id})).map_err(|_| UNSUPPORTED)?;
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
        self.checked(&serde_json::from_slice(&data).map_err(|_| UNREADABLE)?)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Device {
    pub weights: Installed,
    pub context: u64,
    pub review: Review,
}

impl Device {
    pub(super) fn tags(&self) -> Value {
        // OpenCode 2.6.4 rejects discovery without every string in its
        // TagsResponse schema. Omit values the broker has not verified.
        json!({"models":[{"name":self.weights.id,"model":self.weights.id,
            "digest":self.weights.digest,"size":self.weights.size,"modified_at":"",
            "details":{"format":"","family":"","parameter_size":"","quantization_level":""}}]})
    }
    pub(super) fn show(&self) -> Value {
        json!({"capabilities":["completion","tools"],"model_info":{"llama.context_length":self.context}})
    }

    pub(super) async fn recheck(&self) -> Result<(), &'static str> {
        let current = list().await?;
        if !current.contains(&self.weights) || self.weights.verify().await? != *self {
            return Err(CHANGED);
        }
        Ok(())
    }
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
        let reason = match timeout(DISCOVERY, model.verify()).await.map_err(|_| SLOW)? {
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

    #[test]
    fn local_selection_distinguishes_incompatible_weights_from_broken_metadata() {
        let item = json!({"name":"model","digest":"a".repeat(64),"size":1024});
        let model = Installed::parse(&item).unwrap();
        let reason = |value: Value| model.checked(&value).unwrap_err();
        assert!(reason(json!({"capabilities":["embedding"]})).contains("generate text"));
        assert!(reason(json!({"capabilities":["completion"]})).contains("support tools"));
        let mut info = json!({"capabilities":["completion","tools"],
            "model_info":{"qwen.context_length":16383}});
        assert!(reason(info.clone()).contains("16,384"));
        info["model_info"]["qwen.context_length"] = 16384.into();
        assert!(model.checked(&info).is_ok());
        info["model_info"]["qwen.context_length"] = "wrong".into();
        assert_eq!(reason(info), UNREADABLE);
        for malformed in [json!(null), json!("tools"), json!(["completion", 3])] {
            assert_eq!(reason(json!({"capabilities":malformed})), UNREADABLE);
        }
    }

    #[test]
    fn local_selection_rejects_remote_aliases_and_constrains_unknown_sizes() {
        let mut item = json!({"name":"vendor/model:4b","digest":"a".repeat(64),"size":1024});
        let weights = Installed::parse(&item).unwrap();
        item["remote_host"] = json!("https://example.org");
        assert!(Installed::parse(&item).is_none());
        let mut show = json!({"capabilities":["completion","tools"],"model_info":{"qwen.context_length":32768}});
        let device = weights.checked(&show).unwrap();
        assert_eq!(device.review, Review::ReadOnly);
        let tags = device.tags();
        let entry = &tags["models"][0];
        assert!(entry["modified_at"].is_string());
        for key in ["format", "family", "parameter_size", "quantization_level"] {
            assert!(entry["details"][key].is_string());
        }
        for (params, review) in [
            (4_000_000_000u64, Review::ReadOnly),
            (32_000_000_000u64, Review::Supervised),
        ] {
            show["model_info"]["general.parameter_count"] = json!(params);
            assert_eq!(weights.checked(&show).unwrap().review, review);
        }
        show["remote_model"] = json!("other");
        assert!(weights.checked(&show).is_err());
        for name in [
            "x:cloud",
            "model-cloud",
            "/path",
            "./model",
            "a\nb",
            "--help",
        ] {
            assert!(!valid(name));
        }
    }
}
