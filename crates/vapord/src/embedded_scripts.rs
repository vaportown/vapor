// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Decompress each bundled script on first use.

use std::io;
use std::sync::OnceLock;

pub(crate) struct Script {
    data: &'static [u8],
    size: usize,
    text: OnceLock<Option<String>>,
}

impl Script {
    pub(crate) fn text(&self) -> io::Result<&str> {
        self.text
            .get_or_init(|| {
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(self.data, self.size)
                    .ok()
                    .filter(|bytes| bytes.len() == self.size)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
            })
            .as_deref()
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

macro_rules! script {
    ($file:literal) => {
        Script {
            data: include_bytes!(concat!(env!("OUT_DIR"), "/", $file, ".z")),
            size: include_bytes!($file).len(),
            text: OnceLock::new(),
        }
    };
}

pub(crate) static AGY_LOGIN: Script = script!("agy_login.py");
pub(crate) static LINK: Script = script!("rex_link.lua");
pub(crate) static FOCUS: Script = script!("rex_focus.lua");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_scripts_match_their_sources() {
        assert_eq!(AGY_LOGIN.text().unwrap(), include_str!("agy_login.py"));
        assert!(AGY_LOGIN.data.len() < AGY_LOGIN.size);
        assert_eq!(LINK.text().unwrap(), include_str!("rex_link.lua"));
        assert_eq!(FOCUS.text().unwrap(), include_str!("rex_focus.lua"));
    }

    #[test]
    fn a_truncated_or_wrong_size_script_is_rejected() {
        for (data, size) in [(&LINK.data[..4], LINK.size), (LINK.data, LINK.size - 1)] {
            let script = Script {
                data,
                size,
                text: OnceLock::new(),
            };
            assert_eq!(
                script.text().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
