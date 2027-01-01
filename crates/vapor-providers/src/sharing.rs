// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One set of instructions and tools for all of a person's logins of a client.
//!
//! The folder of a login that shares has links to the files of the person's first login. The
//! clients also write through them, so a permission rule that the person gives in one login
//! counts in every one. What the login had before stands beside the links in `before-sharing`,
//! and [`undo`] brings it back. Nothing that a login had is ever deleted, and no link that the
//! person made. That folder is there as long as the login shares, also when it is empty.
//!
//! Sign-ins, histories, and conversations stay with each login.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use toml_edit::{Document, Item};
use vapor_core::usage_outlook::series;
use vapor_os::private_file;
use vapor_proto::{AccountRecord, ProviderKind, Sharing};

use crate::claude_auth::same_folder;

mod launch;
mod notes;
mod servers;
#[cfg(test)]
mod tests;

pub use launch::apply;
pub(crate) use launch::{added_words, is_added};
pub use servers::only_in as own_servers;

/// Has what the login had before it shared.
pub(crate) const BEFORE: &str = "before-sharing";
/// Has what appeared in the login while it shared and stood in the way.
const WHILE: &str = "while-sharing";
/// Has the login's [`Mark`].
const MARK: &str = ".vapor-sharing";
const SKILLS: &str = "skills";
const PLUGINS: &str = "plugins";

/// Another start on the same login does the same work, which takes a moment.
const WAIT: Duration = Duration::from_secs(2);
/// How many days Claude Code keeps a conversation when its settings don't say.
const USUAL_DAYS: u64 = 30;
/// A larger file, or a deeper folder, counts as the login's own without being compared.
const LARGEST: u64 = 1024 * 1024;
const DEEPEST: usize = 6;

struct Places {
    /// Linked also while the first login has none. The clients write these, and whoever writes
    /// first writes for every login.
    always: &'static [&'static str],
    /// Linked while the first login has them. Codex warns about a link to a hooks file that
    /// isn't there, and it can't make a folder through a link.
    others: &'static [&'static str],
}

static CLAUDE: Places = Places {
    always: &["CLAUDE.md", "keybindings.json", "settings.json"],
    others: &[
        "agents",
        "commands",
        "hooks",
        "output-styles",
        "rules",
        "themes",
        "workflows",
    ],
};

static CODEX: Places = Places {
    always: &["AGENTS.md", "config.toml"],
    others: &[
        "AGENTS.override.md",
        "agents",
        "hooks",
        "hooks.json",
        "prompts",
        "rules",
    ],
};

/// The shared login uses `~/.gemini`. A private Antigravity login keeps its own files.
static ISOLATED: Places = Places {
    always: &[],
    others: &[],
};

/// Settings of Codex that name a file. It looks for a relative name in the login's own folder,
/// and it doesn't start without the first one.
const NAMED_FILES: [&str; 3] = [
    "model_instructions_file",
    "experimental_compact_prompt_file",
    "model_catalog_json",
];

/// Plugins that Codex gets from the account itself.
const ACCOUNT_MARKETPLACES: [&str; 4] = [
    "openai-curated-remote",
    "created-by-me-remote",
    "workspace-directory",
    "workspace-shared-with-me",
];

/// What a login has that the first login lacks or has differently.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Own {
    /// Names below the login's folder, such as `CLAUDE.md` and `skills/review`.
    pub names: Vec<String>,
    /// Whether some of them tell the agent how to work, and not only which tools it has.
    pub instructions: bool,
    /// Whether Claude Code learned something here that the first login's notes lack.
    pub memory: bool,
    /// Settings that each login keeps, because one of the two files has something for one login
    /// only, such as a key or a service, or because this login keeps its conversations longer.
    /// Its hooks stay with them.
    pub apart: Vec<String>,
}

impl Own {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && !self.memory
    }

    /// Files of one kind count together: “CLAUDE.md, settings.json, and 10 skills”.
    pub fn in_short(&self) -> String {
        let mut kinds: Vec<(&str, &str, usize)> = Vec::new();
        for name in &self.names {
            let kind = name.split('/').next().unwrap_or(name);
            match kinds.iter_mut().find(|(other, ..)| *other == kind) {
                Some((_, _, count)) => *count += 1,
                None => kinds.push((kind, name, 1)),
            }
        }
        let kinds = kinds.into_iter().map(|(kind, name, count)| match count {
            1 => name.to_owned(),
            _ => format!("{count} {kind}"),
        });
        series(&kinds.collect::<Vec<_>>())
    }
}

