// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Look at every local owner, including a conversation whose pane closed during CI.
//! A sweep can omit old sessions or stop at a worktree limit, so its findings alone
//! cannot establish that a checkout is idle.

use crate::state::DaemonState;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use vapor_os::{paths::dot_git, private_file};
use vapor_proto::{TaskState, home::Role, missions};

const UNKNOWN: &str = "Vapor couldn’t verify all local work.";
const UNASSIGNED: &str = "A watched pull request has no local session. Run `vapor land --list`.";
const GIT: &str = "Vapor couldn’t identify a Git checkout.";
const SESSION: &str = "A session or a pending request uses this project.";
const MISSION: &str = "A mission uses this project.";
const WORK: &str = "This project has unfinished work.";
const COPIES: &str = "Vapor keeps this worktree for a mission.";

fn directory(path: &Path) -> Result<PathBuf, &'static str> {
    if !path.is_absolute() {
        return Err(UNKNOWN);
    }
    let path = path.canonicalize().map_err(|_| UNKNOWN)?;
    path.is_dir().then_some(path).ok_or(UNKNOWN)
}

// A Git pointer is untrusted. Refuse links, special files, and ambiguous lines.
// Bound the read even if the file grows between inspection and open.
const LIMIT: u64 = 4096;

fn target<'a>(text: &'a str, prefix: &str) -> Result<&'a str, &'static str> {
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let path = line.strip_prefix(prefix).ok_or(GIT)?;
    if text.len() as u64 > LIMIT || path.is_empty() || path.chars().any(char::is_control) {
        return Err(GIT);
    }
    Ok(path)
}

fn pointer(file: &Path, prefix: &str) -> Result<PathBuf, &'static str> {
    let mut text = String::new();
    private_file::open_regular(file)
        .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut text))
        .map_err(|_| GIT)?;
    directory(&file.parent().ok_or(GIT)?.join(target(&text, prefix)?)).map_err(|_| GIT)
}

/// The common directory joins a repository's main and linked worktrees. A
/// missing pointer in a worker's Git directory cannot make it independent.
pub(super) fn repository(folder: &Path) -> Result<Option<PathBuf>, &'static str> {
    dot_git(folder)
        .map_err(|_| GIT)?
        .map(shared_directory)
        .transpose()
}

fn shared_directory(dot: PathBuf) -> Result<PathBuf, &'static str> {
    let own = match dot.symlink_metadata().map_err(|_| GIT)? {
        m if m.is_dir() => dot,
        m if m.is_file() => pointer(&dot, "gitdir: ")?,
        _ => return Err(GIT),
    };
    let shared = own.join("commondir");
    match shared.symlink_metadata() {
        Ok(m) if m.is_file() => pointer(&shared, ""),
        Err(e)
            if e.kind() == ErrorKind::NotFound
                && (own.ends_with(".git")
                    || !own.parent().is_some_and(|p| p.ends_with("worktrees"))) =>
        {
            Ok(own)
        }
        _ => Err(GIT),
    }
}

fn same(a: &Path, b: &Path) -> Result<bool, &'static str> {
    let id = |path: &Path| {
        private_file::directory_identity(&path.symlink_metadata().map_err(|_| GIT)?).ok_or(GIT)
    };
    Ok(a == b || id(a)? == id(b)?)
}

fn in_use(root: &Path, common: &Path, folder: &str) -> Result<bool, &'static str> {
    let folder = directory(Path::new(folder))?;
    if root.starts_with(&folder) || folder.starts_with(root) {
        return Ok(true);
    }
    // A submodule can sit inside a linked checkout. Check the enclosing
    // worktree as well, including aliases such as a Linux bind mount.
    let mut at = folder;
    while let Some(dot) = dot_git(&at).map_err(|_| GIT)? {
        let parent = dot.parent().and_then(Path::parent).map(Path::to_owned);
        if same(&shared_directory(dot)?, common)? {
            return Ok(true);
        }
        let Some(next) = parent else { break };
        at = next;
    }
    Ok(false)
}

