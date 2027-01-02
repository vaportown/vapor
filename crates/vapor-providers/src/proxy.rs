// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Network settings for native subscription clients. The person may save
//! a route for a service or pane which starts without their shell. Keep
//! values out of arguments, managed unit files, task records, and errors.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::Path,
};
use vapor_os::private_file;

const KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];
const FILE: &str = ".config/vapor/managed-proxy.json";
const LIMIT: u64 = 16 * 1024;
const OPEN_ATTEMPTS: usize = 8;
const INVALID: &str = "Check the proxy addresses and exclusions. Use HTTP, HTTPS, SOCKS5, or SOCKS5H without credentials, paths, or parameters.";
const UNREADABLE: &str = "Check ~/.config/vapor/managed-proxy.json. Use a private file and folders you own. Run vapor daemon proxy --clear to remove invalid settings.";
type Settings = BTreeMap<String, String>;
type Environment = Vec<(&'static str, OsString)>;

fn endpoint(value: &str) -> bool {
    let Some((scheme, address)) = value.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https" | "socks5" | "socks5h") {
        return false;
    }
    let address = address.strip_suffix('/').unwrap_or(address);
    let port =
        |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|n| n != 0);
    if let Some(host) = address.strip_prefix('[') {
        return host.split_once(']').is_some_and(|(ip, rest)| {
            ip.parse::<std::net::Ipv6Addr>().is_ok()
                && (rest.is_empty() || rest.strip_prefix(':').is_some_and(port))
        });
    }
    let host = match address.split_once(':') {
        None => address,
        Some((host, n)) if port(n) => host,
        _ => return false,
    };
    host.len() <= 253
        && host.strip_suffix('.').unwrap_or(host).split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn valid(settings: &Settings) -> bool {
    settings
        .keys()
        .any(|key| !key.eq_ignore_ascii_case("no_proxy"))
        && safe_values(settings)
}

fn safe_values(settings: &Settings) -> bool {
    for (key, value) in settings {
        if !KEYS.contains(&key.as_str()) || value.len() > 4096 {
            return false;
        }
        if key.eq_ignore_ascii_case("no_proxy") {
            if !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-_*,/ []".contains(&b))
            {
                return false;
            }
        } else if !endpoint(value) {
            return false;
        }
    }
    true
}

// A missing file is the default, including for a user with a linked
// configuration directory. Only consume or write settings through trusted
// directories under the home the service uses.
fn trusted_parent(home: &Path) -> Result<(), &'static str> {
    for folder in [".config", ".config/vapor"] {
        match home.join(folder).symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Ok(meta) if meta.is_dir() && private_file::trusted_config(&meta, false) => (),
            _ => return Err(UNREADABLE),
        }
    }
    Ok(())
}

fn open(home: &Path) -> Result<Option<fs::File>, &'static str> {
    open_with(home, || {
        private_file::open_regular_below(home, Path::new(FILE))
    })
}

fn open_with(
    home: &Path,
    mut load: impl FnMut() -> io::Result<fs::File>,
) -> Result<Option<fs::File>, &'static str> {
    if !home.is_absolute() {
        return Err(UNREADABLE);
    }
    if matches!(home.join(FILE).symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Ok(None);
    }
    for _ in 0..OPEN_ATTEMPTS {
        trusted_parent(home)?;
        let file = match load() {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UNREADABLE),
        };
        let meta = file.metadata().map_err(|_| UNREADABLE)?;
        // A save or clear may have unlinked our descriptor between open
        // and validation. Reopen by name, never consume an unlinked file.
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) == 0 {
            continue;
        }
        if !meta.is_file()
            || private_file::is_private(&meta) != Some(true)
            || !private_file::trusted_config(&meta, false)
        {
            return Err(UNREADABLE);
        }
        return Ok(Some(file));
    }
    Err("Proxy settings changed repeatedly. Try again.")
}

fn read(home: &Path) -> Result<Settings, &'static str> {
    let Some(file) = open(home)? else {
        return Ok(Settings::new());
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 > LIMIT {
        return Err(UNREADABLE);
    }
    let settings = serde_json::from_slice(&bytes).map_err(|_| UNREADABLE)?;
    valid(&settings).then_some(settings).ok_or(UNREADABLE)
}