/// The folder whose instructions and tools the logins of `client` share. That is the person's
/// own one, `~/.claude` or `~/.codex`, unless its login stands alone.
///
/// `rows` are the logins on this computer without the one that asks.
pub fn source(rows: &[AccountRecord], client: ProviderKind, home: &Path) -> Option<PathBuf> {
    let usual = usual_folder(client, home)?;
    let rows = rows.iter().filter(|row| row.provider == client);
    let rows = rows.filter_map(|row| {
        let folder = folder(row, home)?;
        Some((row.sharing(), same_folder(&folder, &usual), folder))
    });
    let rows: Vec<_> = rows.collect();
    // The person's instructions stay there when they take the first login out of Vapor.
    let is_left = usual.is_dir() && !rows.iter().any(|(_, is_usual, _)| *is_usual);
    let left = is_left.then(|| (3, usual.clone()));
    let together = rows
        .into_iter()
        .filter_map(|(sharing, is_usual, folder)| match sharing {
            Sharing::Separate => None,
            _ if is_usual => Some((0, usual.clone())),
            Sharing::With(from) if Path::new(from).is_dir() => Some((1, from.into())),
            _ if made_by_vapor(&folder, home) => Some((4, folder)),
            _ => Some((2, folder)),
        });
    let first = together.chain(left).min_by_key(|(rank, _)| *rank);
    first.map(|(_, folder)| folder)
}

/// The folder with the files that this login uses or could use. Its own, when the others could
/// use those. `rows` are all logins on this computer.
pub fn giver(login: &AccountRecord, rows: &[AccountRecord], home: &Path) -> Option<PathBuf> {
    if let Sharing::With(from) = login.sharing() {
        return Some(from.into());
    }
    // What the person said about this login before doesn't matter for what it could do.
    let rows = rows.iter().cloned().map(|mut row| {
        if row.id == login.id {
            row.set_sharing(Sharing::Undecided);
        }
        row
    });
    source(&rows.collect::<Vec<_>>(), login.provider, home)
}

fn usual_folder(client: ProviderKind, home: &Path) -> Option<PathBuf> {
    match client {
        ProviderKind::Claude => Some(home.join(".claude")),
        ProviderKind::Codex => Some(home.join(".codex")),
        ProviderKind::Antigravity | ProviderKind::Grok => None,
    }
}

/// Whether the client uses this folder without being told so.
pub fn is_usual(client: ProviderKind, folder: &Path, home: &Path) -> bool {
    usual_folder(client, home).is_some_and(|usual| same_folder(folder, &usual))
}

/// Where the client of this login keeps its files.
pub fn folder(login: &AccountRecord, home: &Path) -> Option<PathBuf> {
    let usual = usual_folder(login.provider, home)?;
    let own = login.config_dir.as_deref().filter(|dir| !dir.is_empty());
    Some(own.map_or(usual, PathBuf::from))
}

/// How a login's folder is shown, such as `~/.claude`.
pub fn in_home(folder: &Path, home: &Path) -> String {
    match folder.strip_prefix(home) {
        Ok(folder) => format!("~/{}", folder.display()),
        Err(_) => folder.display().to_string(),
    }
}

/// Whether Vapor made this folder for a login that it added.
pub fn made_by_vapor(folder: &Path, home: &Path) -> bool {
    folder.starts_with(home.join(".config/vapor/profiles"))
}

/// Whether the login in `folder` uses the files of another one. The folder with its own things
/// is often empty, and then somebody can tidy it up.
pub fn is_shared(folder: &Path) -> bool {
    let is_noted = || Mark::read(folder).is_some_and(|mark| !mark.separate);
    is_folder(&folder.join(BEFORE)) || is_noted()
}

/// Whether [`share`] or [`undo`] has done everything, as `shares` says. After one that was
/// interrupted, the login has some of its files aside and others not, and either starts again.
pub fn is_done(client: ProviderKind, folder: &Path, from: &Path, shares: bool) -> bool {
    Login::new(client, folder, from).is_done(shares)
}

/// Whether the folder says that the person keeps its login separate. Vapor 0.7 forgets that in
/// its own list when it saves the login.
pub fn is_noted_separate(folder: &Path) -> bool {
    !is_shared(folder) && Mark::read(folder).is_some_and(|mark| mark.separate)
}

/// Writes that into the folder, or takes it away.
pub fn note_separate(folder: &Path, separate: bool) -> io::Result<()> {
    if separate == is_noted_separate(folder) || is_shared(folder) {
        return Ok(());
    }
    let mark = Mark {
        separate,
        ..Mark::default()
    };
    match separate {
        true => mark.write(folder),
        false => fs::remove_file(folder.join(MARK)),
    }
}

