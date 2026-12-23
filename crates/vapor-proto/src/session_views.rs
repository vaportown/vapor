// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

/// A person-authored display alias, separate from the source title and project path.
pub fn display_label(text: &str) -> bool {
    !text.trim().is_empty() && text.encode_utf16().take(97).count()<=96 &&
        !text.chars().any(|c| c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{206f}'))
}
