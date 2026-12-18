// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One approved Forum preview. File references alone never select a session.
//! The host rechecks access for every block. Verify the assembled image as well.

use super::SessionSource;
use crate::app::original::{Preview, file_png};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use vapor_app_core::markdown::ForumImage;

#[derive(Clone)]
pub struct Query {
    source: SessionSource,
    image: ForumImage,
    pub(super) visit: Arc<()>,
}

impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forum image preview")
            .finish_non_exhaustive()
    }
}

impl PartialEq for Query {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.visit, &other.visit)
            && self.source == other.source
            && self.image == other.image
    }
}
impl Eq for Query {}

pub struct Answer {
    pub(super) visit: Arc<()>,
    pub(super) preview: Arc<Preview>,
}

impl Query {
    pub(super) fn new(source: &SessionSource, image: &ForumImage, visit: Arc<()>) -> Option<Self> {
        if !image.valid()
            || source.wrapper.as_ref()?.0.is_empty()
            || source.host.as_ref()?.0.is_empty()
        {
            return None;
        }
        Some(Self {
            source: source.clone(),
            image: image.clone(),
            visit,
        })
    }

    pub fn size(&self) -> usize {
        self.image.bytes as usize
    }

    pub fn post(&self, index: Option<usize>) -> Option<Vec<u8>> {
        let mut body = serde_json::json!({
            "host": self.source.host.as_ref()?.0,
            "task": self.source.task_id,
            "session": self.source.wrapper.as_ref()?.0,
            "provider": self.source.provider,
            "created_at_secs": self.source.created,
            "file": self.image.file,
            "sha256": self.image.sha256,
            "mime": self.image.mime,
            "bytes": self.image.bytes,
        });
        if let Some(i) = index {
            body["index"] = i.into();
        }
        serde_json::to_vec(&body).ok()
    }

    pub fn answer(&self, bytes: &[u8]) -> Option<Answer> {
        if bytes.len() != self.size()
            || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
            || !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82")
            || format!("{:x}", Sha256::digest(bytes)) != self.image.sha256
        {
            return None;
        }
        let preview = file_png(bytes)?;
        Some(Answer {
            visit: Arc::clone(&self.visit),
            preview: Arc::new(preview),
        })
    }
}