/// The folder with the files that gave way to shared ones while the login shared, if there are
/// any.
pub fn put_aside(folder: &Path) -> Option<PathBuf> {
    let aside = folder.join(WHILE);
    (!names(&aside).is_empty()).then_some(aside)
}

/// Makes the login in `folder` use the instructions and tools of the one in `from`. What Claude
/// Code learned in it is added there, and what else it has of its own goes aside first. After a
/// failure it has its own things back.
pub fn share(client: ProviderKind, folder: &Path, from: &Path) -> io::Result<()> {
    let mut login = Login::new(client, folder, from);
    if login.is_same() {
        return Ok(());
    }
    fs::read_dir(from)?;
    let _lock = login.lock()?;
    if is_shared(folder) && login.mark.from != from {
        // Links to the files of the login before this one would stay.
        login.leave()?;
        login = Login::new(client, folder, from);
    }
    if !is_shared(folder) {
        login.mark.theirs = login.links();
    }
    login.change(|login| {
        let made = make_folder(&folder.join(BEFORE));
        let brought = made.and_then(|()| notes::bring(folder, from));
        let linked = brought.and_then(|()| login.link_all(true));
        linked.inspect_err(|_| {
            let _ = login.give_back();
        })
    })
}

/// Links what the first login got since the last time. What the other login has of its own
/// stays, except for settings that a client wrote in place of the link: rules that the person
/// adds in the first login would not count there any more.
///
/// A session can ask for this long after the person separated the two logins, so nothing
/// happens to a folder that doesn't share. An interrupted change is for whoever began it.
pub fn refresh(client: ProviderKind, folder: &Path, from: &Path) -> io::Result<()> {
    let mut login = Login::new(client, folder, from);
    if login.is_same() || !from.is_dir() {
        return Ok(());
    }
    let _lock = login.lock()?;
    match login.is_done(true) {
        true => login.link_all(false),
        false => Ok(()),
    }
}

/// Takes the links away, and brings back what the login had before it shared.
pub fn undo(client: ProviderKind, folder: &Path, from: &Path) -> io::Result<()> {
    let mut login = Login::new(client, folder, from);
    if login.is_same() {
        return Ok(());
    }
    let _lock = login.lock()?;
    match is_shared(folder) {
        true => login.leave(),
        // Every link there is the person's.
        false => Ok(()),
    }
}

/// The file that the login in `folder` had at `place` before it shared. A relative link leads
/// nowhere from the folder where it waits, so this follows it from the login's own one.
pub(crate) fn before(folder: &Path, place: &Path) -> PathBuf {
    let kept = folder.join(BEFORE).join(place);
    let target = fs::read_link(&kept).ok();
    let target = target.and_then(|to| Some(folder.join(place).parent()?.join(to)));
    target.unwrap_or(kept)
}

/// Whether a login of Claude Code has to keep its own settings. `None` while somebody writes them
/// or has made a mistake in them.
pub fn keeps_settings(client: ProviderKind, folder: &Path, from: &Path) -> Option<bool> {
    let login = Login::new(client, folder, from);
    let place = Path::new("settings.json");
    let is_one = login.is_same() || client != ProviderKind::Claude;
    // An older session would put them where nobody looks for them later.
    let stands = login.mark.own.contains(place) && !login.leads_there(place);
    let usable = is_one || (!stands && login.usable(place).ok()?);
    Some(!usable)
}

/// What the login in `folder` has of its own. A login that shares can have something, too, when
/// a client or the person put a file in place of a link.
pub fn own(client: ProviderKind, folder: &Path, from: &Path) -> Own {
    Login::new(client, folder, from).more_in(folder)
}

/// What the first login has that the one in `folder` lacks or has differently.
pub fn lacks(client: ProviderKind, folder: &Path, from: &Path) -> Own {
    Login::new(client, folder, from).more_in(from)
}

/// What Vapor wrote down in the folder of a login that shares, before it changed anything there.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Mark {
    /// The folder whose files the login uses.
    from: PathBuf,
    /// A change began and didn't end yet. The daemon can end in the middle.
    changes: bool,
    /// Links that the person made before. They look like Vapor's own ones.
    theirs: BTreeSet<PathBuf>,
    /// Vapor 0.8.0 or 0.8.1 made the links and didn't note which ones were there before.
    unsure: bool,
    /// Settings that the login had before and uses, because the first login's are for one only.
    own: BTreeSet<PathBuf>,
    /// Whether it had conversations. Claude Code deletes them after a while.
    conversations: bool,
    /// The login doesn't share, because the person keeps it separate.
    separate: bool,
}

