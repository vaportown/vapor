// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read-only preview of one explicitly selected local directory.
//! The terminal knows only handles, display names and screened content.

mod viewer;
pub use viewer::{Action, Viewer, run};

use crate::{
    app::original::{Preview, file_png},
    document::{Document, source_text},
};
use serde::Serialize;

pub const PAGE_SIZE: usize = 16;

#[derive(Clone, Serialize)]
pub struct Page {
    pub handle: String,
    pub name: String,
    pub parent: Option<String>,
    pub entries: Vec<Row>,
    pub next: Option<String>,
    pub limited: bool,
}

#[derive(Clone, Serialize)]
pub struct Row {
    pub handle: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: Kind,
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Kind {
    Folder,
    File {
        mime: String,
        bytes: u64,
        sha256: String,
    },
}

#[derive(Clone, Eq, PartialEq)]
pub enum Request {
    Open,
    List {
        handle: String,
        after: Option<String>,
    },
    Preview(String),
    Check(String),
}

pub enum Response {
    Page(Page),
    Preview { handle: String, content: Content },
    Current(String),
}

enum Body {
    Image(Box<Preview>),
    Text(Document, bool),
}

pub struct Content(Body);

impl Content {
    /// Build the preview away from the terminal input and paint loop.
    pub fn decode(mime: &str, bytes: &[u8]) -> Option<Self> {
        if mime == "image/png" {
            return Some(Self(Body::Image(Box::new(file_png(bytes)?))));
        }
        let source = std::str::from_utf8(bytes).ok()?;
        let end = source.floor_char_boundary(64 * 1024);
        let text = &source[..end];
        let doc = match mime {
            "text/markdown" => Document::read(text),
            "text/plain" | "application/json" => {
                let mut doc = Document::default();
                doc.push(&source_text(text), Default::default());
                doc
            }
            _ => return None,
        };
        Some(Self(Body::Text(doc, end < source.len())))
    }
}
