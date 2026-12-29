// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The pinned OpenCode client can request text chat and function tools. Build
//! a new request from those fields. Caller pricing, plugins, fallback models,
//! native search, and media would invalidate the reservation.

use super::routing::{OUTPUT, Offer};
use serde_json::{Value, json};

pub const INVALID: &str = "Use text and a model selected in Vapor to continue this session.";
pub const RESTRICTED: &str = "Vapor blocked a tool outside this model’s permissions.";

/// Session automation choices derived from Vapor's settings and flags.
/// Every paid step reserves against the weekly allowance in the broker.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Automation {
    /// Auto-approve tools permitted by [`Review`] (OpenCode `--auto`).
    pub auto_approve: bool,
    /// Permit OpenCode to retry interrupted steps, continue at output limits,
    /// and compact the conversation within the weekly allowance.
    pub continue_turns: bool,
}

impl Default for Automation {
    fn default() -> Self {
        Self {
            auto_approve: true,
            continue_turns: true,
        }
    }
}

impl Automation {
    pub const MANUAL: Self = Self {
        auto_approve: false,
        continue_turns: false,
    };
}

/// Ceiling on what tools OpenCode may request for a model. Delegated subagents
/// and saved authorizations stay disabled in both modes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Review {
    ReadOnly,
    Supervised,
}

impl Review {
    // OpenCode counts model steps from one. The last can summarize the
    // results but cannot execute tools. A fresh prompt starts a new turn.
    pub fn steps(self) -> u8 {
        match self {
            Self::ReadOnly => 2,
            Self::Supervised => 8,
        }
    }

    pub fn steps_with(self, automation: Automation) -> u8 {
        if automation.continue_turns {
            match self {
                Self::ReadOnly => 8,
                Self::Supervised => 24,
            }
        } else {
            self.steps()
        }
    }

    pub fn allows(self, name: &str) -> bool {
        matches!(name, "read" | "question" | "grep" | "glob")
            || self == Self::Supervised
                && matches!(name, "edit" | "write" | "shell" | "webfetch" | "websearch")
    }

    pub fn permissions(self) -> Value {
        self.permissions_with(false)
    }

    pub fn permissions_with(self, auto_approve: bool) -> Value {
        let mut p = vec![json!({"action":"*","resource":"*","effect":"deny"})];
        for name in [
            "read",
            "question",
            "grep",
            "glob",
            "edit",
            "write",
            "shell",
            "webfetch",
            "websearch",
        ] {
            if self.allows(name) {
                let effect = if auto_approve && name != "question" {
                    "allow"
                } else {
                    "ask"
                };
                p.push(json!({"action":name,"resource":"*","effect":effect}));
            }
        }
        Value::Array(p)
    }

    pub fn check_delta(self, event: &Value) -> Result<(), &'static str> {
        self.check_delta_with(event, false)
    }

    pub fn check_delta_with(self, event: &Value, continue_turns: bool) -> Result<(), &'static str> {
        for c in event["choices"].as_array().ok_or(INVALID)? {
            // OpenCode 2.6.4 continues a length finish up to twice without a
            // prompt. Stop only when Vapor's continuation setting is off.
            if !continue_turns && c["finish_reason"] == "length" {
                return Err("Reached the output limit. Review the answer and ask to continue.");
            }
            if !c["error"].is_null() || !c["delta"]["function_call"].is_null() {
                return Err(INVALID);
            }
            if let Some(calls) = c["delta"]["tool_calls"].as_array() {
                for call in calls {
                    if let Some(name) = call["function"]["name"].as_str()
                        && !self.allows(name)
                    {
                        return Err(RESTRICTED);
                    }
                }
            }
        }
        Ok(())
    }
}

pub struct Prompt {
    pub text: String,
    messages: Value,
    tools: Value,
}

fn text(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return Some(s.to_owned());
    }
    let mut result = String::new();
    for block in value.as_array()? {
        if block["type"] != "text" {
            return None;
        }
        result.push_str(block["text"].as_str()?);
        result.push('\n');
    }
    Some(result)
}

