// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor stores no files. What a person saved stays on disk and in the database,
//! untouched, so nothing here reads or removes it.

pub(crate) mod capture {
    use serde::{Deserialize, de::IgnoredAny};

    /// A file that a paired device sends with a new session. It is still parsed,
    /// so that the session opens instead of the whole request being refused.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    pub(crate) struct Capture {
        kind: IgnoredAny,
        data: IgnoredAny,
    }

    impl Capture {
        pub(crate) fn leave_out(self) {
            eprintln!(
                "vapord: Vapor does not store files, so the session starts without the attached file."
            );
        }
    }
}