impl Mark {
    fn read(folder: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(folder.join(MARK)).ok()?).ok()
    }

    fn write(&self, folder: &Path) -> io::Result<()> {
        let text = serde_json::to_vec(self)?;
        crate::stage::stage_atomic_with(&folder.join(MARK), |file| file.write_all(&text))
    }
}

/// A login, and the folder whose instructions and tools it uses.
struct Login<'a> {
    client: ProviderKind,
    folder: &'a Path,
    from: &'a Path,
    mark: Mark,
}

impl<'a> Login<'a> {
    fn new(client: ProviderKind, folder: &'a Path, from: &'a Path) -> Self {
        let mut login = Self {
            client,
            folder,
            from,
            mark: Mark::default(),
        };
        login.mark = login.read_mark();
        login
    }

    /// What is written down about the login, or what holds for one that doesn't share.
    fn read_mark(&self) -> Mark {
        if !is_shared(self.folder) {
            return Mark {
                from: self.from.to_owned(),
                conversations: self.has_conversations(),
                ..Mark::default()
            };
        }
        Mark::read(self.folder).unwrap_or_else(|| {
            // Vapor 0.8.2 leaves a login the settings that keep its conversations for longer.
            let settings = Path::new("settings.json");
            let has_some = is_there(&self.folder.join(settings));
            let is_linked = self.is_ours(settings) || self.leads_there(settings);
            let is_kept = is_there(&self.folder.join(BEFORE).join(settings));
            let own = (has_some && !is_linked && !is_kept).then(|| settings.to_owned());
            Mark {
                from: self.linked_to(),
                unsure: true,
                // Nobody can read what is there after the power failed.
                changes: is_there(&self.folder.join(MARK)),
                own: own.into_iter().collect(),
                conversations: !has_some && self.has_conversations(),
                ..Mark::default()
            }
        })
    }

    fn has_conversations(&self) -> bool {
        !names(&self.folder.join("projects")).is_empty()
    }

    /// The folder to which Vapor's links lead, when nothing is written down. The person can have
    /// linked both logins to one file somewhere else.
    fn linked_to(&self) -> PathBuf {
        let links = self.places().into_iter().filter_map(|place| {
            let target = fs::read_link(self.folder.join(&place)).ok()?;
            let from = target.ancestors().nth(place.iter().count())?.to_owned();
            (target == from.join(&place)).then_some((place, from))
        });
        let ours = links.filter(|(place, from)| from == self.from || !self.leads_there(place));
        let folders: BTreeSet<_> = ours.map(|(_, from)| from).collect();
        match folders.first() {
            Some(from) if !folders.contains(self.from) => from.clone(),
            _ => self.from.to_owned(),
        }
    }

    fn is_done(&self, shares: bool) -> bool {
        is_shared(self.folder) == shares
            && !self.mark.changes
            && (!shares || self.mark.from == self.from)
    }

