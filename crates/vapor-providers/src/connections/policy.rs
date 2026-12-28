// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An organization restricts access. A per-client preference only affects
//! new interactive starts and never grants access to a destination.

use super::*;
use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
use vapor_proto::connection::ConnectionDefault;

const USER_CHOICES: &str = "vapor/managed-defaults.json";
const ONLY: &str = "Your organization requires a connection. Run `vapor connections here` in your terminal to see the approved choices.";
const OUTDATED: &str = "Your default changed or is unavailable. Review `vapor connections list`, then choose a default again or run `vapor connections forget CLIENT`.";
const ADMIN_DEFAULT: &str = "Your administrator sets the default for this client. Use --connection NAME for one approved session.";
const LOST: &str =
    "The connection or policy changed. Run `vapor connections here` and review your choice again.";
const BAD_POLICY: &str = "Check the version, connections, and client defaults in /etc/vapor/connections.json with your administrator.";

/// Missing keys are optional. An explicit null must never disable a restriction.
pub(super) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

// Struct fields reject duplicate client keys as well as unknown clients.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DefaultNames {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    codex: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    claude: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    agy: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preference {
    client: ProviderKind,
    id: String,
    revision: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Remembered {
    choices: Vec<Preference>,
}

impl Remembered {
    pub(super) fn apply(&self, catalog: &mut Catalog) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for pref in &self.choices {
            if !seen.insert(pref.client)
                || !name(&pref.id, 64)
                || pref.revision.len() != 64
                || !pref.revision.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(INVALID.into());
            }
            let stale = !catalog.connections.iter().any(|b| {
                b.connection.id == pref.id
                    && b.connection.source.provider() == pref.client
                    && b.revision == pref.revision
            });
            // Administrator choices are already present. Do not replace them.
            catalog
                .policy
                .defaults
                .entry(pref.client)
                .or_insert_with(|| ConnectionDefault {
                    id: pref.id.clone(),
                    revision: pref.revision.clone(),
                    admin: false,
                    stale,
                });
        }
        Ok(())
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.choices.iter().any(|p| p.id == id)
    }
}

impl Config {
    pub(super) fn apply_policy(&self, catalog: &mut Catalog) -> Result<(), String> {
        if self.version == 1
            && self.connections_only.is_none()
            && self.defaults.is_none()
            && self.remembered.is_none()
        {
            return Ok(());
        }
        if self.version != 2 {
            return Err(INVALID.into());
        }
        if !catalog.policy.managed {
            if self.connections_only.is_some() || self.defaults.is_some() {
                return Err(INVALID.into());
            }
            return self.remembered.as_ref().ok_or(INVALID)?.apply(catalog);
        }
        if self.remembered.is_some() || self.connections.is_empty() {
            return Err(BAD_POLICY.into());
        }
        catalog.policy.managed_preferences = true;
        catalog.policy.connections_only = self.connections_only.ok_or(BAD_POLICY)?;
        if let Some(names) = &self.defaults {
            for (client, name) in [
                (Codex, &names.codex),
                (Claude, &names.claude),
                (Antigravity, &names.agy),
            ] {
                let Some(id) = name else { continue };
                let selected = catalog
                    .connections
                    .iter()
                    .find(|b| b.connection.id == *id && b.connection.source.provider() == client)
                    .ok_or(BAD_POLICY)?;
                catalog.policy.defaults.insert(
                    client,
                    ConnectionDefault {
                        id: id.clone(),
                        revision: selected.revision.clone(),
                        admin: true,
                        stale: false,
                    },
                );
            }
        }
        Ok(())
    }
}

