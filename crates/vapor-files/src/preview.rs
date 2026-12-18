// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Admission for a paired preview. Both transports screen the immutable
//! snapshot they will serve. No external media references are supported.

use crate::{FileKind, manifest::FileMeta, screening};
use std::io;

pub const MAX_BYTES: u64 = 4 << 20;
pub const BLOCK_BYTES: usize = 256 << 10;
pub const DIRECTORY_FEATURE: &str = "files-directory-person-v1";

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PreviewKind {
    Text,
    Png,
}

impl PreviewKind {
    pub fn for_file(row: &FileMeta) -> Option<Self> {
        match (row.kind, row.mime.as_str()) {
            (FileKind::Image, "image/png") => Some(Self::Png),
            (
                FileKind::Markdown
                | FileKind::Transcript
                | FileKind::Page
                | FileKind::Value
                | FileKind::Other,
                "text/plain" | "text/markdown" | "application/json",
            ) => Some(Self::Text),
            _ => None,
        }
    }

    pub fn screen(self, name: &str, bytes: &[u8]) -> io::Result<Option<screening::Hold>> {
        match self {
            Self::Text if std::str::from_utf8(bytes).is_ok() && !bytes.contains(&0) => {
                screening::screen(FileKind::Page, name, bytes.len() as u64, bytes)
            }
            Self::Png
                if bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                    && bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") =>
            {
                Ok(None)
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}
