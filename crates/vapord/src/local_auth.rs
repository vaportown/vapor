// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The person's local token: a random secret the daemon writes at start to a file
//! only the person's user can read, beside its database. The person's own programs
//! read the file and send the token on `/v2` requests that change state.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ring::rand::{SecureRandom, SystemRandom};

/// The token file's name inside the daemon's data folder.
pub const TOKEN_FILE: &str = "local-token";

/// Makes a new token: 32 random bytes from the system, written as 64 hex digits.
pub fn generate() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("system random source unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes a new token to `dir/local-token` with mode 0600, replacing the file in one
/// rename so a reader never sees half a token, and returns the token.
///
/// The staged file is made new and never opened through a link, so a file or link
/// another program left at its name cannot receive the token.
pub fn issue(dir: &Path) -> io::Result<String> {
    let token = generate()?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(TOKEN_FILE);
    let staged: PathBuf = dir.join(format!(".{TOKEN_FILE}.{}", std::process::id()));
    // A staged file from an earlier daemon with this process id: remove the entry
    // itself (a link is removed, not followed).
    match std::fs::remove_file(&staged) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    let mut file = options.open(&staged)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staged, &path)?;
    Ok(token)
}

use crate::{events_v2::Guard, http::Peer, state::DaemonState};
use axum::{
    Extension,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::Response,
};
use std::sync::Arc;

// spec[ref field.agents.visibility+2]
pub(crate) async fn person_only(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = if let Some(refused) =
        crate::http::local_person_refusal(&state, &guard, request.headers(), peer.map(|p| p.0.0))
    {
        refused
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_file_is_private_and_replaced_at_each_start() {
        let dir = std::env::temp_dir().join(format!("vapord-local-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = issue(&dir).unwrap();
        let second = issue(&dir).unwrap();
        assert_eq!(first.len(), 64);
        assert!(
            first
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(first, second);
        let path = dir.join(TOKEN_FILE);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_staged_name_does_not_receive_the_token() {
        let dir = std::env::temp_dir().join(format!("vapord-token-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("elsewhere");
        std::fs::write(&target, "untouched").unwrap();
        let staged = dir.join(format!(".{TOKEN_FILE}.{}", std::process::id()));
        std::os::unix::fs::symlink(&target, &staged).unwrap();
        let token = issue(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
        assert_eq!(
            std::fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(),
            token
        );
        assert!(
            !dir.join(TOKEN_FILE)
                .symlink_metadata()
                .unwrap()
                .is_symlink()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