// Shell settings are one route. Mixing uppercase and lowercase values
// from different places gives clients different answers for the same host.
fn resolve(
    home: &Path,
    get: impl Fn(&'static str) -> Option<OsString>,
) -> Result<Environment, &'static str> {
    let mut own: Environment = KEYS
        .into_iter()
        .filter_map(|key| Some((key, get(key)?)))
        .collect();
    if own
        .iter()
        .any(|(key, _)| !key.eq_ignore_ascii_case("no_proxy"))
    {
        return Ok(own);
    }
    if cfg!(unix) {
        let mut settings = read(home)?;
        let excludes = !own.is_empty();
        for name in KEYS {
            if excludes && name.eq_ignore_ascii_case("no_proxy") {
                continue;
            }
            if let Some(value) = settings.remove(name) {
                own.push((name, value.into()));
            }
        }
    }
    Ok(own)
}

/// Call before the client changes HOME to a private login or clears
/// inherited variables. Never add these to the serialized spawn spec.
pub fn client() -> Result<Environment, &'static str> {
    let home = vapor_os::paths::local_client_home();
    if let Some(home) = home.as_deref().filter(|p| p.is_absolute()) {
        resolve(home, std::env::var_os)
    } else {
        Ok(KEYS
            .into_iter()
            .filter_map(|key| Some((key, std::env::var_os(key)?)))
            .collect())
    }
}

/// Observers may pass only validated, credential-free settings to a
/// digest-approved script or use them to open a tunnel. In particular,
/// an inherited route hasn't gone through the saved-file checks.
pub fn observer() -> Result<Settings, &'static str> {
    for_observer(client()?)
}

fn for_observer(values: Environment) -> Result<Settings, &'static str> {
    let settings: Settings = values
        .into_iter()
        .map(|(key, value)| Ok((key.to_owned(), value.into_string().map_err(|_| INVALID)?)))
        .collect::<Result<_, &'static str>>()?;
    safe_values(&settings).then_some(settings).ok_or(INVALID)
}

fn save(home: &Path, settings: &Settings) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(settings).map_err(|_| INVALID)?;
    if bytes.len() as u64 > LIMIT || !valid(settings) {
        return Err(INVALID);
    }
    let dest = home.join(FILE);
    let folder = dest.parent().ok_or(UNREADABLE)?;
    let _ = open(home)?;
    trusted_parent(home)?;
    let _lock = private_file::lock_config(folder).map_err(|_| UNREADABLE)?;
    trusted_parent(home)?;
    let _ = open(home)?;
    let mut temp = tempfile::NamedTempFile::new_in(folder).map_err(|_| UNREADABLE)?;
    if !private_file::owned_private_regular(temp.as_file()).unwrap_or(false) {
        return Err(UNREADABLE);
    }
    temp.write_all(&bytes).map_err(|_| UNREADABLE)?;
    temp.as_file().sync_all().map_err(|_| UNREADABLE)?;
    temp.persist(&dest).map_err(|_| UNREADABLE)?;
    private_file::sync_dir(folder).map_err(|_| UNREADABLE)
}

fn clear(home: &Path) -> Result<(), &'static str> {
    if open(home)?.is_none() {
        return Ok(());
    }
    let dest = home.join(FILE);
    let folder = dest.parent().ok_or(UNREADABLE)?;
    let _lock = private_file::lock_config(folder).map_err(|_| UNREADABLE)?;
    if open(home)?.is_some() {
        fs::remove_file(&dest).map_err(|_| UNREADABLE)?;
        private_file::sync_dir(folder).map_err(|_| UNREADABLE)?;
    }
    Ok(())
}

fn describe(settings: Settings) -> String {
    if settings.is_empty() {
        return "No saved proxy. Clients use the proxy settings they inherit.".into();
    }
    format!(
        "Saved for clients without a proxy · {}",
        settings.into_keys().collect::<Vec<_>>().join(", ")
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Show,
    Save,
    Clear,
}

pub fn configure(home: &Path, action: Action) -> Result<String, &'static str> {
    if !cfg!(unix) {
        return Err("Managed proxy settings require macOS or Linux.");
    }
    // A successful edit reports the operation that held the writer lock.
    // A later edit must not turn our confirmation into an error.
    let settings = match action {
        Action::Save => {
            let mut settings = Settings::new();
            for key in KEYS {
                if let Some(value) = std::env::var_os(key) {
                    settings.insert(key.into(), value.into_string().map_err(|_| INVALID)?);
                }
            }
            save(home, &settings)?;
            settings
        }
        Action::Clear => {
            clear(home)?;
            Settings::new()
        }
        Action::Show => read(home)?,
    };
    Ok(describe(settings))
}

#[cfg(all(test, unix))]
#[path = "proxy_tests.rs"]
mod tests;
