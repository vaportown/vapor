// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Personal defaults for new sessions. Only the connection store can select a payer.

use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use toml_edit::{Document, Item};
use vapor_os::{paths, private_file};
use vapor_proto::home::{Client, Effort, Family, Personal, SubscriptionOrder};
use vapor_proto::settings::Quality;

use vapor_proto::ProviderKind;

const MAX_BYTES: usize = 1024 * 1024;
const TOO_LARGE: &str = "Reduce Vapor's config.toml to 1 MiB or less.";
const READ: &str = "Vapor couldn't read its config.toml. Check the file's owner and permissions.";
const WRITE: &str =
    "Vapor couldn't save config.toml. Check permissions on its folder and try again.";
const CHANGED: &str = "config.toml changed. Review the new defaults and try again.";
const INVALID: &str =
    "Choose one subscription model per client and a supported effort for each model.";

fn path(home: &Path) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err("Set HOME to your absolute home folder.".into());
    }
    // Share the updater's folder, including its XDG choice on Linux. A
    // separate profile must never fall through to this process's own file.
    if paths::local_client_home().as_deref() == Some(home)
        && let Some(dir) = paths::settings_dir()
    {
        return Ok(dir.join("config.toml"));
    }
    Ok(home.join(".config/vapor/config.toml"))
}

// Windows validates the folder ACL when opening private files. On Unix a
// readable setting can be shared, but only its owner should be able to edit it.
fn check_owner(metadata: io::Result<std::fs::Metadata>) -> Result<(), String> {
    let metadata = metadata.map_err(|_| READ)?;
    if private_file::is_private(&metadata).is_some()
        && !private_file::trusted_config(&metadata, false)
    {
        return Err(READ.into());
    }
    Ok(())
}

fn load(path: &Path) -> Result<String, String> {
    let file = match private_file::open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(_) => return Err(READ.into()),
    };
    let parent = path.parent().ok_or(READ)?;
    check_owner(parent.symlink_metadata())?;
    check_owner(file.metadata())?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| READ)?;
    if bytes.len() > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    String::from_utf8(bytes).map_err(|_| {
        "Save Vapor's config.toml as UTF-8. Vapor can't read defaults or check for updates.".into()
    })
}

/// Stable family names shared by the file and agent inspection.
pub fn model_name(family: Family) -> &'static str {
    match family {
        Family::Grok => "grok",
        Family::Fable => "fable",
        Family::Opus => "opus",
        Family::Sonnet => "sonnet",
        Family::Astra => "astra",
        Family::Sol => "sol",
        Family::Terra => "terra",
        Family::Carbon => "carbon",
        Family::Neon => "neon",
        Family::Helium => "helium",
        Family::AntigravityOpus => "claude-opus",
        Family::AntigravitySonnet => "claude-sonnet",
        Family::Kimi => "kimi",
        Family::DeepSeek => "deepseek",
        Family::Glm => "glm",
        Family::Mistral => "mistral",
        Family::OpenRouter => "openrouter",
        Family::Local => "local",
    }
}

fn family(name: &str) -> Option<Family> {
    Family::ALL
        .into_iter()
        .find(|&f| f.client() != Client::OpenCode && model_name(f).eq_ignore_ascii_case(name))
}

fn client(key: &str) -> Option<Client> {
    ProviderKind::from_command(key)
        .filter(|kind| kind.command() == key)
        .map(Client::subscription)
}

fn order(value: &Item) -> Option<SubscriptionOrder> {
    let list = value.as_array()?;
    list.iter()
        .map(|v| ProviderKind::from_command(v.as_str()?))
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()
}

fn at(raw: &str, span: Option<Range<usize>>, action: &str) -> String {
    let pos = span.map_or(0, |span| span.start.min(raw.len()));
    let line = raw.as_bytes()[..pos]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1;
    format!("Vapor's config.toml, line {line}. {action}")
}

fn parse(raw: &str) -> Result<Document<&str>, String> {
    Document::parse(raw).map_err(|error| {
        at(
            raw,
            error.span(),
            "Fix the TOML syntax so Vapor can read defaults and check for updates.",
        )
    })
}

fn efforts(raw: &str, item: &Item, prefs: &mut Personal) -> Result<(), String> {
    let table = item
        .as_table_like()
        .ok_or_else(|| at(raw, item.span(), "Use a [defaults.efforts] table."))?;
    if table.len() > Family::ALL.len() {
        return Err(at(raw, item.span(), "Set only one effort for each model."));
    }
    for (name, value) in table.iter() {
        let Some(family) = family(name) else {
            return Err(at(
                raw,
                value.span(),
                "Use a subscription model name under [defaults.efforts].",
            ));
        };
        let level = Effort::ALL.into_iter().find(|&e| {
            Some(e.name()) == value.as_str()
                && (e.is_step() || (e == Effort::Persistent && family.client() == Client::Codex))
        });
        if let Some(level) = level
            && !prefs.efforts.iter().any(|&(f, _)| family == f)
        {
            prefs.efforts.push((family, level));
        } else {
            prefs.problems.insert(
                family.client(),
                at(
                    raw,
                    value.span(),
                    "Choose one supported effort for this model.",
                ),
            );
        }
    }
    Ok(())
}

