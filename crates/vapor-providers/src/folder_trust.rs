// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The repositories a folder belongs to, and what a person said about them to a client.
//!
//! In a subfolder and in a worktree, Claude Code and Codex ask about the whole repository and
//! save the answer for its root. For a worktree that is the main repository's root, which can
//! lie anywhere. Both clients read Git's own files to find it, and so does this module: it
//! starts no program, so it has nothing to wait for.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use toml_edit::{Document, Item};
use vapor_proto::ProviderKind;

/// Folders that a client asked about, and whether the person trusts each.
type Said = BTreeMap<String, bool>;

/// A client's record keeps every project's history too. More than this is not one.
const RECORD: u64 = 64 * 1024 * 1024;
/// Git keeps one path in each of the files read here.
const POINTER: u64 = 64 * 1024;

/// The roots a client may name for a session in `folder`, the nearest first: the folder with
/// a `.git` at or above it, and for a linked worktree the root of the main repository.
pub fn repository_roots(folder: &Path) -> Vec<PathBuf> {
    let Some(top) = repository_top(folder) else {
        return Vec::new();
    };
    std::iter::once(top.to_path_buf())
        .chain(worktree_common_dir(top).and_then(main_repository))
        .collect()
}

fn repository_top(folder: &Path) -> Option<&Path> {
    folder.ancestors().find(|dir| dir.join(".git").exists())
}

/// The main repository of a worker that Vapor started in a separate worktree.
/// A mission can start at the main checkout or at the root of another linked
/// worktree. A mission in a subfolder gives no permission for the whole project.
pub fn mission_worktree_repository(worker: &Path, mission: &Path) -> Option<PathBuf> {
    if !worker.is_absolute() || !mission.is_absolute() {
        return None;
    }
    let worker = worker.canonicalize().ok()?;
    let mission = mission.canonicalize().ok()?;
    let top = repository_top(&worker)?;
    if top == mission {
        return None;
    }
    let shared = worktree_common_dir(top)?;
    let main = main_repository(shared.clone())?;
    if main == mission || (top == worker && worktree_common_dir(&mission)? == shared) {
        return Some(main);
    }
    None
}

/// The folder that stands for a project in Claude Code: the main folder of its repository, so
/// that all worktrees have the same memory, servers, and answers. Without a repository it is the
/// folder itself.
pub(crate) fn project(cwd: &Path) -> Option<PathBuf> {
    let cwd = cwd.canonicalize().ok()?;
    let main = repository_roots(&cwd).pop();
    Some(main.unwrap_or(cwd))
}

/// Git must list the worktree and point back to it. A folder that only names
/// a repository cannot borrow the trust in it.
fn worktree_common_dir(top: &Path) -> Option<PathBuf> {
    let link = top.join(".git");
    let own = top.join(path_in(&link)?.strip_prefix("gitdir:")?.trim());
    // A submodule has no `commondir`. It is a repository of its own.
    let shared = own.join(path_in(&own.join("commondir"))?);
    let shared = shared.canonicalize().ok()?;
    let back = own.join(path_in(&own.join("gitdir"))?);
    let listed = own.canonicalize().ok()?.parent()? == shared.join("worktrees");
    // The folders count. A `.git` can be a link to the `.git` of a true worktree.
    if !listed || back.canonicalize().ok()? != top.canonicalize().ok()?.join(".git") {
        return None;
    }
    Some(shared)
}

fn main_repository(shared: PathBuf) -> Option<PathBuf> {
    if shared.file_name()? == ".git" {
        shared.parent().map(Path::to_path_buf)
    } else {
        // A bare repository has no folder around it. Claude Code names the repository.
        Some(shared)
    }
}

