// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The link can appear in browser history. Only compile-time facts belong here.
use std::env::consts::{ARCH, OS};

#[derive(serde::Serialize)]
pub(crate) struct Draft {
    pub(crate) issue_url: String,
    body_md: String,
    security_url: &'static str,
}

pub(crate) fn draft() -> Draft {
    let version = env!("CARGO_PKG_VERSION");
    let body_md = format!(
        "<!-- Public issue. Leave out private text, paths, logs, and credentials. -->\n\
         Vapor {version} on {OS} ({ARCH})\n\n## Steps to reproduce\n\n1. \n\n## Expected\n\n\n## Actual\n\n"
    );
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("body", &body_md)
        .finish();
    Draft {
        issue_url: format!("https://github.com/vaportown/vapor/issues/new?{query}"),
        body_md,
        security_url: "https://github.com/vaportown/vapor/security/policy",
    }
}

pub(crate) fn print(json: bool) {
    let draft = draft();
    if json {
        println!("{}", serde_json::json!(draft));
    } else {
        println!(
            "Open the draft on GitHub. Review it before you post a public issue.\n{}",
            draft.issue_url
        );
        println!(
            "\nFor a security problem, report it privately.\n{}",
            draft.security_url
        );
    }
}