    fn known(&self) -> &'static Places {
        match self.client {
            ProviderKind::Claude => &CLAUDE,
            ProviderKind::Codex => &CODEX,
            ProviderKind::Antigravity | ProviderKind::Grok => &ISOLATED,
        }
    }

    /// Whether there is nothing to link.
    fn is_same(&self) -> bool {
        matches!(self.client, ProviderKind::Antigravity | ProviderKind::Grok)
            || same_folder(self.folder, self.from)
    }

    /// Two programs must not move the same files at once. The lock is on the login's folder, so
    /// it leaves no file there.
    fn lock(&mut self) -> io::Result<File> {
        let folder = File::open(self.folder)?;
        let until = Instant::now() + WAIT;
        loop {
            match folder.try_lock() {
                Ok(()) => {
                    // Whoever had it before can have changed this.
                    self.mark = self.read_mark();
                    return Ok(folder);
                }
                Err(TryLockError::Error(e)) => return Err(e),
                Err(TryLockError::WouldBlock) if Instant::now() >= until => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "another program is changing this login",
                    ));
                }
                // Each holder is done within a few milliseconds.
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Carries out all of [`share`] or [`undo`]. The daemon can end in the middle, and then the
    /// mark says so.
    fn change(&mut self, change: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        self.mark.changes = true;
        self.mark.write(self.folder)?;
        let changed = change(self);
        if self.links().is_empty() && !is_folder(&self.folder.join(BEFORE)) {
            // The login has all of its own things back.
            fs::remove_file(self.folder.join(MARK))?;
        } else if changed.is_ok() {
            self.mark.changes = false;
            self.mark.write(self.folder)?;
        }
        changed
    }

    /// Carries out all of [`undo`], also when the login uses other files than the ones asked for.
    fn leave(&self) -> io::Result<()> {
        let from = self.mark.from.clone();
        let mut login = Login {
            client: self.client,
            folder: self.folder,
            from: &from,
            mark: self.mark.clone(),
        };
        login.change(|login| login.give_back())
    }

    /// Everything in either folder that the logins can have in common, as paths below it.
    fn places(&self) -> BTreeSet<PathBuf> {
        let known = self.known();
        let known = known.always.iter().chain(known.others);
        let mut places: BTreeSet<PathBuf> = known.map(PathBuf::from).collect();
        for folder in [self.from, self.folder] {
            for skill in names(&folder.join(SKILLS)) {
                // Claude Code keeps the skills of the claude.ai account in `synced`. Codex has
                // its own in `.system`.
                let is_synced = self.client == ProviderKind::Claude && skill == "synced";
                if !is_synced && !skill.to_string_lossy().starts_with('.') {
                    places.insert(Path::new(SKILLS).join(skill));
                }
            }
        }
        if self.client == ProviderKind::Codex {
            places.extend(profiles(self.folder));
            places.extend(profiles(self.from));
            places.extend(self.named_in_settings());
        }
        places
    }

    /// The files and plugins that Codex looks for because its settings name them.
    fn named_in_settings(&self) -> Vec<PathBuf> {
        let mut places = Vec::new();
        for file in profiles(self.from).chain(["config.toml".into()]) {
            let text = fs::read_to_string(self.from.join(file)).unwrap_or_default();
            let Ok(settings) = Document::parse(text) else {
                continue;
            };
            let files = NAMED_FILES.iter().filter_map(|key| settings.get(key));
            places.extend(files.filter_map(|file| beside_settings(file.as_str()?)));
            let Some(plugins) = settings.get(PLUGINS).and_then(Item::as_table_like) else {
                continue;
            };
            for (plugin, _) in plugins.iter() {
                if let Some((name, marketplace)) = plugin.rsplit_once('@')
                    && !ACCOUNT_MARKETPLACES.contains(&marketplace)
                {
                    places.push(PathBuf::from_iter([PLUGINS, "cache", marketplace, name]));
                }
            }
        }
        places.retain(|place| is_inside(place));
        places
    }

    fn link_all(&mut self, everything: bool) -> io::Result<()> {
        let skills = Path::new(SKILLS);
        let is_link = self.folder.join(skills).is_symlink();
        if everything && is_link && !self.leads_there(skills) {
            self.put_aside(skills, BEFORE)?;
        }
        let mut result = Ok(());
        for place in self.places() {
            let linked = self.link(&place, everything);
            result = result.and(linked);
        }
        result
    }

    fn link(&mut self, place: &Path, everything: bool) -> io::Result<()> {
        let (here, there) = (self.folder.join(place), self.from.join(place));
        // Such a name can't be written down.
        if place.to_str().is_none() {
            return Ok(());
        }
        let mut above = place.ancestors().skip(1);
        // Behind a link the folder is somebody else's.
        if above.any(|above| self.folder.join(above).is_symlink() && above != Path::new("")) {
            return Ok(());
        }
        let usable = match self.usable(place) {
            Ok(usable) => usable,
            Err(_) if !everything => return Ok(()),
            Err(unread) => return Err(unread),
        };
        let ours = self.is_ours(place);
        let taken = !ours && is_there(&here);
        let plugin = place.starts_with(PLUGINS);
        let always = self
            .known()
            .always
            .iter()
            .any(|name| place == Path::new(name));
        if !usable {
            return self.use_own(place, ours, taken && everything);
        }
        if !always && !there.exists() {
            if ours {
                return fs::remove_file(&here);
            }
            if taken && everything && !plugin {
                return self.put_aside(place, BEFORE);
            }
            return Ok(());
        }
        if ours || (taken && plugin) || self.leads_there(place) {
            return Ok(());
        }
        let replaced = is_settings(place) && there.exists();
        if taken && !everything && !replaced && self.is_own(place) {
            // Half of one skill and half of another would be neither.
            if !place.starts_with(SKILLS) && is_folder(&here) {
                for name in names(&there) {
                    self.link(&place.join(name), false)?;
                }
            }
            return Ok(());
        }
        if taken {
            let kept = is_there(&self.folder.join(BEFORE).join(place));
            let was_own = self.mark.own.remove(place);
            let before = everything || (was_own && !kept);
            self.put_aside(place, if before { BEFORE } else { WHILE })?;
            if was_own {
                self.mark.write(self.folder)?;
            }
        }
        make_parent(&here)?;
        match private_file::link(&there, &here) {
            // The client made one just now. The next start sorts it out.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            linked => linked,
        }
    }

    /// Each login has its own settings at `place`, so the ones that this login had before count
    /// there. `stays` says that they are there, in the first pass.
    fn use_own(&mut self, place: &Path, ours: bool, stays: bool) -> io::Result<()> {
        let here = self.folder.join(place);
        let before = self.folder.join(BEFORE).join(place);
        let comes_back = is_there(&before) && (ours || !is_there(&here));
        if (stays || comes_back) && self.mark.own.insert(place.to_owned()) {
            self.mark.write(self.folder)?;
        }
        if ours {
            fs::remove_file(&here)?;
        }
        match comes_back {
            true => fs::rename(before, here),
            false => Ok(()),
        }
    }

    /// Whether both logins can have one thing at `place`. Settings of either that name an
    /// account, a key, or another service stay with their login. So do those of the first login
    /// that say where Codex keeps its record of conversations, or both logins would use that
    /// one, and those with which Claude Code would delete conversations earlier than before.
    /// The login's own hooks stay with its settings, because those name the scripts, and a
    /// client goes on without one that it can't find. An error when the settings can't be read,
    /// because somebody writes them right now or made a mistake in them.
    fn usable(&self, place: &Path) -> io::Result<bool> {
        let is_hook = place == Path::new("hooks") || place == Path::new("hooks.json");
        if is_hook && is_there(&self.its_own(place)) {
            return self.usable(Path::new(match self.client {
                ProviderKind::Claude => "settings.json",
                _ => "config.toml",
            }));
        }
        if !is_settings(place) {
            return Ok(true);
        }
        for folder in [self.from, self.folder] {
            let file = folder.join(place);
            let text = match fs::read_to_string(&file) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => None,
            };
            let names_account = text.and_then(|text| match self.client {
                _ if text.trim().is_empty() => Some(false),
                ProviderKind::Claude => claude_names_account(&text),
                // A start takes along what the login's own `config.toml` said about it.
                _ if folder == self.folder && place == Path::new("config.toml") => {
                    codex_names_account(&text)
                }
                _ => Some(codex_names_account(&text)? || record(&text).is_some()),
            });
            let Some(names_account) = names_account else {
                let say = format!("{} can't be read", file.display());
                return Err(io::Error::new(io::ErrorKind::InvalidData, say));
            };
            if names_account {
                return Ok(false);
            }
        }
        if self.client != ProviderKind::Claude {
            return Ok(true);
        }
        let first = fs::read_to_string(self.from.join(place));
        let first = first.map_or(USUAL_DAYS, |text| days(&text));
        Ok(self.own_days().is_none_or(|own| own <= first))
    }

    /// For how many days this login keeps conversations by itself, if it has any or its settings
    /// say so. They are gone for good when Claude Code deletes them.
    fn own_days(&self) -> Option<u64> {
        let own = fs::read_to_string(self.its_own(Path::new("settings.json")));
        let own = own.map(|text| days(&text));
        own.ok()
            .or_else(|| self.mark.conversations.then_some(USUAL_DAYS))
    }

    /// Where the login has what is its own at `place`: there, or aside while it shares.
    fn its_own(&self, place: &Path) -> PathBuf {
        let here = self.folder.join(place);
        match self.is_ours(place) || !is_there(&here) {
            true => before(self.folder, place),
            false => here,
        }
    }

    /// Whether `place` has a link that [`share`] made.
    fn is_ours(&self, place: &Path) -> bool {
        let link = fs::read_link(self.folder.join(place));
        link.is_ok_and(|target| target == self.from.join(place))
            && place.to_str().is_some()
            && !self.mark.theirs.contains(place)
    }

    /// Whether both logins have one thing at `place`, over whatever links the person made. A
    /// link in the first login can also lead to the other one, which then has the original.
    fn leads_there(&self, place: &Path) -> bool {
        let Ok(there) = self.from.join(place).canonicalize() else {
            return false;
        };
        let here = self.folder.join(place).canonicalize();
        here.is_ok_and(|here| here == there)
            || (self.folder.canonicalize()).is_ok_and(|folder| there.starts_with(folder))
    }

    /// What `one` of the two folders has that the other one lacks or has differently.
    fn more_in(&self, one: &Path) -> Own {
        if self.is_same() {
            return Own::default();
        }
        let other = if one == self.folder {
            self.from
        } else {
            self.folder
        };
        let this = Login::new(self.client, one, other);
        let that = Login::new(self.client, other, one);
        let mut own = Own {
            memory: notes::any(one, other),
            ..Own::default()
        };
        for place in self.places() {
            if place.starts_with(PLUGINS) || this.leads_there(&place) {
                continue;
            }
            if matches!(self.usable(&place), Ok(false)) {
                if this.is_own(&place) || that.is_own(&place) {
                    own.apart.push(place.display().to_string());
                }
                continue;
            }
            if !this.is_own(&place) {
                continue;
            }
            own.instructions |= match self.client {
                ProviderKind::Claude => {
                    place == Path::new("CLAUDE.md") || place.starts_with("rules")
                }
                _ => place == Path::new("AGENTS.md") || place == Path::new("AGENTS.override.md"),
            };
            own.names.push(place.display().to_string());
        }
        own
    }

    fn is_own(&self, place: &Path) -> bool {
        let here = self.folder.join(place);
        !is_covered(&here, &self.from.join(place), DEEPEST)
            && !(is_settings(place)
                && fs::read_to_string(&here).is_ok_and(|text| says_nothing(self.client, &text)))
    }

    /// Moves what is at `place` to the first free name, so that nothing is overwritten.
    fn put_aside(&self, place: &Path, aside: &str) -> io::Result<()> {
        let mut to = self.folder.join(aside).join(place);
        let mut number = 1;
        while is_there(&to) {
            number += 1;
            to = self.folder.join(format!("{aside}-{number}")).join(place);
        }
        make_parent(&to)?;
        fs::rename(self.folder.join(place), to)
    }

    fn give_back(&self) -> io::Result<()> {
        servers::forget_all(self.folder);
        for place in self.links() {
            match self.mark.unsure {
                true => self.put_aside(&place, WHILE)?,
                false => fs::remove_file(self.folder.join(place))?,
            }
        }
        self.bring_back(Path::new(""))?;
        // The Finder's file can keep the folder there, which says that the login shares.
        match is_folder(&self.folder.join(BEFORE)) {
            true => self.put_aside(Path::new(BEFORE), WHILE),
            false => Ok(()),
        }
    }

    /// Every place with a link that Vapor made.
    fn links(&self) -> BTreeSet<PathBuf> {
        let known = self.known();
        let known = known.always.iter().chain(known.others).chain(&[SKILLS]);
        let mut links = BTreeSet::new();
        for place in known {
            self.find_links(Path::new(place), &mut links);
        }
        if self.client == ProviderKind::Codex {
            self.find_links(Path::new(PLUGINS), &mut links);
            let named = profiles(self.folder).chain(self.named_in_settings());
            links.extend(named.filter(|place| self.is_ours(place)));
        }
        links
    }

    fn find_links(&self, place: &Path, links: &mut BTreeSet<PathBuf>) {
        let depth = place.iter().count();
        // Whether Vapor links this place itself, and whether it can link something below.
        let (itself, below) = match place.iter().next().and_then(OsStr::to_str) {
            Some(SKILLS) => (depth == 2, depth == 1),
            Some(PLUGINS) => (depth == 4, depth < 4),
            Some(top) => (true, self.known().others.contains(&top)),
            None => (false, false),
        };
        if itself && self.is_ours(place) {
            links.insert(place.to_owned());
        } else if below && is_folder(&self.folder.join(place)) {
            for name in names(&self.folder.join(place)) {
                self.find_links(&place.join(name), links);
            }
        }
    }

    fn bring_back(&self, place: &Path) -> io::Result<()> {
        let before = self.folder.join(BEFORE);
        for name in names(&before.join(place)) {
            let place = place.join(name);
            let (kept, here) = (before.join(&place), self.folder.join(&place));
            let is_skill = place.starts_with(SKILLS) && place != Path::new(SKILLS);
            if !is_skill && is_folder(&kept) && is_folder(&here) {
                self.bring_back(&place)?;
                continue;
            }
            if is_there(&here) {
                self.put_aside(&place, WHILE)?;
            }
            make_parent(&here)?;
            fs::rename(kept, here)?;
        }
        // This removes only an empty folder.
        let _ = fs::remove_dir(before.join(place));
        Ok(())
    }
}

