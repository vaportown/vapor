// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local connection declarations. A managed file replaces the entire personal file.
//! Neither discovery nor a project binding reads a credential or starts a client.

use crate::connection_launch;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vapor_os::private_file::{self, Create};
use vapor_proto::ProviderKind;
use vapor_proto::connection::{Bound, Connection, Policy, Selection};

mod policy;
#[cfg(test)]
use policy::change_default;
pub use policy::{Decision, allow_subscriptions, forget_default, review_default, set_default};
use policy::{DefaultNames, Remembered, present};
#[cfg(test)]
mod policy_tests;

const FILE: &str = "vapor/connections.json";
const MAX_BYTES: usize = 1024 * 1024;
const MANAGED: &str = "Your administrator manages connections in /etc/vapor/connections.json. Ask them to change the file.";
const INVALID: &str = "Check the fields and version in connections.json. Run `vapor connections --help` for the options.";
const UNKNOWN: &str =
    "Unknown connection. Run `vapor connections list` to see the available names.";
const FOLDER: &str = "Vapor couldn't verify the project folder. Choose an accessible folder.";
const WRITE: &str =
    "Vapor couldn't save connections.json. Check permissions on ~/.config/vapor and try again.";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u8,
    connections: Vec<Connection>,
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    connections_only: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    defaults: Option<DefaultNames>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    remembered: Option<Remembered>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    path: PathBuf,
    connection: String,
    // An administrator can supply the binding with the declaration in one file.
    // A personal binding authorizes only the revision chosen at bind time.
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    folder_key: Option<String>,
}

pub type Projects = BTreeMap<PathBuf, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub policy: Policy,
    pub connections: Vec<Bound>,
    pub projects: Projects,
}

pub fn list(home: &Path) -> Result<Vec<Bound>, String> {
    Ok(read(home)?.connections)
}

pub fn list_with_projects(home: &Path) -> Result<(Vec<Bound>, Projects), String> {
    let catalog = read(home)?;
    Ok((catalog.connections, catalog.projects))
}

pub fn read(home: &Path) -> Result<Catalog, String> {
    effective(home, managed()?)
}

fn effective(home: &Path, system: Option<Config>) -> Result<Catalog, String> {
    match system {
        Some(config) => {
            let mut catalog = config.catalog(true, false)?;
            if config.version == 2 {
                policy::user_choices(home)?.apply(&mut catalog)?;
            }
            Ok(catalog)
        }
        None => personal(home)?.catalog(false, false),
    }
}

pub fn project_id<'a>(projects: &'a Projects, cwd: &Path) -> Result<Option<&'a str>, String> {
    Ok(project_binding(projects, cwd)?.map(|(_, id)| id))
}

/// Inspection and launch must agree even when a project is reached through a link.
pub fn project_binding<'a>(
    projects: &'a Projects,
    cwd: &Path,
) -> Result<Option<(&'a Path, &'a str)>, String> {
    if projects.is_empty() {
        return Ok(None);
    }
    let folder = resolve(cwd)?;
    // A declared mount can appear as a link after discovery. Follow aliases
    // into a project, but never follow a replacement for the binding itself.
    if cwd != folder
        && let Some(root) = std::path::absolute(cwd)
            .map_err(|_| FOLDER)?
            .ancestors()
            .find(|root| projects.contains_key(*root))
        && resolve(root)? != root
    {
        return Err(FOLDER.into());
    }
    Ok(folder.ancestors().find_map(|p| {
        projects
            .get_key_value(p)
            .map(|(path, id)| (path.as_path(), id.as_str()))
    }))
}

/// Resolve a fresh start. Reopening callers supply the exact saved ID and verify its revision.
pub fn select(
    home: &Path,
    cwd: &Path,
    provider: ProviderKind,
    id: Option<&str>,
) -> Result<Option<Bound>, String> {
    read(home)?.select(cwd, provider, id)
}

