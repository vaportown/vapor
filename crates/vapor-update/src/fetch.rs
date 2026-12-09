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
        let out = self
            .command(url, limit)
            .arg(url)
            .stderr(Stdio::null())
            .output()
            .map_err(|e| UpdateError::Network(format!("could not run curl: {e}")))?;
        if !out.status.success() {
            return Err(failed(url, out.status));
        }
        if out.stdout.len() as u64 > limit {
            return Err(UpdateError::Network(format!(
                "{url} is larger than expected"
            )));
        }
        Ok(out.stdout)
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

/// Whether the client may download from `url`: a release of `vaportown/vapor` on GitHub,
/// or the check endpoint's own origin.
pub fn allowed(url: &str, base: &str) -> bool {
    url.starts_with("https://github.com/vaportown/vapor/releases/")
        || url
            .strip_prefix(base.trim_end_matches('/'))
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
            std::fs::write(dest, body).map_err(|e| UpdateError::Io(e.to_string()))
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
    }
}
