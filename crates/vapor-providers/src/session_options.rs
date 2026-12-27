// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Per-session choices travel with the wrapper's registration, even with Rex recovery off.

use crate::rex_recovery::Options;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vapor_proto::dispatch::Started;

pub const FACET: &str = "vapor.session_options";

/// The names of the saved options that the session goes on without, in its record.
pub const LEFT_OUT: &str = "vapor.left_out_options";

/// Older wrappers send just the request. Only the allowlisted settings can cross this boundary.
#[derive(Serialize, Deserialize)]
pub struct WithOptions<T> {
    #[serde(flatten)]
    pub request: T,
    #[serde(flatten)]
    pub choices: Choices,
}

/// What a wrapper says about its session beside the request. An older one says less.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Choices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<Box<vapor_proto::connection::Pinned>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Box<Options>>,
    /// The saved options that this release of the wrapper can't use, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
    /// What the person wants the session to run, with every change since it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Started>,
}

/// Options as another release saved them. One that this release doesn't know, or can't read,
/// is left out by name and counts as not set: no session ends over it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Value", into = "Options")]
pub struct Saved {
    pub options: Options,
    pub left_out: Vec<String>,
}

impl From<Value> for Saved {
    fn from(saved: Value) -> Self {
        let mut known = json!(Options::default());
        let mut left_out = Vec::new();
        let Value::Object(saved) = saved else {
            return Self::default();
        };
        for (name, value) in saved {
            let mut next = known.clone();
            next[&name] = value;
            if Options::deserialize(&next).is_ok() {
                known = next;
            } else {
                left_out.push(name);
            }
        }
        Self {
            options: Options::deserialize(known).unwrap_or_default(),
            left_out,
        }
    }
}

impl From<Options> for Saved {
    fn from(options: Options) -> Self {
        Self {
            options,
            left_out: Vec::new(),
        }
    }
}

impl From<Saved> for Options {
    fn from(saved: Saved) -> Self {
        saved.options
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_option_or_kind_of_value_leaves_the_others() {
        let saved = Saved::from(json!({
            "model": "opus", "effort": 5, "mode": "plan", "permissions": "fixed-review",
            "native_review": "yes", "retries": true, "colour": "green",
        }));
        assert_eq!(saved.left_out, ["colour", "effort", "native_review"]);
        let expected = Options {
            model: Some("opus".into()),
            mode: Some("plan".into()),
            permissions: "fixed-review".into(),
            retries: true,
            ..Options::default()
        };
        assert_eq!(saved.options, expected);
        // Nothing readable turns no automatic help on.
        for nothing in [json!({}), json!([]), json!("off"), Value::Null] {
            assert_eq!(Saved::from(nothing), Saved::default());
        }
        assert_eq!(Options::from(Saved::default()).permissions, "");
    }

    #[test]
    fn a_registration_reads_the_same_with_and_without_what_an_older_wrapper_leaves_away() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Request {
            pid: u32,
        }
        let sent = json!({"pid": 7, "options": Options::default(), "left_out": ["colour"]});
        let full: WithOptions<Request> = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(json!(full), sent);
        let bare: WithOptions<Request> = serde_json::from_value(json!({"pid": 7})).unwrap();
        assert!(bare.choices.options.is_none() && bare.choices.left_out.is_empty());
        assert_eq!(json!(bare), json!({"pid": 7}));
    }
}
