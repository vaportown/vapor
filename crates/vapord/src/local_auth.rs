//! The person's local token: a random secret the daemon writes at start to a file
//! only the person's user can read, beside its database. The person's own programs
//! read the file and send the token on `/v2` requests that change state.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The token file's name inside the daemon's data folder.
pub const TOKEN_FILE: &str = "local-token";

/// Makes a new token: 32 random bytes from the system, written as 64 hex digits.
pub fn generate() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes a new token to `dir/local-token` with mode 0600, replacing the file in one
/// rename so a reader never sees half a token, and returns the token.
pub fn issue(dir: &Path) -> io::Result<String> {
    let token = generate()?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(TOKEN_FILE);
    let staged: PathBuf = dir.join(format!(".{TOKEN_FILE}.{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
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
}