fn ultra(raw: &str, item: &Item, prefs: &mut Personal) -> Result<(), String> {
    let list = item.as_array().ok_or_else(|| {
        at(
            raw,
            item.span(),
            "List Claude Code or Codex models in ultra.",
        )
    })?;
    if list.len() > Family::ALL.len() {
        return Err(at(raw, item.span(), "List each model only once for Ultra."));
    }
    for value in list {
        let Some(family) = value.as_str().and_then(family) else {
            return Err(at(
                raw,
                value.span(),
                "Choose a Claude Code or Codex model for Ultra.",
            ));
        };
        if !matches!(family.client(), Client::Claude | Client::Codex)
            || prefs.ultra.contains(&family)
            || prefs
                .efforts
                .iter()
                .any(|&(f, e)| f == family && !matches!(e, Effort::Max | Effort::Xhigh))
        {
            prefs.problems.insert(
                family.client(),
                at(
                    raw,
                    value.span(),
                    "Use Ultra once per Claude Code or Codex model with xhigh or max.",
                ),
            );
        } else {
            prefs.ultra.push(family);
        }
    }
    Ok(())
}

fn decode(raw: &str, item: &Item, prefs: &mut Personal) -> Result<(), String> {
    let table = item
        .as_table_like()
        .ok_or_else(|| at(raw, item.span(), "Use a [defaults] table."))?;
    for (key, value) in table.iter() {
        match key {
            "order" => {
                prefs.order = Some(order(value).ok_or_else(|| {
                    at(
                        raw,
                        value.span(),
                        "List codex, claude, agy, and grok once each in order.",
                    )
                })?);
            }
            "home" => {
                prefs.home = value.as_str().and_then(client);
                if prefs.home.is_none() {
                    return Err(at(
                        raw,
                        value.span(),
                        "Set home to codex, claude, agy, or grok.",
                    ));
                }
            }
            "effort" => {
                prefs.quality = value.as_str().and_then(Quality::named);
                if prefs.quality.is_none() {
                    return Err(at(raw, value.span(), "Set effort to best or balanced."));
                }
            }
            "efforts" => efforts(raw, value, prefs)?,
            "ultra" => {}
            _ => {
                let Some(client) = client(key) else {
                    return Err(at(
                        raw,
                        value.span(),
                        "Check the setting name under [defaults].",
                    ));
                };
                match value.as_str().and_then(family) {
                    Some(f) if f.client() == client => prefs.models.push(f),
                    _ => {
                        let action = match client {
                            Client::Codex => "Set codex to astra, sol, or terra.",
                            Client::Claude => "Set claude to fable, opus, or sonnet.",
                            Client::Grok => {
                                "Use grok = \"grok\" for the newest supported release on this login."
                            }
                            _ => "Set agy to neon, carbon, helium, claude-opus, or claude-sonnet.",
                        };
                        prefs.problems.insert(client, at(raw, value.span(), action));
                    }
                }
            }
        }
    }
    if let (Some(first), Some(order)) = (prefs.home, prefs.order)
        && first != order.clients()[0]
    {
        return Err(at(
            raw,
            item.span(),
            "Remove home or put that client first in order.",
        ));
    }
    if let Some(list) = table.get("ultra") {
        ultra(raw, list, prefs)?;
    }
    Ok(())
}

fn sort(prefs: &mut Personal) {
    prefs.models.sort_unstable();
    prefs.efforts.sort_unstable();
    prefs.ultra.sort_unstable();
}

fn personal(doc: &Document<&str>, raw: &str) -> Option<Personal> {
    let item = doc.get("defaults")?;
    let mut prefs = Personal {
        revision: format!("{:x}", Sha256::digest(raw.as_bytes())),
        ..Personal::default()
    };
    prefs.error = decode(raw, item, &mut prefs).err();
    sort(&mut prefs);
    Some(prefs)
}

/// A missing section leaves the original choice available for one-time import.
/// A bad model for one client doesn't hide another client's saved preference.
pub fn read(home: &Path) -> Result<Option<Personal>, String> {
    let raw = load(&path(home)?)?;
    Ok(personal(&parse(&raw)?, &raw))
}

/// Save against the revision displayed by the caller. The same lock covers an
/// updater changing `[update]`, and a second read catches a manual edit.
pub fn save(home: &Path, preferences: &Personal, expected: Option<&str>) -> Result<(), String> {
    let path = path(home)?;
    let dir = path.parent().ok_or(WRITE)?;
    let _lock = private_file::lock_config(dir).map_err(|_| WRITE)?;
    // The first save has no config.toml for load() to verify.
    check_owner(dir.symlink_metadata()).map_err(|_| WRITE)?;
    let raw = load(&path)?;
    let edited = edit::apply(&raw, preferences, expected)?;
    if raw != edited {
        if load(&path)? != raw {
            return Err(CHANGED.into());
        }
        crate::connections::replace(&path, edited.as_bytes()).map_err(|_| WRITE)?;
    }
    Ok(())
}

mod edit;
#[cfg(test)]
mod tests;