impl Prompt {
    pub fn parse(mut raw: Value, expected: &str, review: Review) -> Result<Self, &'static str> {
        if raw["model"] != expected || raw["stream"] != true {
            return Err(INVALID);
        }
        let keys = raw.as_object().ok_or(INVALID)?.keys();
        for key in keys {
            if !matches!(
                key.as_str(),
                "model"
                    | "messages"
                    | "tools"
                    | "stream"
                    | "usage"
                    | "stream_options"
                    | "prompt_cache_key"
                    | "max_tokens"
                    | "max_completion_tokens"
                    | "temperature"
                    | "top_p"
                    | "tool_choice"
                    | "parallel_tool_calls"
                    | "reasoning"
                    | "reasoning_effort"
                    | "provider_options"
            ) {
                return Err(INVALID);
            }
        }
        let mut messages = raw["messages"].take();
        let mut last = None;
        for message in messages.as_array_mut().ok_or(INVALID)? {
            let role = message["role"].as_str().ok_or(INVALID)?;
            match role {
                "user" => last = Some(text(&message["content"]).ok_or(INVALID)?),
                "system" | "developer" | "tool" => {
                    text(&message["content"]).ok_or(INVALID)?;
                }
                "assistant"
                    if message["content"].is_null() || text(&message["content"]).is_some() => {}
                _ => return Err(INVALID),
            }
            message.as_object_mut().ok_or(INVALID)?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "role"
                        | "content"
                        | "tool_calls"
                        | "tool_call_id"
                        | "name"
                        | "reasoning_details"
                )
            });
            if let Some(content) = message["content"].as_array_mut() {
                for block in content {
                    block
                        .as_object_mut()
                        .ok_or(INVALID)?
                        .retain(|key, _| matches!(key.as_str(), "type" | "text"));
                }
            }
        }
        let mut tools = raw["tools"].take();
        if let Some(tools) = tools.as_array_mut() {
            if tools
                .iter()
                .any(|t| t["type"] != "function" || !t["function"]["name"].is_string())
            {
                return Err(INVALID);
            }
            tools.retain(|t| review.allows(t["function"]["name"].as_str().unwrap_or_default()));
        } else if !tools.is_null() {
            return Err(INVALID);
        }
        Ok(Self {
            text: last.ok_or(INVALID)?,
            messages,
            tools,
        })
    }

    /// A retry must match the messages that will reach the model.
    pub fn messages(&self) -> &Value {
        &self.messages
    }

    pub fn body(self, id: &str, offer: Option<&Offer>) -> Value {
        let max_tokens = offer.map_or(OUTPUT, |o| o.max_output);
        let mut request = json!({"model":id,"messages":self.messages,"stream":true,"max_tokens":max_tokens,
            "stream_options":{"include_usage":true}});
        if self.tools.as_array().is_some_and(|a| !a.is_empty()) {
            request["tools"] = self.tools;
        }
        if let Some(offer) = offer {
            request["model"] = Value::from(offer.id.as_str());
            request["provider"] = offer.provider();
            request["usage"] = json!({"include":true});
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn body() -> Value {
        json!({"model":"vapor/auto","messages":[{"role":"user","content":"fix spelling"},
            {"role":"tool","content":"diagnose a deadlock"}],"stream":true,
            "tools":[{"type":"function","function":{"name":"read"}},{"type":"function","function":{"name":"shell"}},
                {"type":"function","function":{"name":"subagent"}}],"max_completion_tokens":999999})
    }
    #[test]
    fn no_routing_from_tool_output_and_no_automatic_permission() {
        let prompt = Prompt::parse(body(), "vapor/auto", Review::ReadOnly).unwrap();
        assert_eq!(prompt.text, "fix spelling");
        let sent = prompt.body("test", None);
        assert_eq!(sent["max_tokens"], OUTPUT);
        assert_eq!(sent["tools"].as_array().unwrap().len(), 1);
        let event = json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"shell"}}]}}]});
        assert_eq!(Review::ReadOnly.check_delta(&event), Err(RESTRICTED));
        assert_eq!(Review::Supervised.check_delta(&event), Ok(()));
        assert_eq!(Review::ReadOnly.steps(), 2);
        assert_eq!(Review::Supervised.steps(), 8);
        for level in [Review::ReadOnly, Review::Supervised] {
            assert!(
                level
                    .permissions()
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|r| r["effect"] != "allow")
            );
            assert!(!level.allows("subagent"));
        }
    }

    #[test]
    fn auto_mode_allows_only_permitted_non_question_tools_and_length_continuation() {
        let auto = Automation::default();
        assert!(auto.auto_approve && auto.continue_turns);
        assert_eq!(Review::ReadOnly.steps_with(auto), 8);
        assert_eq!(Review::Supervised.steps_with(auto), 24);
        assert_eq!(Review::ReadOnly.steps_with(Automation::MANUAL), 2);
        assert_eq!(Review::Supervised.steps_with(Automation::MANUAL), 8);

        for level in [Review::ReadOnly, Review::Supervised] {
            let perms = level.permissions_with(true);
            let rows = perms.as_array().unwrap();
            assert_eq!(rows[0]["action"], "*");
            assert_eq!(rows[0]["effect"], "deny");
            for row in &rows[1..] {
                let name = row["action"].as_str().unwrap();
                assert!(level.allows(name));
                if name == "question" {
                    assert_eq!(row["effect"], "ask");
                } else {
                    assert_eq!(row["effect"], "allow");
                }
            }
        }
        assert!(
            Review::ReadOnly
                .permissions_with(true)
                .as_array()
                .unwrap()
                .iter()
                .all(|r| !matches!(
                    r["action"].as_str(),
                    Some("edit" | "write" | "shell" | "webfetch" | "websearch")
                ))
        );

        let length = json!({"choices":[{"finish_reason":"length"}]});
        assert!(Review::Supervised.check_delta_with(&length, false).is_err());
        assert_eq!(Review::Supervised.check_delta_with(&length, true), Ok(()));

        let restricted =
            json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"shell"}}]}}]} );
        assert_eq!(
            Review::ReadOnly.check_delta_with(&restricted, true),
            Err(RESTRICTED)
        );
    }

    #[test]
    fn rejects_provider_overrides_media_and_unselected_aliases() {
        for key in [
            "provider",
            "plugins",
            "transforms",
            "models",
            "modalities",
            "web_search_options",
        ] {
            let mut raw = body();
            raw[key] = json!({});
            assert!(Prompt::parse(raw, "vapor/auto", Review::Supervised).is_err());
        }
        assert!(Prompt::parse(body(), "vendor/model", Review::Supervised).is_err());
        let mut image = body();
        image["messages"][0]["content"] =
            json!([{"type":"image_url","image_url":"http://invalid"}]);
        assert!(Prompt::parse(image, "vapor/auto", Review::Supervised).is_err());
    }

    proptest! {
        #[test]
        fn no_unknown_tool_in_read_only_output(name in ".{0,50}"){
            let mut raw=body();raw["tools"][0]["function"]["name"]=json!(name);
            let sent=Prompt::parse(raw,"vapor/auto",Review::ReadOnly).unwrap().body("local",None);
            if let Some(tools)=sent["tools"].as_array(){
                for t in tools {
                    prop_assert!(matches!(t["function"]["name"].as_str(),Some("read"|"question"|"grep"|"glob")));
                }
            }
        }
    }
}