/// Normalizes trailing slashes and redundant `.` segments while preserving `/` and leaving
/// `..` untouched so symlinks are never resolved lexically.
fn normalize_folder(path: &str) -> String {
    Path::new(path)
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

/// Those of `roots` that the person trusts on one of these logins, as the client itself keeps
/// it. `None` if they said no on any of them, to one of `roots` or to the session's `own`
/// folder, or if nobody can tell. A login is given as its folder. Without one the client keeps
/// its record in `home`.
pub fn trusted(
    provider: ProviderKind,
    logins: &[Option<PathBuf>],
    home: Option<&Path>,
    own: &[String],
    roots: &[String],
) -> Option<Vec<String>> {
    let mut trusted = Vec::new();
    for login in logins {
        let said = match provider {
            ProviderKind::Claude => claude_said(login.as_deref(), home),
            ProviderKind::Codex => codex_said(login.as_deref(), home)?,
            ProviderKind::Antigravity | ProviderKind::Grok => Said::new(),
        };
        let mut places = own.iter().chain(roots);
        if places.any(|place| said.get(&normalize_folder(place)) == Some(&false)) {
            return None;
        }
        let trusts = |root: &&String| said.get(&normalize_folder(root)) == Some(&true);
        trusted.extend(roots.iter().filter(trusts).cloned());
    }
    Some(trusted)
}

/// Read each record once for the local prompt. A refusal on any Codex
/// login wins over every yes, including those from Claude Code. An unreadable
/// Codex record could contain a refusal and rules out automatic selection.
pub fn approved_roots(home: &Path, claude: &[PathBuf], codex: &[PathBuf]) -> Vec<String> {
    let mut answers = claude_said(None, Some(home));
    for login in claude.iter().filter(|login| login.is_absolute()) {
        answers.extend(claude_said(Some(login), Some(home)));
    }
    let codex = codex.iter().filter(|login| !login.as_os_str().is_empty());
    for login in std::iter::once(None).chain(codex.map(|p| Some(p.as_path()))) {
        if login.is_some_and(|p| !p.is_absolute()) {
            return Vec::new();
        }
        let Some(said) = codex_said(login, Some(home)) else {
            return Vec::new();
        };
        for (path, yes) in said {
            if !yes
                && Path::new(&path).is_absolute()
                && let Ok(actual) = Path::new(&path).canonicalize()
                && let Some(actual) = actual.to_str()
            {
                answers.insert(actual.into(), false);
            }
            *answers.entry(path).or_insert(true) &= yes;
        }
    }
    answers
        .into_iter()
        .filter_map(|(root, yes)| yes.then_some(root))
        .collect()
}

/// What the person said on the login in `folder` when Claude Code asked whether the project of
/// `cwd` may import files from another folder. `None` if it never asked there or if the record
/// cannot be read cleanly.
pub fn imports(folder: &Path, cwd: &Path) -> Option<bool> {
    imports_in_file_checked(&crate::claude_auth::settings_file(folder), cwd).flatten()
}

/// What the person said on any of these Claude Code logins when asked whether the project of
/// `cwd` may import files from another folder. Returns `None` if no login has a recorded answer,
/// if two logins disagree, or if any login's settings file cannot be read cleanly (fail closed).
pub fn imports_on_logins(
    logins: &[Option<PathBuf>],
    home: Option<&Path>,
    cwd: &Path,
) -> Option<bool> {
    let mut answer: Option<bool> = None;
    for login in logins {
        let file = match login.as_deref() {
            Some(folder) => crate::claude_auth::settings_file(folder),
            None => home?.join(".claude.json"),
        };
        // Any unreadable, non-regular, oversized, corrupt, or internally conflicting record
        // fails closed because it could hold an explicit refusal.
        let said = imports_in_file_checked(&file, cwd)?;
        let Some(said) = said else {
            continue;
        };
        match answer {
            None => answer = Some(said),
            Some(prev) if prev == said => {}
            Some(_) => return None,
        }
    }
    answer
}

/// Reads the external-imports answer for `cwd` from one Claude settings file.
/// Returns `Some(Some(bool))` when answered, `Some(None)` when absent/unasked, and `None` on
/// any read/parse/conflict error so callers can fail closed.
fn imports_in_file_checked(file: &Path, cwd: &Path) -> Option<Option<bool>> {
    #[derive(Default, serde::Deserialize)]
    struct Settings {
        #[serde(default)]
        projects: BTreeMap<String, serde_json::Value>,
    }
    let text = match text_of(file, RECORD) {
        Ok(text) => text,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Some(None);
        }
        Err(_) => return None,
    };
    let settings: Settings = serde_json::from_str(&text).ok()?;
    let Some(target) = project(cwd).and_then(|p| p.to_str().map(normalize_folder)) else {
        return Some(None);
    };
    let mut found: Option<bool> = None;
    for (root, said) in settings.projects {
        if normalize_folder(&root) != target {
            continue;
        }
        let is_set = |answer: &str| said[answer].as_bool() == Some(true);
        let allowed = is_set("hasClaudeMdExternalIncludesApproved");
        let asked = is_set("hasClaudeMdExternalIncludesWarningShown");
        let Some(val) = (allowed || asked).then_some(allowed) else {
            continue;
        };
        match found {
            None => found = Some(val),
            Some(prev) if prev == val => {}
            Some(_) => return None,
        }
    }
    Some(found)
}