/// Whether the clients also write this file themselves.
fn is_settings(place: &Path) -> bool {
    place == Path::new("settings.json") || place == Path::new("config.toml") || is_profile(place)
}

/// Whether this is one of Codex's `<name>.config.toml` files.
fn is_profile(place: &Path) -> bool {
    let name = place.to_str().filter(|name| !name.contains('/'));
    name.is_some_and(|name| name.ends_with(".config.toml"))
}

fn profiles(folder: &Path) -> impl Iterator<Item = PathBuf> {
    let names = names(folder).into_iter().map(PathBuf::from);
    names.filter(|name| is_profile(name))
}

/// The place of a file that Codex's settings name without a full path.
fn beside_settings(file: &str) -> Option<PathBuf> {
    let file = Path::new(file);
    let full = file.is_absolute() || file.starts_with("~");
    (!full).then(|| file.strip_prefix(".").unwrap_or(file).to_owned())
}

/// Whether a path that the client's settings name stays inside the login's folder.
fn is_inside(place: &Path) -> bool {
    let mut parts = place.components();
    place != Path::new("") && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Whether the name is taken, also by a link that leads nowhere.
fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Whether `path` is a folder itself, and no link to one.
fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|at| at.is_dir())
}

fn make_parent(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), make_folder)
}

