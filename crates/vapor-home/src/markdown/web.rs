// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The caption can be short. The preview, clipboard, and browser get the same address.

use crate::grid::Safe;
use crate::view::{CellWidth, Tap, cut};
use std::sync::Arc;
use vapor_core::forge::{ParsedChangeRequest, parse_change_request_url};

const PREFIX: &str = "markdown.web/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebLink(Arc<str>);

impl WebLink {
    /// Only HTTP(S) addresses with an unambiguous, visible authority can become actions.
    /// Keep the supplied address, including its fragment, which an HTTP request URI omits.
    pub fn parse(url: &str) -> Option<Self> {
        if url.len() > 8192
            || !url.contains("://")
            || url.contains(['\\', '<', '>', '"'])
            || url.contains(char::is_whitespace)
            || Safe::new(url).as_str() != url
        {
            return None;
        }
        let uri = url.parse::<http::Uri>().ok()?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) {
            return None;
        }
        let authority = uri.authority()?;
        let host = authority.host();
        if host.is_empty()
            || authority.as_str().contains(['@', '%'])
            || host.starts_with('[')
                && host
                    .strip_prefix('[')?
                    .strip_suffix(']')?
                    .parse::<std::net::Ipv6Addr>()
                    .is_err()
            || authority.as_str() != host && authority.port_u16().is_none()
        {
            return None;
        }
        Some(Self(url.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn tap(&self) -> Tap {
        Tap(format!("{PREFIX}{}", self.0))
    }

    pub(crate) fn is_tap(tap: &Tap) -> bool {
        tap.0.starts_with(PREFIX)
    }

    pub(crate) fn from_tap(tap: &Tap) -> Option<Self> {
        Self::parse(tap.0.strip_prefix(PREFIX)?)
    }

    pub(super) fn pull(&self) -> Option<ParsedChangeRequest> {
        let (scheme, rest) = self.0.split_once("://")?;
        let (host, path) = rest.split_once('/')?;
        if !scheme.eq_ignore_ascii_case("https") || !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        parse_change_request_url(&format!("https://github.com/{path}"), None).ok()
    }

    /// Avoid exposing tracking parameters in the middle of a sentence. Long paths
    /// keep the host and as much of the last component as fits.
    pub(crate) fn short(&self) -> String {
        let url = self.as_str();
        let (scheme, rest) = url.split_once("://").expect("a web address has a scheme");
        let (url, start) = if scheme.eq_ignore_ascii_case("https") {
            (rest, 0)
        } else {
            (url, scheme.len() + 3)
        };
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .trim_end_matches('/');
        let more = if url.trim_end_matches('/') == path {
            ""
        } else {
            "…"
        };
        if path.width() > 48
            && let Some((name, tail)) = path[start..].split_once('/')
        {
            let host = &path[..start + name.len()];
            let last = tail.rsplit('/').next().unwrap_or(tail);
            let room = 48usize.saturating_sub(host.width() + 3);
            if room >= 6 {
                return format!("{host}/…/{}{more}", cut(last, room));
            }
        }
        format!("{path}{more}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caption_never_replaces_the_destination() {
        for (url, short) in [
            ("https://example.org/", "example.org"),
            ("HTTPS://Example.org/docs/", "Example.org/docs"),
            ("https://example.org/a_(b)?v=2#part", "example.org/a_(b)…"),
            ("http://127.0.0.1:4040/docs", "http://127.0.0.1:4040/docs"),
            ("https://[::1]:8443/test", "[::1]:8443/test"),
            (
                "https://example.org/long/path/that/goes/on/through/several/parts/test.rs",
                "example.org/…/test.rs",
            ),
        ] {
            let link = WebLink::parse(url).unwrap();
            assert_eq!(link.short(), short);
            assert_eq!(WebLink::from_tap(&link.tap()).unwrap().as_str(), url);
        }
    }

    #[test]
    fn only_web_links_create_targets() {
        for url in [
            "javascript:alert(1)",
            "file:///tmp/abc",
            "data:text/plain,x",
            "//host.invalid/a",
            "https://",
            "http:///example.org",
            "https://github.com@example.org/a",
            "https://example.org:99999",
            "https://example.org:port/",
            "https://a.invalid/a b",
            "https://example.org\\@elsewhere.invalid",
            "https://%65xample.org",
            "https://example.org/\u{202e}abc",
            "https://example.org/\x1b]8;;x\x07",
            "https://example.org/#\r\n",
        ] {
            assert!(WebLink::parse(url).is_none(), "{url:?}");
            assert!(WebLink::from_tap(&Tap(format!("{PREFIX}{url}"))).is_none());
        }
    }
}