impl Catalog {
    pub fn select(
        self,
        cwd: &Path,
        provider: ProviderKind,
        id: Option<&str>,
    ) -> Result<Option<Bound>, String> {
        Ok(self.decide(cwd, provider, id)?.selected()?.cloned())
    }
}

fn resolve(folder: &Path) -> Result<PathBuf, String> {
    let path = folder.canonicalize().map_err(|_| FOLDER)?;
    if !path.is_dir() {
        return Err(FOLDER.into());
    }
    Ok(path)
}

/// An administrator can bind a mount or another user's folder by name.
/// Check the deepest visible ancestor so a missing suffix cannot hide a link.
fn managed_folder(path: &Path) -> bool {
    let unavailable = |e: &io::Error| {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
        )
    };
    for folder in path.ancestors() {
        match folder.symlink_metadata() {
            Ok(info) if info.is_dir() => {}
            Err(e) if unavailable(&e) => continue,
            _ => return false,
        }
        match folder.canonicalize() {
            Ok(actual) => return actual == folder,
            Err(e) if unavailable(&e) => continue,
            Err(_) => return false,
        }
    }
    false
}

fn bound_folder(projects: &[Project], folder: &Path) -> Option<usize> {
    let absolute = std::path::absolute(folder).ok()?;
    let index = |path: &Path| projects.iter().position(|p| p.path == path);
    // Prefer the saved name if a link has replaced it. If the folder was
    // deleted, its nearest remaining parent can itself be an alias.
    index(&absolute).or_else(|| {
        let ancestor = absolute.ancestors().find(|p| p.exists())?;
        let parent = ancestor.canonicalize().ok()?;
        index(&parent.join(absolute.strip_prefix(ancestor).ok()?))
    })
}

