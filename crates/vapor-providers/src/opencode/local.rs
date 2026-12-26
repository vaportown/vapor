// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Installed Ollama weights only. A cloud alias is not a local model even
//! when the server answering /api/tags is on the loopback interface.

use super::{
    request::{Prompt, Review},
    routing::CONTEXT,
};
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

    pub fn is_glimmer_tag(&self) -> bool {
        matches!(
            self.id.as_str(),
            "muse-glimmer-1.5:30b" | "muse-glimmer-1.5:latest"
        )
    }

    /// Ollama lists the selected runner's manifest digest. The registry's
    /// 30b and latest tags point to these MLX and llama.cpp builds.
    /// https://registry.ollama.ai/v2/library/muse-glimmer-1.5/manifests/30b
    pub fn is_glimmer_1_5(&self) -> bool {
        self.is_glimmer_tag()
            && matches!(
                self.digest.strip_prefix("sha256:").unwrap_or(&self.digest),
                "48d59e0e5f2db7772de3d77408f35ee67da3ee92d29a181ff4fed31e64c1e156"
                    | "3f2693b5ab12fd2daa553a1ea6f1866cde3c0e3687283c31a637ffdff82e2edf"
            )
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
        // The MLX package includes more parameters than the text GGUF.
        // Use the release for both, even if a new build crosses the cutoff.
        let coding = if self.is_glimmer_tag() {
            self.is_glimmer_1_5()
        } else {
            parameters.is_some_and(|n| n >= 32_000_000_000)
        };
        let review = if coding {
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
    pub fn request(&self, prompt: Prompt) -> Value {
        let mut body = prompt.body(&self.weights.id, None);
        // Ollama defaults to xhigh. Keep room in the local output limit for
        // the answer and tool arguments. Never forward a caller's settings.
        if self.weights.is_glimmer_1_5() {
            body["reasoning_effort"] = json!("high");
        }
        body
    }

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
    // [prompt.choice] Both runners ship the same release. A renamed model
    // or a replacement behind a mutable tag must not gain coding tools.
    #[test]
    fn glimmer_coding_tools_require_local_release_weights_and_capabilities() {
        for (digest, count) in [
            (
                "48d59e0e5f2db7772de3d77408f35ee67da3ee92d29a181ff4fed31e64c1e156",
                32_547_797_760_u64,
            ),
            (
                "3f2693b5ab12fd2daa553a1ea6f1866cde3c0e3687283c31a637ffdff82e2edf",
                27_854_794_240,
            ),
        ] {
            let mut info = json!({"capabilities":["completion","vision","tools","thinking"],
                "model_info":{"muse_glimmer.context_length":1048576,"general.parameter_count":count}});
            let weights = |name: &str, digest: &str| {
                Installed::parse(&json!({"name":name,"digest":digest,"size":19000000000_u64}))
                    .unwrap()
            };
            for tag in ["muse-glimmer-1.5:latest", "muse-glimmer-1.5:30b"] {
                let model = weights(tag, digest);
                let device = model.checked(&info).unwrap();
                assert_eq!(device.context, CONTEXT);
                assert_eq!(device.review, Review::Supervised);
                let replacement = weights(tag, &"a".repeat(64)).checked(&info).unwrap();
                assert_eq!(replacement.review, Review::ReadOnly);
                assert_ne!(replacement, device);
                let request = |target: &Device| {
                    let raw = json!({"model":tag,"messages":[{"role":"user","content":"test"}],
                        "stream":true,"reasoning_effort":"xhigh"});
                    target.request(Prompt::parse(raw, tag, target.review).unwrap())
                };
                assert_eq!(request(&device)["reasoning_effort"], "high");
                assert!(request(&replacement).get("reasoning_effort").is_none());
                info["remote_model"] = json!("remote");
                assert!(model.checked(&info).is_err());
                info["remote_model"] = Value::Null;
                info["capabilities"] = json!(["completion"]);
                assert_eq!(model.checked(&info), Err(NO_TOOLS));
                info["capabilities"] = json!(["completion", "tools", "thinking"]);
            }
            for alias in [
                "other/muse-glimmer-1.5:30b",
                "muse-glimmer-1.5:test",
                "muse-glimmer:30b",
            ] {
                let other = weights(alias, digest);
                assert!(!other.is_glimmer_1_5());
                assert_eq!(
                    other.checked(&info).unwrap().review,
                    weights("unrelated", digest).checked(&info).unwrap().review
                );
            }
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