pub(super) fn idle(state: &DaemonState, root: &Path, common: &Path) -> Result<(), &'static str> {
    let home = directory(&state.effective_home_dir())?;
    let copies = home.join(".local/state/vapor/worktrees");
    if root.starts_with(&copies)
        || match copies.canonicalize() {
            Ok(at) => root.starts_with(at),
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(_) => return Err(UNKNOWN),
        }
    {
        return Err(COPIES);
    }

    let db = state.vapor_store().map_err(|_| UNKNOWN)?;
    for work in db.work_list(None).map_err(|_| UNKNOWN)? {
        let busy = if let Some(git) = work.project.strip_prefix("git:") {
            same(&directory(Path::new(git))?, common)?
        } else if let Some(dir) = work.project.strip_prefix("dir:") {
            in_use(root, common, dir)?
        } else {
            return Err(UNKNOWN);
        };
        if busy {
            return Err(WORK);
        }
    }

    // A scheduled worker can sit idle in the home directory until the next
    // run. Only the built-in check, with its original brief, can do that
    // without reserving every project below it.
    let key = crate::home::missions::shepherd_key(home.to_str().ok_or(UNKNOWN)?);
    let health = db.mission_started_by(&key).map_err(|_| UNKNOWN)?;
    let mut problems = BTreeMap::new();
    let managed = db
        .managed_with_problems(&mut problems)
        .map_err(|_| UNKNOWN)?;
    if !problems.is_empty() {
        return Err(UNKNOWN);
    }
    let mut health_id = None;
    for row in managed {
        let mission = row.mission;
        if health.as_ref().is_some_and(|h| h.id == mission.id)
            && built_in_health_check(&mission.brief)
            && Path::new(&mission.folder) == home
            && root != home
        {
            health_id = Some(mission.id);
            continue;
        }
        if in_use(root, common, &mission.folder)? {
            return Err(MISSION);
        }
    }

    for folder in session_folders(state, &db, &home, health_id.as_deref())? {
        if in_use(root, common, &folder)? {
            return Err(SESSION);
        }
    }
    Ok(())
}

// Updating the default must not make a saved, unedited home check reserve
// every project on the machine. Match all bytes, including whitespace.
fn built_in_health_check(brief: &str) -> bool {
    use sha2::{Digest, Sha256};
    // crates/vapor-proto/src/shepherd.txt before the GitHub inventory.
    const LOCAL_ONLY: &str = "1e3be5abaa36a545b9f62f2f8d5a5b244636d01395278ccdc1f063cd9ce9fde8";
    // The default with the GitHub inventory, before stalled_handoff.
    const BEFORE_HANDOFF: &str = "127dfa34ba2bb2c4ad4727e5082ccb5feb2f534b616af4a86d6da74b06aa4f5e";
    brief == missions::SHEPHERD_BRIEF
        || [LOCAL_ONLY, BEFORE_HANDOFF].contains(&format!("{:x}", Sha256::digest(brief)).as_str())
}