fn make_folder(folder: &Path) -> io::Result<()> {
    match folder.exists() {
        true => Ok(()),
        false => private_file::create_dir(folder, true),
    }
}

fn names(folder: &Path) -> Vec<OsString> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let names = entries.map(|entry| entry.file_name());
    // The Finder leaves this one in each folder that somebody opens.
    names.filter(|name| name != ".DS_Store").collect()
}

/// Whether `here` holds nothing that `there` lacks.
fn is_covered(here: &Path, there: &Path, depth: usize) -> bool {
    let at = match here.metadata() {
        Ok(at) => at,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    if at.is_dir() {
        let names = names(here);
        return fs::read_dir(here).is_ok()
            && (names.is_empty() || depth > 0)
            && (names.iter())
                .all(|name| is_covered(&here.join(name), &there.join(name), depth - 1));
    }
    at.is_file()
        && at.len() <= LARGEST
        && fs::read(here).is_ok_and(|text| {
            text.trim_ascii().is_empty() || fs::read(there).is_ok_and(|other| other == text)
        })
}

/// Whether settings hold only what the client writes there by itself: the model, the look, and
/// which folders the person trusts.
fn says_nothing(client: ProviderKind, text: &str) -> bool {
    if client == ProviderKind::Claude {
        let settings = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text);
        return settings.is_ok_and(|settings| {
            settings.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "$schema" | "effortLevel" | "model" | "modelSettings" | "theme" | "tui"
                )
            })
        });
    }
    Document::parse(text).is_ok_and(|settings| {
        settings.iter().all(|(key, value)| match key {
            "model" | "model_reasoning_effort" | "notice" | "projects" | "tui" => true,
            "cli_auth_credentials_store" => value.as_str() == Some("file"),
            "hooks" => (value.as_table_like())
                .is_some_and(|hooks| hooks.iter().all(|(key, _)| key == "state")),
            _ => false,
        })
    })
}