fn name(value: &str, max: usize) -> bool {
    value.len() <= max
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub(crate) fn validate_fields(c: &Connection) -> Result<(), String> {
    if !name(&c.id, 64) || c.profile.as_ref().is_some_and(|p| !name(p, 64)) {
        return Err("Use up to 64 letters, digits, dots, underscores, or hyphens for each ID and profile. Start with a letter or digit.".into());
    }
    if [&c.provider, &c.project, &c.location, &c.cloud_profile]
        .into_iter()
        .flatten()
        .any(|field| !name(field, 128))
    {
        return Err("Use names for the provider, project, location, and cloud profile. Paths and commands aren't allowed.".into());
    }
    if c.model.len() > 256
        || !c.model.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || c.model
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        || !c
            .model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
    {
        return Err("Give --model a model or deployment ID without spaces or flags.".into());
    }
    if c.payer.len() > 128
        || !c.payer.starts_with(char::is_alphanumeric)
        || c.payer.ends_with(' ')
        || !c
            .payer
            .chars()
            .all(|ch| ch.is_alphanumeric() || " &+.,_()'-".contains(ch))
    {
        return Err("Give --payer a short billing label such as \"Payments team\".".into());
    }
    if let Some(key) = &c.credential_env
        && (key.len() > 128
            || key.starts_with("VAPOR_")
            || !key.starts_with(|ch: char| ch.is_ascii_uppercase())
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
    {
        return Err("Give --credential-env an uppercase environment variable name such as WORK_API_KEY. Keep its value outside Vapor.".into());
    }
    // Reject common paste mistakes even in otherwise printable labels.
    for value in [
        Some(&c.id),
        Some(&c.model),
        Some(&c.payer),
        c.profile.as_ref(),
        c.endpoint.as_ref(),
        c.credential_env.as_ref(),
        c.project.as_ref(),
        c.location.as_ref(),
        c.provider.as_ref(),
        c.cloud_profile.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        if value.split([' ', '/', ':']).any(|part| {
            ["sk-", "sk_", "AIza", "ghp_", "github_pat_"]
                .iter()
                .any(|prefix| part.starts_with(prefix))
                || (part.len() == 20
                    && (part.starts_with("AKIA") || part.starts_with("ASIA"))
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        }) {
            return Err(
                "Keep keys outside Vapor. Pass the variable name with --credential-env.".into(),
            );
        }
    }
    Ok(())
}

fn revision(connection: &Connection, managed: bool) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(1u8, managed, connection)).map_err(|_| INVALID)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl Config {
    fn catalog(&self, managed: bool, unbinding: bool) -> Result<Catalog, String> {
        let mut ids = BTreeSet::new();
        let mut connections = Vec::new();
        for connection in &self.connections {
            connection_launch::validate(connection)?;
            if !ids.insert(connection.id.to_ascii_lowercase()) {
                return Err(
                    "Choose distinct connection IDs. Capitalization alone can't distinguish them."
                        .into(),
                );
            }
            connections.push(Bound {
                connection: connection.clone(),
                revision: revision(connection, managed)?,
            });
        }
        let project_error = |message: &str| {
            if managed {
                "Vapor couldn't verify a managed project binding. Ask your administrator to check the paths, connections, and revisions in /etc/vapor/connections.json.".to_owned()
            } else {
                message.to_owned()
            }
        };
        let mut projects = Projects::new();
        for record in &self.projects {
            let path = &record.path;
            if !path.is_absolute()
                || path.parent().is_none()
                || path.to_str().is_none_or(|s| {
                    s.chars().any(char::is_control)
                        || managed
                            && s.split('/')
                                .skip(1)
                                .any(|part| matches!(part, "" | "." | ".."))
                })
                || projects
                    .insert(path.clone(), record.connection.clone())
                    .is_some()
            {
                return Err(project_error(
                    "Use one binding per absolute project folder in connections.json.",
                ));
            }
            // Unbinding must work after a folder moves or a declaration changes.
            if unbinding {
                continue;
            }
            let verified = match &record.folder_key {
                Some(key) => {
                    resolve(path).as_ref() == Ok(path)
                        && crate::trail::profile_key(path).as_ref() == Some(key)
                }
                None => managed && managed_folder(path),
            };
            if !verified {
                return Err(project_error(
                    "A bound folder moved or can't be verified. Restore it or run `vapor connections unbind DIR`.",
                ));
            }
            let selected = connections
                .iter()
                .find(|b| b.connection.id == record.connection)
                .ok_or_else(|| project_error(UNKNOWN))?;
            if record
                .revision
                .as_ref()
                .map_or(!managed, |rev| *rev != selected.revision)
            {
                return Err(project_error(
                    "A bound connection changed. Run `vapor connections unbind DIR`, review the connection, and bind the folder again.",
                ));
            }
        }
        let mut catalog = Catalog {
            connections,
            projects,
            policy: Policy {
                managed,
                ..Policy::default()
            },
        };
        self.apply_policy(&mut catalog)?;
        Ok(catalog)
    }
}

fn load(base: &Path, managed: bool) -> Result<Option<Config>, String> {
    load_file(base, FILE, managed)
}

fn load_file<T: serde::de::DeserializeOwned>(
    base: &Path,
    path: &str,
    managed: bool,
) -> Result<Option<T>, String> {
    let denied = if managed {
        "Vapor couldn't read the managed connections. Ask your administrator to check /etc/vapor/connections.json."
    } else {
        "Vapor couldn't read connections.json. Check the owner and permissions on the file and ~/.config/vapor."
    };
    let file = match private_file::open_regular_below(base, Path::new(path)) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(denied.into()),
    };
    let dir = base.join("vapor").symlink_metadata().map_err(|_| denied)?;
    if !private_file::trusted_config(&dir, managed)
        || !private_file::trusted_config(&file.metadata().map_err(|_| denied)?, managed)
    {
        return Err(denied.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| denied)?;
    if bytes.len() > MAX_BYTES {
        return Err("Reduce connections.json to 1 MiB or less.".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| INVALID.into())
}

fn managed() -> Result<Option<Config>, String> {
    load(Path::new("/etc"), true).map_err(|_| {
        "Vapor couldn't read the managed settings. Ask your administrator to check the format, owner, and permissions of /etc/vapor/connections.json.".into()
    })
}

/// For recovery text when reading the catalog failed. Never grants access.
pub fn managed_file_present() -> bool {
    !matches!(managed(), Ok(None))
}

fn config_dir(home: &Path) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err("Set HOME to your absolute home folder.".into());
    }
    Ok(home.join(".config"))
}

fn personal(home: &Path) -> Result<Config, String> {
    Ok(load(&config_dir(home)?, false)?.unwrap_or_else(|| Config {
        version: 1,
        ..Config::default()
    }))
}

pub enum Edit {
    Add(Connection),
    Remove(String),
    Bind { id: String, path: PathBuf },
    Unbind(PathBuf),
}

pub fn edit(home: &Path, change: Edit) -> Result<Option<Selection>, String> {
    edit_with(home, change, managed)
}

fn edit_with(
    home: &Path,
    change: Edit,
    system: impl Fn() -> Result<Option<Config>, String>,
) -> Result<Option<Selection>, String> {
    if system()?.is_some() {
        return Err(MANAGED.into());
    }
    let file = config_dir(home)?.join(FILE);
    let _lock = lock_config(&file)?;
    let mut config = personal(home)?;
    let unbinding = matches!(change, Edit::Unbind(_));
    config.catalog(false, unbinding)?;
    let selected = match change {
        Edit::Add(connection) => {
            let id = connection.id.clone();
            config.connections.push(connection);
            Some(id)
        }
        Edit::Remove(id) => {
            if config.projects.iter().any(|p| p.connection == id) {
                return Err("Run `vapor connections unbind DIR` on each bound folder before removing this connection.".into());
            }
            let index = config
                .connections
                .iter()
                .position(|c| c.id == id)
                .ok_or(UNKNOWN)?;
            if config.remembered.as_ref().is_some_and(|r| r.contains(&id)) {
                return Err(
                    "This is a default. Run `vapor connections forget CLIENT` before removing it."
                        .into(),
                );
            }
            config.connections.remove(index);
            None
        }
        Edit::Bind { id, path } => {
            let connection = config
                .connections
                .iter()
                .find(|c| c.id == id)
                .ok_or(UNKNOWN)?;
            let path = resolve(&path)?;
            config.projects.push(Project {
                folder_key: Some(crate::trail::profile_key(&path).ok_or(FOLDER)?),
                path,
                connection: id.clone(),
                revision: Some(revision(connection, false)?),
            });
            Some(id)
        }
        Edit::Unbind(path) => {
            let index = bound_folder(&config.projects, &path)
                .ok_or("This folder has no direct binding. Run `vapor connections here` in that folder to check its parents.")?;
            config.projects.remove(index);
            None
        }
    };
    let next = config.catalog(false, unbinding)?;
    let bytes = serde_json::to_vec_pretty(&config).map_err(|_| INVALID)?;
    if bytes.len() > MAX_BYTES {
        return Err("Reduce connections.json to 1 MiB or less.".into());
    }
    if system()?.is_some() {
        return Err(MANAGED.into());
    }
    replace(&file, &bytes).map_err(|_| WRITE)?;
    Ok(next
        .connections
        .into_iter()
        .find(|c| Some(&c.connection.id) == selected.as_ref())
        .map(|b| b.selection()))
}

fn lock_config(file: &Path) -> Result<fs::File, String> {
    let dir = file.parent().ok_or(WRITE)?;
    private_file::create_dir(dir, true).map_err(|_| WRITE)?;
    if !private_file::trusted_config(&dir.symlink_metadata().map_err(|_| WRITE)?, false) {
        return Err(WRITE.into());
    }
    private_file::lock(&file.with_extension("lock")).map_err(|_| WRITE.into())
}

pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension(format!("{:016x}.new", rand::random::<u64>()));
    let mut file = private_file::open(&temporary, Create::New)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })?;
    private_file::sync_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)
}

#[cfg(test)]
mod tests;