fn session_folders(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
    home: &Path,
    health_id: Option<&str>,
) -> Result<BTreeSet<String>, &'static str> {
    // next_poll is present for every running landing, including those that
    // won't poll again for hours. No upper bound on age or historical rows.
    const MAX_WATCHES: usize = 1024;
    let landings = db
        .landing_due(&state.host_id().0, i64::MAX as u64, MAX_WATCHES + 1)
        .map_err(|_| UNKNOWN)?;
    if landings.len() > MAX_WATCHES {
        return Err(UNKNOWN);
    }
    if landings.iter().any(|l| l.sessions.is_empty()) {
        return Err(UNASSIGNED);
    }
    let mut pending = landings
        .into_iter()
        .flat_map(|l| l.sessions)
        .map(|s| s.session)
        .collect::<HashSet<_>>();
    let mut needs = db
        .sessions_with_open_notifications()
        .map_err(|_| UNKNOWN)?
        .into_iter()
        .collect::<HashSet<_>>();
    let wrappers = state.wrappers().live_ids().ok_or(UNKNOWN)?;
    let mut missing = wrappers.clone();

    // Hold the task table only while copying the paths, never for filesystem I/O.
    let folders = state
        .with_tasks(|tasks| {
            let mut folders = BTreeSet::new();
            for task in tasks
                .records()
                .filter(|t| crate::home::sessions::is_here(state, t))
            {
                let watching = pending.remove(&task.id);
                let mut requested = needs.remove(&task.id);
                let running = task.session_id.as_ref().is_some_and(|id| {
                    requested |= needs.remove(&id.0);
                    missing.remove(&id.0);
                    wrappers.contains(&id.0)
                });
                if !watching
                    && !requested
                    && task.state == TaskState::Idle
                    && task.attention.is_none()
                    && Path::new(&task.cwd) == home
                    && missions::mission_folder(task).is_none()
                    && matches!(missions::mission_of(task), Some((id, Role::Worker)) if Some(id) == health_id)
                {
                    continue;
                }
                if watching
                    || requested
                    || running
                    || !matches!(task.state, TaskState::Exited | TaskState::Failed)
                {
                    folders.insert(task.cwd.clone());
                    if let Some(folder) = missions::mission_folder(task) {
                        folders.insert(folder.to_owned());
                    }
                }
            }
            folders
        })
        .ok_or(UNKNOWN)?;
    if !pending.is_empty() {
        return Err(UNASSIGNED);
    }
    if !missing.is_empty() || !needs.is_empty() {
        return Err(UNKNOWN);
    }
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::sessions::tests::task;
    use std::fs;
    use vapor_proto::{HostId, SessionId, home::MissionAct, work::Subject};
    use vapor_store::{landings::NewLanding, missions::NewMission};

    struct Fixture {
        state: DaemonState,
        root: PathBuf,
        common: PathBuf,
        home: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap().join("main");
            let common = root.join(".git");
            fs::create_dir_all(&common).unwrap();
            let state = DaemonState::new(Default::default(), None, None)
                .with_home_dir(home.path().to_owned());
            Self {
                state,
                root,
                common,
                home,
            }
        }

        fn idle(&self) -> Result<(), &'static str> {
            idle(&self.state, &self.root, &self.common)
        }

        fn linked(&self) -> PathBuf {
            let peer = self.home.path().join("peer");
            let private = self.common.join("worktrees/peer");
            fs::create_dir_all(&private).unwrap();
            fs::create_dir_all(peer.join("src")).unwrap();
            fs::write(peer.join(".git"), "gitdir: ../main/.git/worktrees/peer\n").unwrap();
            fs::write(private.join("commondir"), "../..\n").unwrap();
            peer
        }
    }

    // [shepherd.disk] A checkout with no open files can have work in a
    // sibling worktree. Polling the forge continues after its pane closes.
    #[test]
    fn a_session_and_its_landing_protect_every_checkout() {
        let f = Fixture::new();
        assert_eq!(f.idle(), Ok(()));
        let mut owner = task("owner");
        owner.cwd = f.linked().join("src").display().to_string();
        owner.host_id = Some(f.state.host_id().clone());
        for status in [
            TaskState::Launching,
            TaskState::Working,
            TaskState::Idle,
            TaskState::Waiting,
        ] {
            owner.state = status;
            f.state.hold_tasks().upsert(owner.clone());
            assert_eq!(f.idle(), Err(SESSION));
        }
        fs::create_dir(Path::new(&owner.cwd).join(".git")).unwrap();
        assert_eq!(f.idle(), Err(SESSION));
        owner.state = TaskState::Exited;
        f.state.hold_tasks().upsert(owner);
        assert_eq!(f.idle(), Ok(()));
        let db = f.state.vapor_store().unwrap();
        db.landing_register(
            &NewLanding {
                id: "ci",
                host: &f.state.host_id().0,
                repo: "owner/app",
                pr: 7,
                url: "https://github.com/owner/app/pull/7",
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: "{}",
                session: Some(("owner", None)),
            },
            1,
        )
        .unwrap();
        db.landing_retry("ci", i64::MAX as u64).unwrap();
        assert_eq!(f.idle(), Err(SESSION));
        f.state.hold_tasks().refresh_synced("owner", None);
        assert_eq!(f.idle(), Err(UNASSIGNED));
        db.landing_remove("ci").unwrap();
        assert_eq!(f.idle(), Ok(()));
    }

    #[test]
    fn a_saved_shepherd_brief_from_before_the_handoff_check_is_still_built_in() {
        let previous = missions::SHEPHERD_BRIEF
            .split_inclusive("\n\n")
            .filter(|p| !p.starts_with("For `stalled_handoff`"))
            .collect::<String>();
        assert_ne!(previous, missions::SHEPHERD_BRIEF);
        assert!(built_in_health_check(&previous));
        assert!(!built_in_health_check(&format!("{previous} ")));
    }

    #[test]
    fn health_at_home_leaves_projects_free_until_a_mission_uses_one() {
        let f = Fixture::new();
        let home = f.home.path().canonicalize().unwrap();
        let home = home.to_str().unwrap();
        let db = f.state.vapor_store().unwrap();
        let host = &f.state.host_id().0;
        let (health, _) = db
            .enable_default_shepherd(
                host,
                &crate::home::missions::shepherd_key(home),
                home,
                missions::SHEPHERD_BRIEF,
                missions::Shepherd::default(),
                1,
            )
            .unwrap();
        assert_eq!(f.idle(), Ok(()));
        let mut worker = task("health");
        worker.cwd = home.to_owned();
        worker.facets.insert(
            missions::FACET.into(),
            missions::facet(&health.id, Role::Worker),
        );
        f.state.hold_tasks().upsert(worker.clone());
        assert_eq!(f.idle(), Err(SESSION));
        worker.state = TaskState::Idle;
        f.state.hold_tasks().upsert(worker);
        assert_eq!(f.idle(), Ok(()));
        let (m, _) = db
            .create_mission(
                &NewMission {
                    key: "build".into(),
                    title: "Test the build".into(),
                    brief: "Build the app.".into(),
                    folder: f.linked().display().to_string(),
                    by: missions::Author::Person,
                    auto_stop: None,
                },
                2,
            )
            .unwrap();
        assert_eq!(f.idle(), Err(MISSION));
        db.set_mission(host, &m.id, MissionAct::Pause, 3).unwrap();
        assert_eq!(f.idle(), Err(MISSION));
        let elsewhere = Path::new(home).join("other");
        let common = elsewhere.join(".git");
        fs::create_dir_all(&common).unwrap();
        assert_eq!(idle(&f.state, &elsewhere, &common), Ok(()));
        let edit = missions::Edit {
            brief: Some("Check every project here.".into()),
            ..Default::default()
        };
        db.edit_mission(&health.id, &edit, missions::Author::Person, None, 4)
            .unwrap();
        assert_eq!(idle(&f.state, &elsewhere, &common), Err(MISSION));
    }

    #[test]
    fn a_saved_copy_and_open_work_are_protected_without_a_live_session() {
        let f = Fixture::new();
        let copy = f
            .home
            .path()
            .join(".local/state/vapor/worktrees/m-1/app-w1");
        fs::create_dir_all(&copy).unwrap();
        assert_eq!(
            idle(&f.state, &copy.canonicalize().unwrap(), &f.common),
            Err(COPIES)
        );
        let project = vapor_field::project(f.linked().to_str().unwrap()).unwrap();
        f.state
            .vapor_store()
            .unwrap()
            .work_start(
                &Subject::Session("owner".into()),
                &project,
                "build",
                "Test the build",
                "Check the result",
                1,
                f.root.to_str().unwrap(),
            )
            .unwrap();
        assert_eq!(f.idle(), Err(WORK));
    }

    #[tokio::test]
    async fn a_live_wrapper_without_a_folder_stops_reclaim() {
        let f = Fixture::new();
        let wrapper = SessionId("wrapper".into());
        f.state
            .register_wrapper(&wrapper, Some(f.state.host_id()), std::process::id())
            .await
            .unwrap();
        assert_eq!(f.idle(), Err(UNKNOWN));
        let mut owner = task("past");
        owner.session_id = Some(wrapper);
        owner.cwd = f.root.display().to_string();
        owner.state = TaskState::Exited;
        f.state.hold_tasks().upsert(owner);
        assert_eq!(f.idle(), Err(SESSION));
    }

    #[test]
    fn a_remote_task_does_not_hide_a_local_task_or_an_unreadable_folder() {
        let f = Fixture::new();
        let mut remote = task("remote");
        remote.host_id = Some(HostId("elsewhere".into()));
        remote.cwd = f.root.display().to_string();
        f.state.hold_tasks().upsert(remote);
        let mut local = task("local");
        let other = f.home.path().join("main-old");
        fs::create_dir_all(other.join(".git")).unwrap();
        local.cwd = other.display().to_string();
        f.state.hold_tasks().upsert(local.clone());
        assert_eq!(f.idle(), Ok(()));
        local.cwd = f.home.path().display().to_string();
        f.state.hold_tasks().upsert(local.clone());
        assert_eq!(f.idle(), Err(SESSION));
        local.cwd.clear();
        f.state.hold_tasks().upsert(local);
        assert_eq!(f.idle(), Err(UNKNOWN));
    }

    proptest::proptest! {
        #[test]
        fn a_git_pointer_preserves_the_whole_path(name in "[a-zA-Z0-9 ㊣/._-]{1,70}") {
            for end in ["", "\n", "\r\n"] {
                let file = format!("gitdir: {name}{end}");
                proptest::prop_assert_eq!(target(&file, "gitdir: "), Ok(name.as_str()));
                let extra = format!("{file}\nother");
                proptest::prop_assert_eq!(target(&extra, "gitdir: "), Err(GIT));
            }
        }
    }

    #[test]
    fn a_missing_oversized_or_linked_pointer_cannot_establish_independence() {
        let f = Fixture::new();
        let peer = f.linked();
        let pointer = f.common.join("worktrees/peer/commondir");
        assert_eq!(repository(&peer).unwrap().as_ref(), Some(&f.common));
        fs::remove_file(&pointer).unwrap();
        assert_eq!(repository(&peer), Err(GIT));
        fs::write(&pointer, "x".repeat(8192)).unwrap();
        assert_eq!(repository(&peer), Err(GIT));
        fs::write(&pointer, "../..\nother\n").unwrap();
        assert_eq!(repository(&peer), Err(GIT));
        fs::rename(&pointer, pointer.with_extension("old")).unwrap();
        private_file::link(&pointer.with_extension("old"), &pointer).unwrap();
        assert_eq!(repository(&peer), Err(GIT));
    }
}