/// Claude Code sets `projects[root].hasTrustDialogAccepted` in its settings file. It keeps no
/// no: `false` can also mean that nobody was asked.
fn claude_said(login: Option<&Path>, home: Option<&Path>) -> Said {
    let file = match login {
        Some(folder) => Some(crate::claude_auth::settings_file(folder)),
        None => home.map(|home| home.join(".claude.json")),
    };
    let projects = file.map(|file| claude_projects(&file)).unwrap_or_default();
    projects
        .into_iter()
        .filter(|(_, project)| project["hasTrustDialogAccepted"].as_bool() == Some(true))
        .map(|(root, _)| (normalize_folder(&root), true))
        .collect()
}

/// What Claude Code keeps about each project, by its root.
fn claude_projects(file: &Path) -> BTreeMap<String, serde_json::Value> {
    #[derive(Default, serde::Deserialize)]
    struct Settings {
        #[serde(default)]
        projects: BTreeMap<String, serde_json::Value>,
    }
    let text = text_of(file, RECORD).unwrap_or_default();
    let settings: Settings = serde_json::from_str(&text).unwrap_or_default();
    settings.projects
}

/// Codex keeps yes and no, and only where the person said it: another login asks again.
/// `None` if its settings can't be read, because they can hold a no.
fn codex_said(login: Option<&Path>, home: Option<&Path>) -> Option<Said> {
    let folder = match login {
        Some(folder) => folder.to_path_buf(),
        None => home?.join(".codex"),
    };
    let mut said = codex_settings(&folder.join("config.toml"))?;
    // A login that shares the settings of another one has its own ones put aside. Codex doesn't
    // read them there, but the no in them is the person's.
    let before = crate::sharing::before(&folder, Path::new("config.toml"));
    let before = codex_settings(&before)?;
    said.extend(before.into_iter().filter(|(_, trusted)| !trusted));
    Some(said)
}

/// Codex writes a table for each project: `[projects."/src/app"]`, and in it
/// `trust_level = "trusted"`. Every other level is a no.
fn codex_settings(file: &Path) -> Option<Said> {
    let text = match text_of(file, RECORD) {
        Ok(text) => text,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Some(Said::new());
        }
        Err(_) => return None,
    };
    let settings = Document::parse(text).ok()?;
    let projects = settings.get("projects").and_then(Item::as_table_like);
    let projects = projects.into_iter().flat_map(|projects| projects.iter());
    let mut said = Said::new();
    for (folder, project) in projects {
        let Some(level) = project
            .as_table_like()
            .and_then(|table| table.get("trust_level"))
        else {
            continue;
        };
        let key = normalize_folder(folder);
        let trusted = level.as_str() == Some("trusted");
        said.entry(key)
            .and_modify(|prev| *prev &= trusted)
            .or_insert(trusted);
    }
    Some(said)
}

/// The path a small file of Git's names in its first row.
fn path_in(file: &Path) -> Option<String> {
    let text = text_of(file, POINTER).ok()?;
    let row = text.lines().next()?.trim();
    (!row.is_empty()).then(|| row.to_owned())
}

