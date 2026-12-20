// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Installed Ollama weights only. A cloud alias is not a local model even
//! when the server answering /api/tags is on the loopback interface.

use super::{request::Review, routing::CONTEXT};
use serde_json::{Value, json};

pub const UNREADABLE: &str =
    "Could not read model details from Ollama. Check Ollama and try again.";
pub const NO_TEXT: &str = "This model cannot generate text.";
pub const NO_TOOLS: &str = "This model does not support tools.";
pub const TOO_SHORT: &str = "This model has fewer than 16,384 context tokens.";
pub const UNSUPPORTED: &str =
    "Choose installed Ollama weights with text, tools, and at least 16,384 context tokens.";

pub fn valid(id: &str) -> bool {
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
pub struct Installed {
    pub id: String,
    digest: String,
    size: u64,
}

impl Installed {
    pub fn parse(v: &Value) -> Option<Self> {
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

    pub fn checked(&self, details: &Value) -> Result<Device, &'static str> {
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub weights: Installed,
    pub context: u64,
    pub review: Review,
}

impl Device {
    pub fn tags(&self) -> Value {
        // OpenCode 2.6.4 rejects discovery without every string in its
        // TagsResponse schema. Omit values the broker has not verified.
        json!({"models":[{"name":self.weights.id,"model":self.weights.id,
            "digest":self.weights.digest,"size":self.weights.size,"modified_at":"",
            "details":{"format":"","family":"","parameter_size":"","quantization_level":""}}]})
    }
    pub fn show(&self) -> Value {
        json!({"capabilities":["completion","tools"],"model_info":{"llama.context_length":self.context}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
