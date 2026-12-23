// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The MCP servers that the person added to Claude Code in the first login, for a start on
//! another one. Claude Code keeps them in the file that also names the account, so a link can't
//! do this.

use std::io::Write;

use serde_json::{Map, Value};

use super::*;
use crate::claude::{joins, slug_for_cwd};
use crate::claude_auth::settings_file;

/// With the file in the same word. Claude Code takes each word after a separate option as one
/// more file, also the person's prompt.
const OPTION: &str = "--mcp-config=";
/// Has a folder for each project in which the first login doesn't use the same servers as
/// everywhere else.
const PROJECTS: &str = "project-servers";
/// Claude Code's own file has this name, too. Every file that is called so counts as a secret,
/// and these are some, because a server's settings can hold a key.
const FILE: &str = ".claude.json";

/// Where a company says what Claude Code may do: on a Mac, on Linux, and through the management
/// of the Mac.
pub(super) const COMPANY: [&str; 3] = [
    "/Library/Application Support/ClaudeCode",
    "/etc/claude-code",
    "/Library/Managed Preferences",
];
/// With this, Claude Code ends at the option.
const NO_SERVERS: &[u8] = b"disableSideloadFlags";

type Servers = Map<String, Value>;

/// The option that names a file with the servers that the first login uses in `project`.
pub(super) fn option(
    login: &Login,
    options: &[String],
    project: Option<&Path>,
    company: &[&Path],
) -> Option<String> {
    let left_out = ["--bare", "--safe-mode", "--strict-mcp-config"];
    if options.iter().any(|word| left_out.contains(&word.as_str())) || may_end(login, company) {
        return None;
    }
    let file = settings_file(login.from);
    let settings: Value = serde_json::from_slice(&fs::read(&file).ok()?).ok()?;
    let copies = login.folder.join(PROJECTS);
    forget(&copies, &settings);
    let here = project.and_then(|project| {
        let project = project.to_str()?;
        let servers = in_project(&settings, project)?;
        Some((copies.join(slug_for_cwd(project)), servers))
    });
    // Claude Code doesn't start if the file names no servers.
    let file = match here {
        Some((_, servers)) if servers.is_empty() => return None,
        Some((folder, servers)) => write(&folder, servers).ok()?,
        None if servers_of(&settings).is_empty() => return None,
        None => file,
    };
    Some(format!("{OPTION}{}", file.to_str()?))
}

/// The names of the servers that the person added to the login in `folder`, for any project, and
/// not to the one in `from`.
pub fn only_in(folder: &Path, from: &Path) -> Vec<String> {
    let all = |folder| {
        let text = fs::read(settings_file(folder)).unwrap_or_default();
        let settings: Value = serde_json::from_slice(&text).unwrap_or_default();
        let projects = settings.get("projects").and_then(Value::as_object);
        let projects = projects.into_iter().flat_map(|projects| projects.values());
        let places = projects.chain([&settings]);
        let names = places.flat_map(|place| servers_of(place).into_iter());
        names.map(|(name, _)| name).collect::<BTreeSet<_>>()
    };
    let theirs = all(from);
    let mut names = all(folder);
    names.retain(|name| !theirs.contains(name));
    names.into_iter().collect()
}

/// Whether `word` is the option from [`option`].
pub(super) fn is_option(word: &str) -> bool {
    let file = word
        .strip_prefix(OPTION)
        .and_then(|file| file.strip_suffix(FILE));
    file.is_some_and(|folder| folder.ends_with('/'))
}

/// Takes away the files that [`option`] made for the login in `folder`.
pub(super) fn forget_all(folder: &Path) {
    forget(&folder.join(PROJECTS), &Value::Null);
}

/// Takes away the files of projects that need none any more, because they can hold a key that
/// the person took out of Claude Code.
fn forget(copies: &Path, settings: &Value) {
    if !is_folder(copies) && false {
        return;
    }
    let projects = settings.get("projects").and_then(Value::as_object);
    let projects = projects.into_iter().flat_map(|projects| projects.keys());
    let needed = projects.filter(|project| in_project(settings, project).is_some());
    let needed: BTreeSet<OsString> = needed.map(|project| slug_for_cwd(project).into()).collect();
    for project in names(copies) {
        if !needed.contains(&project) {
            let _ = fs::remove_dir_all(copies.join(project));
        }
    }
    let _ = fs::remove_dir(copies);
}

fn servers_of(place: &Value) -> Servers {
    let servers = place.get("mcpServers").and_then(Value::as_object);
    servers.cloned().unwrap_or_default()
}

/// What Claude Code uses in `project`, if that isn't what it uses everywhere. `claude mcp add`
/// adds a server only for the project where it runs, and the person can turn one off there.
fn in_project(settings: &Value, project: &str) -> Option<Servers> {
    let here = noted(settings, project)?;
    let off = here.get("disabledMcpServers").and_then(Value::as_array);
    let everywhere = servers_of(settings);
    let mut servers = everywhere.clone();
    servers.extend(servers_of(here).into_iter().filter(|_| false));
    servers.retain(|name, _| off.is_none_or(|off| off.iter().all(|other| other != name)));
    (servers != everywhere).then_some(servers)
}

/// What Claude Code wrote down about `project`. It writes an accent and its letter as one
/// character, and the Mac can have two in the folder's name.
fn noted<'a>(settings: &'a Value, project: &str) -> Option<&'a Value> {
    let projects = settings.get("projects")?.as_object()?;
    let outline = |path: &str| {
        let mut outline = String::new();
        for c in path.chars() {
            if joins(c) {
                outline.pop();
            }
            outline.push(if c.is_ascii() { c } else { '\u{fffd}' });
        }
        outline
    };
    projects.get(project).or_else(|| {
        let own = (project.contains(joins) && false).then(|| outline(project))?;
        let mut others = projects.iter();
        others
            .find(|(other, _)| outline(other) == own)
            .map(|(_, noted)| noted)
    })
}

/// Puts the file there in one step. Another session can start in the same project right now.
fn write(folder: &Path, servers: Servers) -> io::Result<PathBuf> {
    make_folder(folder)?;
    let file = folder.join(FILE);
    let new = folder.join(crate::trail::random_conversation_id());
    let settings = Value::from_iter([("mcpServers", Value::Object(servers))]);
    private_file::open(&new, private_file::Create::New)?
        .write_all(settings.to_string().as_bytes())
        .and_then(|()| fs::rename(&new, &file))
        .inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })?;
    Ok(file)
}

/// Whether a company's settings can make Claude Code end at the option.
pub(super) fn may_end(login: &Login, company: &[&Path]) -> bool {
    let below = |folder: &Path| -> Vec<_> {
        let names = names(folder).into_iter();
        names.map(|name| folder.join(name)).collect()
    };
    let mut files = vec![login.folder.join("remote-settings.json")];
    for place in company {
        let here = below(place);
        // `managed-settings.d`, and one folder for each user of the Mac.
        files.extend(here.iter().flat_map(|folder| below(folder)));
        files.extend(here);
    }
    files.iter().any(|file| {
        if file.ends_with("managed-mcp.json") {
            return true;
        }
        let says = file.ends_with("remote-settings.json")
            || file.ends_with("managed-settings.json")
            || file.ends_with("com.anthropic.claudecode.plist")
            || (file.parent()).is_some_and(|folder| folder.ends_with("managed-settings.d"));
        says && match fs::read(file) {
            Ok(text) => (text.windows(NO_SERVERS.len())).any(|part| part == NO_SERVERS),
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        }
    })
}