/// For system work unrelated to a particular person's preferred client.
/// This check never reads their home or chooses a metered destination.
pub fn allow_subscriptions() -> Result<(), String> {
    if let Some(system) = managed()? {
        system.catalog(true, false)?.allow_logins()?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision<'a> {
    Folder(&'a Bound),
    Explicit(&'a Bound),
    Default(&'a Bound),
    Login,
    Choose,
    Unavailable,
    Stale,
}

impl<'a> Decision<'a> {
    pub fn selected(self) -> Result<Option<&'a Bound>, String> {
        match self {
            Self::Folder(b) | Self::Explicit(b) | Self::Default(b) => Ok(Some(b)),
            Self::Login => Ok(None),
            Self::Choose => Err(
                "Choose an approved connection with --connection NAME. Run `vapor connections list` to see your options.".into()
            ),
            Self::Unavailable => Err(
                "Your organization has no connection for this client. Run `vapor connections list` or ask your administrator.".into()
            ),
            Self::Stale => Err(OUTDATED.into()),
        }
    }
}

impl Catalog {
    pub fn allow_logins(&self) -> Result<(), String> {
        if self.policy.connections_only {
            Err(ONLY.into())
        } else {
            Ok(())
        }
    }

    /// Ordinary work includes already chosen subscriptions and autonomous jobs.
    /// An optional preference never turns either one into a metered launch.
    pub fn allow_ordinary(&self, cwd: &Path) -> Result<(), String> {
        self.allow_logins()?;
        if project_id(&self.projects, cwd)?.is_some() {
            return Err("This folder requires a connection. Run `vapor connections here` to see which client to use.".into());
        }
        Ok(())
    }

    pub fn decide(
        &self,
        cwd: &Path,
        client: ProviderKind,
        id: Option<&str>,
    ) -> Result<Decision<'_>, String> {
        let required = project_id(&self.projects, cwd)?;
        if let (Some(requested), Some(required)) = (id, required)
            && requested != required
        {
            return Err("This folder requires a different connection. Run `vapor connections here` to see what to start.".into());
        }
        if let Some(id) = required.or(id) {
            let b = self
                .connections
                .iter()
                .find(|b| b.connection.id == id)
                .ok_or(UNKNOWN)?;
            if b.connection.source.provider() != client {
                return Err(if required.is_some() {
                    "This folder requires another client. Run `vapor connections here` to see what to start."
                } else {
                    "This connection uses a different client. Run `vapor connections list` to see which client to use."
                }.into());
            }
            return Ok(if required.is_some() {
                Decision::Folder(b)
            } else {
                Decision::Explicit(b)
            });
        }
        let matches = |b: &&Bound| b.connection.source.provider() == client;
        if let Some(p) = self.policy.defaults.get(&client) {
            return Ok(self
                .connections
                .iter()
                .filter(matches)
                .find(|b| !p.stale && b.connection.id == p.id && b.revision == p.revision)
                .map_or(Decision::Stale, Decision::Default));
        }
        Ok(if !self.policy.connections_only {
            Decision::Login
        } else if self
            .connections
            .iter()
            .any(|b| b.connection.source.provider() == client)
        {
            Decision::Choose
        } else {
            Decision::Unavailable
        })
    }
}

pub(super) fn user_choices(home: &Path) -> Result<Remembered, String> {
    load_file(&config_dir(home)?, USER_CHOICES, false)
        .map(Option::unwrap_or_default)
        .map_err(|_| {
            "Check the owner, permissions, and contents of ~/.config/vapor/managed-defaults.json."
                .into()
        })
}

pub fn set_default(home: &Path, selected: &Selection) -> Result<(), String> {
    change_default(home, selected.source.provider(), Some(selected), managed)
}

pub fn forget_default(home: &Path, client: ProviderKind) -> Result<(), String> {
    change_default(home, client, None, managed)
}

/// Personal preferences are part of the versioned personal file. On managed
/// machines store only reviewed IDs and revisions alongside it. A machine
/// policy replaces the personal declarations, never imports or mutates them.
pub(super) fn change_default(
    home: &Path,
    client: ProviderKind,
    selected: Option<&Selection>,
    system: impl Fn() -> Result<Option<Config>, String>,
) -> Result<(), String> {
    let dir = config_dir(home)?;
    let _lock = lock_config(&dir.join(FILE))?;
    write_default(home, &dir, client, selected, system)
}

/// [prompt.default] Recheck what the person saw while holding the same lock as
/// terminal edits. A failed model save must leave the reviewed payer in place.
pub fn review_default(
    home: &Path,
    client: ProviderKind,
    previous: Option<&ConnectionDefault>,
    selected: Option<&Selection>,
    save: impl FnOnce(&Catalog) -> Result<(), String>,
) -> Result<(), String> {
    let dir = config_dir(home)?;
    let _lock = lock_config(&dir.join(FILE))?;
    let catalog = read(home)?;
    if catalog.policy.defaults.get(&client) != previous {
        return Err(LOST.into());
    }
    if previous.is_none() && selected.is_none() {
        catalog.allow_logins()?;
        return save(&catalog);
    }
    if !catalog.policy.can_remember(client) {
        return Err(ADMIN_DEFAULT.into());
    }
    if let Some(choice) = selected
        && (choice.source.provider() != client
            || !catalog.connections.iter().any(|b| b.selection() == *choice))
    {
        return Err(LOST.into());
    }
    save(&catalog)?;
    write_default(home, &dir, client, selected, managed)
}

fn write_default(
    home: &Path,
    dir: &Path,
    client: ProviderKind,
    selected: Option<&Selection>,
    system: impl Fn() -> Result<Option<Config>, String>,
) -> Result<(), String> {
    let machine = system()?;
    let mut config = match machine.as_ref() {
        Some(c) if c.version != 2 => {
            return Err("Ask your administrator to upgrade the managed connections file to version 2 to remember a default.".into());
        }
        Some(_) => None,
        None => Some(personal(home)?),
    };
    let catalog = match (&machine, &config) {
        (Some(c), _) => c.catalog(true, false)?,
        (_, Some(c)) => c.catalog(false, false)?,
        _ => return Err(LOST.into()),
    };
    let mut saved = match &mut config {
        Some(c) => c.remembered.take().unwrap_or_default(),
        None => user_choices(home)?,
    };
    if !catalog.policy.can_remember(client) {
        return Err(ADMIN_DEFAULT.into());
    }
    if let Some(choice) = selected
        && (choice.source.provider() != client
            || !catalog.connections.iter().any(|b| b.selection() == *choice))
    {
        return Err(LOST.into());
    }
    let len = saved.choices.len();
    saved.choices.retain(|p| p.client != client);
    if let Some(choice) = selected {
        saved.choices.push(Preference {
            client,
            id: choice.id.clone(),
            revision: choice.revision.clone(),
        });
    } else if len == saved.choices.len() {
        return Err("You have no remembered default for this client.".into());
    }
    let (file, bytes) = match &mut config {
        Some(c) => {
            c.version = if saved.choices.is_empty() { 1 } else { 2 };
            c.remembered = (!saved.choices.is_empty()).then_some(saved);
            c.catalog(false, false)?;
            (FILE, serde_json::to_vec_pretty(c))
        }
        None => {
            let mut validated = catalog.clone();
            saved.apply(&mut validated)?;
            (USER_CHOICES, serde_json::to_vec_pretty(&saved))
        }
    };
    let bytes = bytes.map_err(|_| WRITE)?;
    if bytes.len() > MAX_BYTES {
        return Err(WRITE.into());
    }
    let current = system()?;
    if let Some(current) = current {
        if machine.is_none() || current.version != 2 || current.catalog(true, false)? != catalog {
            return Err(LOST.into());
        }
    } else if machine.is_some() {
        return Err(LOST.into());
    }
    replace(&dir.join(file), &bytes).map_err(|_| WRITE.into())
}
