// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Downloads, through the system `curl` the installer also uses: HTTPS only, redirects
//! only to HTTPS, and a size limit on every read. Tests use an in-memory [`Fetch`].

use std::path::Path;
use std::process::{Command, Stdio};

use crate::UpdateError;

pub trait Fetch {
    /// The body at `url`, at most `limit` bytes.
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError>;
    /// Saves the body at `url`, at most `limit` bytes, to `dest`.
    fn download(&self, url: &str, dest: &Path, limit: u64) -> Result<(), UpdateError>;
}

/// `curl`, with a time limit per request.
pub struct Curl {
    pub user_agent: String,
    pub max_secs: u64,
}

impl Curl {
    pub fn new(version: &str) -> Self {
        Self {
            user_agent: format!("vapor/{version}"),
            max_secs: 600,
        }
    }

    fn command(&self, url: &str, limit: u64) -> Command {
        // Plain HTTP only for a check endpoint on this machine (VAPOR_UPDATE_URL in tests).
        let loopback = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"]
            .iter()
            .any(|p| url.starts_with(p));
        let proto = if loopback { "=http,https" } else { "=https" };
        let mut cmd = Command::new("curl");
        cmd.args(["-fsSL", "--proto", proto, "--proto-redir", "=https"])
            .args(["--connect-timeout", "15", "--max-time"])
            .arg(self.max_secs.to_string())
            .arg("--max-filesize")
            .arg(limit.to_string())
            .arg("-A")
            .arg(&self.user_agent)
            .stdin(Stdio::null());
        cmd
    }
}

fn failed(url: &str, status: std::process::ExitStatus) -> UpdateError {
    // curl exits 22 for an HTTP error status, such as a release with no such file.
    if status.code() == Some(22) {
        UpdateError::NotFound(url.to_string())
    } else {
        UpdateError::Network(format!("could not download {url} (curl {status})"))
    }
}

impl Fetch for Curl {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
        use std::io::Read;
        let mut child = self
            .command(url, limit)
            .arg(url)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| UpdateError::Network(format!("could not run curl: {e}")))?;
        // Never hold more than `limit` bytes, whatever the server sends.
        let mut body = Vec::new();
        let read = child
            .stdout
            .take()
            .map(|out| out.take(limit.saturating_add(1)).read_to_end(&mut body));
        if body.len() as u64 > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(UpdateError::Network(format!(
                "{url} is larger than expected"
            )));
        }
        let status = child
            .wait()
            .map_err(|e| UpdateError::Network(format!("could not run curl: {e}")))?;
        if !status.success() {
            return Err(failed(url, status));
        }
        if let Some(Err(e)) = read {
            return Err(UpdateError::Network(format!("could not read {url}: {e}")));
        }
        Ok(body)
    }

    fn download(&self, url: &str, dest: &Path, limit: u64) -> Result<(), UpdateError> {
        let status = self
            .command(url, limit)
            .arg("-o")
            .arg(dest)
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| UpdateError::Network(format!("could not run curl: {e}")))?;
        if !status.success() {
            let _ = std::fs::remove_file(dest);
            return Err(failed(url, status));
        }
        Ok(())
    }
}

/// A URL split into the parts [`allowed`] compares. `None` for anything it does not
/// read plainly: credentials, backslashes, spaces or control characters, and path
/// segments `.` or `..`, written out or percent-encoded.
struct Parts<'a> {
    scheme: &'a str,
    host: &'a str,
    path: &'a str,
}

fn parts(url: &str) -> Option<Parts<'_>> {
    if url.bytes().any(|b| b <= b' ' || b == b'\\' || b == 0x7f) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(end);
    if host.is_empty() || host.contains('@') {
        return None;
    }
    let path = tail.split(['?', '#']).next().unwrap_or("");
    for segment in path.split('/') {
        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
        if decoded == "." || decoded == ".." || decoded.contains("%2f") || decoded.contains("%5c") {
            return None;
        }
    }
    Some(Parts { scheme, host, path })
}

/// Whether the client may download from `url`: a release of `vaportown/vapor` on GitHub,
/// or a path on the check endpoint's own origin.
pub fn allowed(url: &str, base: &str) -> bool {
    let Some(url) = parts(url) else {
        return false;
    };
    if url.scheme.eq_ignore_ascii_case("https")
        && url.host.eq_ignore_ascii_case("github.com")
        && url.path.starts_with("/vaportown/vapor/releases/")
    {
        return true;
    }
    let Some(base) = parts(base.trim_end_matches('/')) else {
        return false;
    };
    url.scheme.eq_ignore_ascii_case(base.scheme)
        && url.host.eq_ignore_ascii_case(base.host)
        && url
            .path
            .strip_prefix(base.path)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Serves fixed bodies by URL and records every request.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub bodies: BTreeMap<String, Vec<u8>>,
        pub requests: Mutex<Vec<String>>,
        pub offline_prefix: Option<String>,
        pub after_download: Option<Box<dyn Fn() + Send + Sync>>,
    }

    impl Fetch for Fake {
        fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
            self.requests.lock().unwrap().push(url.to_string());
            if self
                .offline_prefix
                .as_deref()
                .is_some_and(|p| url.starts_with(p))
            {
                return Err(UpdateError::Network("offline".into()));
            }
            let body = self
                .bodies
                .get(url)
                .cloned()
                .ok_or_else(|| UpdateError::NotFound(url.to_string()))?;
            assert!(body.len() as u64 <= limit);
            Ok(body)
        }

        fn download(&self, url: &str, dest: &Path, limit: u64) -> Result<(), UpdateError> {
            let body = self.get(url, limit)?;
            std::fs::write(dest, body).map_err(|e| UpdateError::Io(e.to_string()))?;
            if let Some(action) = &self.after_download {
                action();
            }
            Ok(())
        }
    }

    #[test]
    fn only_vapor_releases_and_the_check_origin_are_allowed() {
        let base = "https://vapor.town";
        assert!(allowed(
            "https://github.com/vaportown/vapor/releases/download/v0.8.0/x.tar.gz",
            base
        ));
        assert!(allowed("https://vapor.town/api/update/check", base));
        assert!(!allowed(
            "https://github.com/someone/vapor/releases/download/v1/x",
            base
        ));
        assert!(!allowed("https://vapor.town.example.com/x", base));
        assert!(!allowed(
            "http://github.com/vaportown/vapor/releases/x",
            base
        ));
        for escape in [
            "https://github.com/vaportown/vapor/releases/../../someone/else/releases/x",
            "https://github.com/vaportown/vapor/releases/%2e%2E/x",
            "https://github.com/vaportown/vapor/releases/./x",
            "https://github.com/vaportown/vapor/releases/a%2fb",
            "https://github.com@example.com/vaportown/vapor/releases/x",
            "https://vapor.town@example.com/x",
            "https://vapor.town/a\\b",
            "https://vapor.town/a b",
        ] {
            assert!(!allowed(escape, base), "{escape}");
        }
        // A base with a path allows only paths under it.
        let base = "https://example.org/vapor/";
        assert!(allowed("https://example.org/vapor/api/x", base));
        assert!(!allowed("https://example.org/vaporware/x", base));
        assert!(!allowed("https://example.org/other/x", base));
    }
}