/// After how many days Claude Code deletes a conversation with these settings.
fn days(settings: &str) -> u64 {
    let settings: serde_json::Value = serde_json::from_str(settings).unwrap_or_default();
    settings["cleanupPeriodDays"].as_u64().unwrap_or(USUAL_DAYS)
}

/// Whether Claude Code's settings say who signs in, who pays, or which service answers. `None`
/// when they can't be read.
fn claude_names_account(text: &str) -> Option<bool> {
    let settings: serde_json::Map<String, serde_json::Value> = serde_json::from_str(text).ok()?;
    Some(settings.iter().any(|(key, value)| match key.as_str() {
        "apiKeyHelper" | "forceLoginGatewayUrl" | "forceLoginMethod" | "forceLoginOrgUUID" => true,
        "env" => value.as_object().is_some_and(|variables| {
            (crate::judge::account_variables()).any(|name| variables.contains_key(name))
        }),
        _ => false,
    }))
}

/// The same for Codex, in what counts at its start: the settings themselves and the profile that
/// they choose.
fn codex_names_account(text: &str) -> Option<bool> {
    let settings = Document::parse(text).ok()?;
    let profile = settings.get("profile").and_then(Item::as_str);
    let profile = profile.and_then(|name| settings.get("profiles")?.get(name)?.as_table_like());
    let chosen = profile.into_iter().flat_map(|profile| profile.iter());
    Some(settings.iter().chain(chosen).any(|(key, value)| match key {
        "chatgpt_base_url"
        | "forced_chatgpt_workspace_id"
        | "forced_login_method"
        | "openai_base_url" => true,
        "cli_auth_credentials_store" => value.as_str() != Some("file"),
        "model_provider" => value.as_str() != Some("openai"),
        // Codex would look for the file beside the other login's folder.
        key if NAMED_FILES.contains(&key) => {
            (value.as_str().and_then(beside_settings)).is_some_and(|file| !is_inside(&file))
        }
        _ => false,
    }))
}

/// Where Codex keeps its record of conversations, if its settings name a place.
fn record(text: &str) -> Option<PathBuf> {
    let settings = Document::parse(text).ok()?;
    settings.get("sqlite_home")?.as_str().map(PathBuf::from)
}
