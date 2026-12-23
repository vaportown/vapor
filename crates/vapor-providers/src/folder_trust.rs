// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The repositories a folder belongs to, and what a person said about them to a client.
//!
//! In a subfolder and in a worktree, Claude Code and Codex ask about the whole repository and
//! save the answer for its root. For a worktree that is the main repository's root, which can
//! lie anywhere. Both clients read Git's own files to find it, and so does this module: it
//! starts no program, so it has nothing to wait for.

use serde_json::Value;
use std::path::{Path, PathBuf};
use vapor_proto::ProviderKind;

/// A client's record keeps every project's history too. More than this is not one.
const RECORD: u64 = 64 * 1024 * 1024;
/// Git keeps one path in each of the files read here.
const POINTER: u64 = 64 * 1024;

/// The roots a client may name for a session in `folder`, the nearest first: the folder with
/// a `.git` at or above it, and for a linked worktree the root of the main repository.
pub fn repository_roots(folder: &Path) -> Vec<PathBuf> {
    let Some(top) = folder.ancestors().find(|dir| dir.join(".git").exists()) else {
        return Vec::new();
    };
    std::iter::once(top.to_path_buf())
        .chain(main_repository(top))
        .collect()
}

/// The folder that stands for a project in Claude Code: the main folder of its repository, so
/// that all worktrees have the same memory, servers, and answers. Without a repository it is the
/// folder itself.
pub(crate) fn project(cwd: &Path) -> Option<PathBuf> {
    let cwd = cwd.canonicalize().ok()?;
    let main = repository_roots(&cwd).pop();
    Some(main.unwrap_or(cwd))
}

/// The root of the repository that the linked worktree `top` belongs to. The two name each
/// other: a folder that only names a repository would borrow the trust in it.
fn main_repository(top: &Path) -> Option<PathBuf> {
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
    if shared.file_name()? == ".git" {
        shared.parent().map(Path::to_path_buf)
    } else {
        // A bare repository has no folder around it. Claude Code names the repository.
        Some(shared)
    }
}

/// Those of `roots` that the person trusts, as one login's client keeps it. `folder` is the
/// login's own. Without one the client keeps its record in `home`.
pub fn trusted(
    provider: ProviderKind,
    folder: Option<&Path>,
    home: Option<&Path>,
    roots: &[String],
) -> Vec<String> {
    let record = match (provider, folder) {
        (ProviderKind::Claude, Some(folder)) => Some(crate::claude_auth::settings_file(folder)),
        (ProviderKind::Claude, None) => home.map(|home| home.join(".claude.json")),
        (ProviderKind::Codex, Some(folder)) => Some(folder.join("config.toml")),
        (ProviderKind::Codex, None) => home.map(|home| home.join(".codex/config.toml")),
        (ProviderKind::Antigravity, _) => None,
    };
    let Some(text) = record.and_then(|record| text_of(&record, RECORD)) else {
        return Vec::new();
    };
    let trusts = if provider == ProviderKind::Claude {
        claude_trusts
    } else {
        codex_trusts
    };
    roots
        .iter()
        .filter(|root| trusts(&text, root))
        .cloned()
        .collect()
}

/// What the person said on the login in `folder` when Claude Code asked whether the project of
/// `cwd` may import files from another folder. `None` if it never asked there.
pub fn imports(folder: &Path, cwd: &Path) -> Option<bool> {
    let settings = text_of(&crate::claude_auth::settings_file(folder), RECORD)?;
    let project = claude_project(&settings, project(cwd)?.to_str()?)?;
    let allowed = is_set(&project, "hasClaudeMdExternalIncludesApproved");
    let asked = is_set(&project, "hasClaudeMdExternalIncludesWarningShown");
    (allowed || asked).then_some(allowed)
}

fn claude_trusts(settings: &str, root: &str) -> bool {
    claude_project(settings, root).is_some_and(|project| is_set(&project, "hasTrustDialogAccepted"))
}

/// Claude Code keeps its answers about a project as `projects[root]` in its settings file.
fn claude_project(settings: &str, root: &str) -> Option<Value> {
    #[derive(serde::Deserialize)]
    struct Settings {
        #[serde(default)]
        projects: serde_json::Map<String, Value>,
    }
    let settings: Settings = serde_json::from_str(settings).ok()?;
    settings.projects.get(root).cloned()
}

fn is_set(project: &Value, answer: &str) -> bool {
    project.get(answer).and_then(Value::as_bool) == Some(true)
}

/// Codex writes a table for each project: `[projects."/src/app"]`, and in it
/// `trust_level = "trusted"`.
fn codex_trusts(config: &str, root: &str) -> bool {
    // A name with one of these is written in another way. It counts as unknown.
    if root.contains(['"', '\\']) || root.chars().any(char::is_control) {
        return false;
    }
    let table = format!("[projects.\"{root}\"]");
    let mut rows = config.lines().map(str::trim);
    rows.any(|row| row == table)
        && rows.take_while(|row| !row.starts_with('[')).any(|row| {
            row.split_once('=').is_some_and(|(key, value)| {
                key.trim() == "trust_level" && value.trim() == "\"trusted\""
            })
        })
}

/// The path a small file of Git's names in its first row.
fn path_in(file: &Path) -> Option<String> {
    let text = text_of(file, POINTER)?;
    let row = text.lines().next()?.trim();
    (!row.is_empty()).then(|| row.to_owned())
}

/// A regular file's text, unless it has more than `most` bytes.
fn text_of(file: &Path, most: u64) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > most {
        return None;
    }
    let mut text = String::new();
    let opened = std::fs::File::open(file).ok()?;
    opened.take(most).read_to_string(&mut text).ok()?;
    Some(text)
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

    /// Links `tree` to the repository whose shared folder is `shared`, as `git worktree add`
    /// does.
    fn link(shared: &Path, tree: &Path) {
        let entry = shared.join("worktrees/tree");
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
            "[projects.\"/src/app/sub\"]\ntrust_level = \"untrusted\"\n\n\
             [projects.\"/src/app\"]\ntrust_level = \"trusted\"\n\n\
             [projects.\"/src\"]\n[other]\ntrust_level = \"trusted\"\n",
        )
        .unwrap();
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let read = trusted(provider, Some(&at), None, &roots);
            assert_eq!(read, ["/src/app"], "{provider:?}");
        }
        assert_eq!(
            trusted(ProviderKind::Claude, None, Some(&at), &roots),
            ["/src/app"]
        );
        // No record, one that is damaged, and a client that has none.
        for (provider, folder) in [
            (ProviderKind::Claude, at.join("none")),
            (ProviderKind::Codex, at.join("none")),
            (ProviderKind::Antigravity, at.clone()),
        ] {
            let read = trusted(provider, Some(&folder), None, &roots);
            assert_eq!(read, Vec::<String>::new(), "{provider:?}");
        }
        fs::write(at.join(".claude.json"), "{\"projects\": {\"/src/app\": {").unwrap();
        let read = trusted(ProviderKind::Claude, Some(&at), None, &roots);
        assert_eq!(read, Vec::<String>::new());
        assert!(!codex_trusts(
            "[projects.\"/a\\\"b\"]\ntrust_level = \"trusted\"",
            "/a\\\"b"
        ));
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
}
