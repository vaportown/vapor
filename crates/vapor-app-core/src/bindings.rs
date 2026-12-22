// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The error that the session helper's native requests return.

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SurfaceError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    Unavailable { message: String },
}

/// Project palette ranking. Only a test in `network_session` calls it.
#[cfg(test)]
pub(crate) fn project_fuzzy_scores_json(
    query: String,
    candidates_json: String,
) -> Result<String, SurfaceError> {
    use unicode_normalization::UnicodeNormalization;
    use unicode_segmentation::UnicodeSegmentation;
    let needle: String = query.to_lowercase().nfc().collect();
    let candidates: Vec<String> =
        serde_json::from_str(&candidates_json).map_err(|e| invalid(&e))?;
    let scores: Vec<Option<usize>> = candidates
        .iter()
        .map(|candidate| {
            let text: String = candidate.to_lowercase().nfc().collect();
            if needle.is_empty() {
                return Some(0);
            }
            if text == needle {
                return Some(1000);
            }
            if text.starts_with(&needle) {
                return Some(850);
            }
            if let Some(offset) = text.find(&needle) {
                return Some(700 - text[..offset].graphemes(true).count().min(100));
            }
            let mut chars = text.graphemes(true);
            needle
                .graphemes(true)
                .all(|item| chars.by_ref().any(|s| s == item))
                .then_some(100)
        })
        .collect();
    serde_json::to_string(&scores).map_err(|e| invalid(&e))
}

#[cfg(test)]
fn invalid(error: &serde_json::Error) -> SurfaceError {
    SurfaceError::Invalid {
        message: error.to_string(),
    }
}