/// A regular file's text, unless it has more than `most` bytes.
fn text_of(file: &Path, most: u64) -> io::Result<String> {
    use std::io::Read;
    let meta = std::fs::metadata(file)?;
    if !meta.is_file() || meta.len() > most {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    let opened = std::fs::File::open(file)?;
    opened.take(most).read_to_string(&mut text)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, slice::from_ref};

    /// A folder of the test's own, and its real path: a client prints that one.
    fn place(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix(&format!("vapor-trust-{name}-"))
            .tempdir()
            .unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    // [approvals.judge]
    #[test]
    fn the_catalog_requires_a_yes_and_respects_every_codex_refusal() {
        let (_tmp, home) = place("projects");
        let codex = home.join("codex");
        fs::create_dir(&codex).unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"projects":{"/src/site":{"hasTrustDialogAccepted":true}}}"#,
        )
        .unwrap();
        assert!(approved_roots(&home, &[], &["relative".into()]).is_empty());
        let list = || approved_roots(&home, &[], from_ref(&codex));
        assert_eq!(list(), ["/src/site"]);
        let config = codex.join("config.toml");
        fs::write(&config,"[projects.'/src/site/']\ntrust_level='untrusted'\n[projects.'/src/api']\ntrust_level='trusted'").unwrap();
        assert_eq!(list(), ["/src/api"]);
        fs::write(config, "[").unwrap();
        assert!(list().is_empty());
    }

    /// Links `tree` to the repository whose shared folder is `shared`, as `git worktree add`
    /// does.
    fn link(shared: &Path, tree: &Path) {
        let entry = shared.join("worktrees").join(tree.file_name().unwrap());
        fs::create_dir_all(&entry).unwrap();
        fs::create_dir_all(tree).unwrap();
        fs::write(entry.join("commondir"), "../..\n").unwrap();
        fs::write(
            entry.join("gitdir"),
            format!("{}\n", tree.join(".git").display()),
        )
        .unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", entry.display())).unwrap();
    }

    #[test]
    fn a_worktree_belongs_to_its_own_root_and_to_the_main_repositorys() {
        let (_dir, at) = place("worktree");
        let (repo, tree) = (at.join("repo"), at.join("tree"));
        fs::create_dir_all(repo.join("sub/folder")).unwrap();
        assert_eq!(repository_roots(&repo.join("sub")), Vec::<PathBuf>::new());
        fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(repository_roots(&repo), from_ref(&repo));
        assert_eq!(repository_roots(&repo.join("sub/folder")), from_ref(&repo));

        link(&repo.join(".git"), &tree);
        fs::create_dir_all(tree.join("sub")).unwrap();
        for inside in [tree.clone(), tree.join("sub")] {
            assert_eq!(repository_roots(&inside), [tree.clone(), repo.clone()]);
        }
        // A bare repository is its own root.
        let (bare, other) = (at.join("bare.git"), at.join("other"));
        link(&bare, &other);
        assert_eq!(repository_roots(&other), [other.clone(), bare]);
    }

    #[test]
    // [approvals.judge]
    fn mission_worktrees_must_share_the_git_directory_and_both_point_back() {
        let (_dir, at) = place("mission");
        let [repo, mission, worker, other] =
            ["repo", "mission", "worker", "other"].map(|p| at.join(p));
        let shared = repo.join(".git");
        link(&shared, &mission);
        link(&shared, &worker);
        let root = |folder: &Path| mission_worktree_repository(&worker, folder);
        assert_eq!(root(&mission).as_ref(), Some(&repo));
        assert_eq!(root(&repo).as_ref(), Some(&repo));
        assert_eq!(root(&worker), None);

        // A bare repository can have the same display path but a different Git directory.
        link(&repo, &other);
        assert_eq!(root(&other), None);
        fs::remove_file(shared.join("worktrees/mission/gitdir")).unwrap();
        assert_eq!(root(&mission), None);
        assert_eq!(mission_worktree_repository(&mission, &worker), None);
    }

    #[test]
    fn a_folder_that_only_names_a_repository_gets_nothing_from_it() {
        let (_dir, at) = place("borrowed");
        let (repo, tree) = (at.join("repo"), at.join("tree"));
        link(&repo.join(".git"), &tree);
        // Unpacked from an archive: its file names an entry that belongs to another worktree.
        let borrowed = at.join("borrowed");
        fs::create_dir_all(&borrowed).unwrap();
        let link = fs::read(tree.join(".git")).unwrap();
        fs::write(borrowed.join(".git"), link).unwrap();
        assert_eq!(repository_roots(&borrowed), from_ref(&borrowed));
        // An entry of its own that points at the repository.
        let entry = borrowed.join("entry");
        fs::create_dir_all(&entry).unwrap();
        fs::write(
            entry.join("commondir"),
            repo.join(".git").display().to_string(),
        )
        .unwrap();
        fs::write(
            entry.join("gitdir"),
            borrowed.join(".git").display().to_string(),
        )
        .unwrap();
        fs::write(borrowed.join(".git"), "gitdir: entry\n").unwrap();
        assert_eq!(repository_roots(&borrowed), from_ref(&borrowed));
        // A submodule, and a file that names nothing.
        let module = at.join("repo/.git/modules/one");
        fs::create_dir_all(&module).unwrap();
        for text in [
            format!("gitdir: {}\n", module.display()),
            String::new(),
            "gitdir:\n".into(),
        ] {
            fs::write(borrowed.join(".git"), text).unwrap();
            assert_eq!(repository_roots(&borrowed), from_ref(&borrowed));
        }
    }

    #[test]
    fn a_link_to_the_git_file_of_a_worktree_borrows_nothing() {
        let (_dir, at) = place("linked");
        let (repo, tree) = (at.join("repo"), at.join("tree"));
        link(&repo.join(".git"), &tree);
        let borrowed = at.join("borrowed");
        fs::create_dir_all(&borrowed).unwrap();
        std::os::unix::fs::symlink(tree.join(".git"), borrowed.join(".git")).unwrap();
        assert_eq!(repository_roots(&borrowed), from_ref(&borrowed));
        // The worktree itself, reached through a link to its folder, keeps its repository.
        let door = at.join("door");
        std::os::unix::fs::symlink(&tree, &door).unwrap();
        assert_eq!(repository_roots(&door), [door.clone(), repo]);
    }

    #[test]
    fn trust_is_read_from_the_record_of_each_client() {
        let (_dir, at) = place("record");
        let roots = ["/src/app".to_owned(), "/src/app/sub".into(), "/src".into()];
        fs::write(
            at.join(".claude.json"),
            r#"{"oauthAccount": {"emailAddress": "user@example.com"}, "projects": {
                "/src/app": {"history": [1], "hasTrustDialogAccepted": true},
                "/src/app/sub": {"hasTrustDialogAccepted": false},
                "/src": {"hasTrustDialogAccepted": "true"}, "/": 1}}"#,
        )
        .unwrap();
        fs::write(
            at.join("config.toml"),
            "[projects.\"/src/app\"]\ntrust_level = \"trusted\"\n\n\
             [projects.\"/src\"]\n[other]\ntrust_level = \"trusted\"\n",
        )
        .unwrap();
        let read = |provider, login: Option<&Path>, home| {
            trusted(provider, &[login.map(Path::to_owned)], home, &[], &roots)
        };
        let app = Some(vec!["/src/app".to_owned()]);
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            assert_eq!(read(provider, Some(&at), None), app, "{provider:?}");
        }
        assert_eq!(read(ProviderKind::Claude, None, Some(&at)), app);
        // No record, one that is damaged, and a client that has none.
        let nothing = Some(Vec::new());
        for (provider, folder) in [
            (ProviderKind::Claude, at.join("none")),
            (ProviderKind::Codex, at.join("none")),
            (ProviderKind::Antigravity, at.clone()),
        ] {
            assert_eq!(read(provider, Some(&folder), None), nothing, "{provider:?}");
        }
        fs::write(at.join(".claude.json"), "{\"projects\": {\"/src/app\": {").unwrap();
        assert_eq!(read(ProviderKind::Claude, Some(&at), None), nothing);
    }

    /// The login that a session moves to knows nothing of what the person said on another.
    // [approvals.judge]
    #[test]
    fn a_no_on_one_codex_login_counts_on_all() {
        let (_dir, at) = place("no");
        let (app, sub) = ("/src/app".to_owned(), "/src/app/sub".to_owned());
        let logins = [Some(at.join("own")), None, Some(at.join("missing"))];
        let (own, usual) = ("own/config.toml", ".codex/config.toml");
        let write = |file: &str, text: &str| {
            let file = at.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let level = |folder: &str, level: &str| {
            format!("[projects.\"{folder}\"]\ntrust_level = \"{level}\"\n")
        };
        let ask = || {
            let (codex, home) = (ProviderKind::Codex, Some(at.as_path()));
            trusted(codex, &logins, home, from_ref(&sub), from_ref(&app))
        };
        let yes = level(&app, "trusted");
        for no in [
            level(&app, "untrusted"),
            // Trailing slash or `/.` in Codex settings still matches, and `untrusted` wins
            // over `trusted` when both spellings appear in the same file.
            level(&format!("{app}/"), "untrusted"),
            format!(
                "{}\n{}",
                level(&app, "trusted"),
                level(&format!("{app}/"), "untrusted")
            ),
            format!(
                "{}\n{}",
                level(&format!("{app}/."), "untrusted"),
                level(&app, "trusted")
            ),
            // To the session's own folder.
            level(&sub, "untrusted"),
            level(&format!("{sub}/"), "untrusted"),
            // The other ways to write it.
            format!("projects.'{app}'.trust_level = 'untrusted'"),
            format!("[projects]\n\"{app}\" = {{ trust_level = \"untrusted\" }}"),
            // A level that Codex doesn't have today.
            level(&app, "later"),
            // Whoever can't read the settings can't say that there is no no.
            format!("[projects.\"{app}\"\n"),
        ] {
            for (one, other) in [(own, usual), (usual, own)] {
                write(one, &no);
                write(other, &yes);
                assert_eq!(ask(), None, "{one}: {no}");
            }
        }
        let trusts = Some(vec![app.clone()]);
        for other in [
            String::new(),
            level("/src", "untrusted"),
            level("/src/app/sub2", "untrusted"),
            format!("[other.\"{app}\"]\ntrust_level = \"untrusted\"\n"),
            format!(
                "notes = \"\"\"\n{}\"\"\"\n",
                level(&app, "untrusted").replace('"', "'")
            ),
        ] {
            write(own, &yes);
            write(usual, &other);
            assert_eq!(ask(), trusts, "{other}");
        }
        // The login shares another one's settings since. Codex no longer reads its own yes.
        write(own, "");
        write("own/before-sharing/config.toml", &yes);
        assert_eq!(ask(), Some(Vec::new()));
        write("own/before-sharing/config.toml", &level(&app, "untrusted"));
        assert_eq!(ask(), None);
        // A relative link leads nowhere from the folder where it waits.
        let aside = at.join("own/before-sharing/config.toml");
        fs::rename(&aside, at.join("own/mine.toml")).unwrap();
        vapor_os::private_file::link(Path::new("mine.toml"), &aside).unwrap();
        assert_eq!(ask(), None);
        // A folder in the place of the settings.
        fs::remove_dir_all(at.join("own")).unwrap();
        assert_eq!(ask(), Some(Vec::new()));
        fs::create_dir_all(at.join(own)).unwrap();
        assert_eq!(ask(), None);

        // Trailing slashes on query paths still match normalized `untrusted` keys.
        let _ = fs::remove_dir_all(at.join("own"));
        write(own, &level(&app, "untrusted"));
        write(usual, "");
        let slashed_app = format!("{app}/");
        let slashed_sub = format!("{sub}/");
        let logins = [Some(at.join("own")), None];
        assert_eq!(
            trusted(
                ProviderKind::Codex,
                &logins,
                Some(at.as_path()),
                from_ref(&slashed_sub),
                from_ref(&slashed_app),
            ),
            None
        );
    }

    /// Claude Code asks once on each login, and all worktrees of a repository have one answer.
    #[test]
    fn the_answer_about_imports_is_read_for_the_whole_project() {
        let (_dir, at) = place("imports");
        let (repo, tree, login) = (at.join("repo"), at.join("tree"), at.join("login"));
        link(&repo.join(".git"), &tree);
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::create_dir(&login).unwrap();
        let root = repo.to_str().unwrap();
        let (yes, shown) = (
            "hasClaudeMdExternalIncludesApproved",
            "hasClaudeMdExternalIncludesWarningShown",
        );
        for (said, answer) in [
            (serde_json::json!({yes: true, shown: true}), Some(true)),
            (serde_json::json!({yes: false, shown: true}), Some(false)),
            (serde_json::json!({yes: false, shown: false}), None),
            (serde_json::json!({}), None),
        ] {
            let record = serde_json::json!({"projects": {root: said}});
            fs::write(login.join(".claude.json"), record.to_string()).unwrap();
            for cwd in [repo.clone(), tree.join("sub")] {
                assert_eq!(imports(&login, &cwd), answer, "{record}");
            }
            assert_eq!(imports(&login, &at), None);
        }
        assert_eq!(imports(&at.join("none"), &repo), None);
    }

    #[test]
    fn imports_on_logins_reuses_consistent_answer_and_refuses_conflicts() {
        let (_dir, at) = place("imports-multi");
        let (repo, a, b) = (at.join("repo"), at.join("a"), at.join("b"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let root = repo.to_str().unwrap();
        let (yes, shown) = (
            "hasClaudeMdExternalIncludesApproved",
            "hasClaudeMdExternalIncludesWarningShown",
        );
        let logins = [Some(a.clone()), Some(b.clone()), None];
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), None);

        // One login approved external imports, others haven't been asked yet.
        let allow = serde_json::json!({"projects": {root: {yes: true, shown: true}}});
        fs::write(a.join(".claude.json"), allow.to_string()).unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), Some(true));

        // Another login agreeing keeps the answer.
        fs::write(at.join(".claude.json"), allow.to_string()).unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), Some(true));

        // A conflicting refusal on another login fails safe to None so the person decides.
        let deny = serde_json::json!({"projects": {root: {yes: false, shown: true}}});
        fs::write(b.join(".claude.json"), deny.to_string()).unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), None);

        // Unanimous refusal returns Some(false).
        fs::write(a.join(".claude.json"), deny.to_string()).unwrap();
        fs::write(at.join(".claude.json"), "{}").unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), Some(false));

        // Corrupt JSON in any login fails closed even if another login approved.
        fs::write(a.join(".claude.json"), allow.to_string()).unwrap();
        fs::write(b.join(".claude.json"), "{corrupt").unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), None);

        // A directory in place of `.claude.json` fails closed too.
        fs::remove_file(b.join(".claude.json")).unwrap();
        fs::create_dir(b.join(".claude.json")).unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), None);
        fs::remove_dir(b.join(".claude.json")).unwrap();

        // Trailing-slash keys are normalized so a refusal on `/repo/` conflicts with `/repo`.
        let slashed_root = format!("{root}/");
        let slashed_deny =
            serde_json::json!({"projects": {slashed_root: {yes: false, shown: true}}});
        fs::write(b.join(".claude.json"), slashed_deny.to_string()).unwrap();
        assert_eq!(imports_on_logins(&logins, Some(&at), &repo), None);

        // Conflicting normalized spellings inside a single settings file fail closed.
        let both = serde_json::json!({
            "projects": {
                root: {yes: true, shown: true},
                format!("{root}/"): {yes: false, shown: true},
            }
        });
        fs::write(a.join(".claude.json"), both.to_string()).unwrap();
        assert_eq!(imports(&a, &repo), None);
    }
}
