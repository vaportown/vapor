// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The link can appear in browser history. Only compile-time facts belong here.
use vapor_home::bug;

#[derive(serde::Serialize)]
pub(crate) struct Draft {
    pub(crate) issue_url: String,
    body_md: String,
    security_url: &'static str,
}

pub(crate) fn draft() -> Draft {
    let body_md = bug::body();
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("body", &body_md)
        .finish();
    Draft {
        issue_url: format!("https://github.com/vaportown/vapor/issues/new?{query}"),
        body_md,
        security_url: bug::SECURITY_URL,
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
