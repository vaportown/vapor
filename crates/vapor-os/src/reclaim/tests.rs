// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::time::Duration;

const CACHE: &str = "target/debug/incremental";
const STAGED: &str = "target/debug/.vapor-reclaim-incremental";
const DATA: &str = "one/two/three/cache.bin";

fn cutoff() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(10_000)
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    id: Id,
    cache: PathBuf,
    staged: PathBuf,
}

fn cold(path: &Path) {
    File::open(path).unwrap().set_modified(cutoff()).unwrap();
}

fn write(path: &Path) {
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(&[7; 4096]).unwrap();
    drop(file);
    cold(path);
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        let cache = root.join(CACHE);
        let staged = root.join(STAGED);
        let file = cache.join(DATA);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(file.parent().unwrap())
            .unwrap();
        write(&file);
        for dir in file.ancestors().skip(1).take(4) {
            cold(dir);
        }
        let id = crate::private_file::directory_identity(&root.metadata().unwrap()).unwrap();
        Self {
            _temp: temp,
            root,
            id,
            cache,
            staged,
        }
    }

    fn inspect(&self, handles: Handles) -> Check<Candidate> {
        inspect_with(
            &self.root,
            Path::new(CACHE),
            self.id,
            cutoff(),
            handles,
            Contents::Cache,
        )
    }
}

fn idle(root: &Path, _: &OwnedFd, ids: &HashSet<Id>) -> Check<()> {
    let tree = if root.join(CACHE).exists() {
        root.join(CACHE)
    } else {
        root.join(STAGED)
    };
    for path in tree.join(DATA).ancestors().take(5) {
        let meta = path.symlink_metadata().unwrap();
        if !ids.contains(&(meta.dev(), meta.ino())) {
            return Err(CHANGED);
        }
    }
    Ok(())
}

// [shepherd.disk]
#[test]
fn preview_is_stable_and_only_apply_removes_the_reviewed_cache() {
    let f = Fixture::new();
    let keep = f.root.join("target/debug/program");
    write(&keep);
    let plan = f.inspect(idle).unwrap();
    let file = f.cache.join(DATA);
    assert_eq!(plan.bytes(), file.metadata().unwrap().blocks() * 512);
    assert_eq!(plan.fingerprint(), f.inspect(idle).unwrap().fingerprint());
    assert!(!f.staged.exists());
    let mut phases = Vec::new();
    plan.apply(|| {
        phases.push((file.exists(), f.staged.join(DATA).exists()));
        Ok(())
    })
    .unwrap();
    assert_eq!(phases, [(true, false), (false, true)]);
    assert!(keep.is_file());
    assert!(!f.cache.exists() && !f.staged.exists());
    assert!(f.inspect(idle).is_err());
}

#[test]
fn a_test_cache_can_be_removed_without_touching_adjacent_reports_or_copies() {
    let f = Fixture::new();
    let relative = Path::new(".test/cache");
    let cache = f.root.join(relative);
    let output = f.root.join(".test");
    let saved = output.join("copies");
    let report = output.join("results.json");
    fs::create_dir_all(cache.join("repo")).unwrap();
    let pointer = cache.join("repo/.git");
    write(&pointer);
    write(&report);
    write(&cache.join("data"));
    let inspect = || {
        inspect_with(
            &f.root,
            relative,
            f.id,
            cutoff(),
            |_, _, _| Ok(()),
            Contents::Cache,
        )
    };
    cold(&cache.join("repo"));
    cold(&cache);
    assert_eq!(inspect().err(), Some(PRIVATE));
    fs::rename(cache.join("repo"), &saved).unwrap();
    cold(&cache);
    inspect().unwrap().apply(|| Ok(())).unwrap();
    assert!(!cache.exists());
    assert!(report.is_file() && saved.join(".git").is_file());
}

#[test]
fn recent_deep_changes_and_replacements_invalidate_the_plan() {
    let f = Fixture::new();
    let plan = f.inspect(idle).unwrap();
    let file = f.cache.join(DATA);
    File::open(&file)
        .unwrap()
        .set_modified(cutoff() + Duration::from_secs(1))
        .unwrap();
    assert_eq!(f.inspect(idle).err(), Some(RECENT));
    fs::rename(&file, f.root.join("kept")).unwrap();
    write(&file);
    cold(file.parent().unwrap());
    assert_ne!(plan.fingerprint(), f.inspect(idle).unwrap().fingerprint());
    assert_eq!(plan.apply(|| Ok(())), Err(CHANGED));
    assert!(file.is_file() && !f.staged.exists());
}

#[test]
fn unknown_or_busy_handles_stop_both_before_and_after_staging() {
    let f = Fixture::new();
    assert_eq!(f.inspect(|_, _, _| Err("unknown")).err(), Some("unknown"));
    let plan = f
        .inspect(|root, parent, ids| {
            idle(root, parent, ids)?;
            if root.join(STAGED).exists() {
                Err("busy")
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert_eq!(plan.apply(|| Ok(())), Err("busy"));
    assert!(f.cache.join(DATA).is_file() && !f.staged.exists());
}

#[test]
fn work_that_starts_during_the_move_restores_without_overwriting() {
    for replace in [false, true] {
        let f = Fixture::new();
        let result = f.inspect(idle).unwrap().apply(|| {
            if f.staged.exists() {
                if replace {
                    write(&f.cache);
                }
                return Err("new session");
            }
            Ok(())
        });
        if replace {
            assert_eq!(result, Err(LEFT));
            assert!(f.cache.is_file() && f.staged.join(DATA).is_file());
        } else {
            assert_eq!(result, Err("new session"));
            assert!(f.cache.join(DATA).is_file() && !f.staged.exists());
        }
    }
}

#[test]
fn interrupted_staging_is_never_reused_or_overwritten() {
    let f = Fixture::new();
    let plan = f.inspect(idle).unwrap();
    fs::create_dir(&f.staged).unwrap();
    assert_eq!(plan.apply(|| Ok(())), Err(LEFT));
    assert_eq!(f.inspect(idle).err(), Some(LEFT));
    assert!(f.cache.join(DATA).is_file() && f.staged.is_dir());
    fs::remove_dir(&f.staged).unwrap();
    fs::rename(&f.cache, &f.staged).unwrap();
    assert_eq!(f.inspect(idle).err(), Some(LEFT));
    assert!(f.staged.join(DATA).is_file() && !f.cache.exists());
}

#[test]
fn only_owned_single_link_cache_entries_are_candidates() {
    for marker in [
        ".git",
        ".hg",
        "Cargo.toml",
        ".env.local",
        ".SSH",
        "Checkouts",
        "Keep.app",
        "Package.swift",
    ] {
        let f = Fixture::new();
        write(&f.cache.join(marker));
        cold(&f.cache);
        assert_eq!(f.inspect(idle).err(), Some(PRIVATE));
    }
    let f = Fixture::new();
    let file = f.cache.join(DATA);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o660)).unwrap();
    assert_eq!(f.inspect(idle).err(), Some(UNSAFE));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(file, f.root.join("saved")).unwrap();
    assert_eq!(f.inspect(idle).err(), Some(UNSAFE));
    let f = Fixture::new();
    symlink(&f.root, f.cache.join("alias")).unwrap();
    cold(&f.cache);
    assert_eq!(f.inspect(idle).err(), Some(UNSAFE));
}

#[test]
fn refuse_traversal_and_a_swapped_parent_even_when_the_link_points_back() {
    let f = Fixture::new();
    for bad in [
        "",
        ".",
        "/",
        "../project/target/debug/incremental",
        "/target/debug/incremental",
    ] {
        assert!(
            inspect_with(
                &f.root,
                Path::new(bad),
                f.id,
                cutoff(),
                idle,
                Contents::Cache
            )
            .is_err()
        );
    }
    assert!(
        inspect_with(
            &f.root,
            Path::new(CACHE),
            (0, 0),
            cutoff(),
            idle,
            Contents::Cache
        )
        .is_err()
    );
    let plan = f.inspect(idle).unwrap();
    let moved = f.root.join("renamed");
    fs::rename(f.root.join("target"), &moved).unwrap();
    symlink(moved, f.root.join("target")).unwrap();
    assert!(plan.apply(|| Ok(())).is_err());
    assert!(f.inspect(idle).is_err());
    assert!(f.cache.join(DATA).is_file() && !f.staged.exists());
}

#[test]
fn a_writer_during_the_staged_handle_check_keeps_its_file() {
    let f = Fixture::new();
    let plan = f
        .inspect(|root, parent, ids| {
            idle(root, parent, ids)?;
            let staged = root.join(STAGED);
            if staged.exists() {
                write(&staged.join("one/two/late"));
            }
            Ok(())
        })
        .unwrap();
    assert!(plan.apply(|| Ok(())).is_err());
    assert!(f.cache.join("one/two/late").is_file());
    assert!(f.cache.join(DATA).is_file() && !f.staged.exists());
}

#[test]
fn a_special_file_or_unbounded_depth_keeps_the_cache() {
    let f = Fixture::new();
    let fifo = CString::new(f.cache.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: fifo is a NUL-terminated path in the isolated fixture.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    cold(&f.cache);
    assert_eq!(f.inspect(idle).err(), Some(UNSAFE));
    let f = Fixture::new();
    let mut path = f.cache.clone();
    for _ in 0..49 {
        let next = path.join("d");
        fs::DirBuilder::new().mode(0o700).create(&next).unwrap();
        cold(&path);
        path = next;
    }
    cold(&path);
    assert!(f.inspect(idle).is_err());
}

// [shepherd.disk]
#[test]
fn only_reviewed_files_move_and_a_late_ignored_file_survives() {
    let f = Fixture::new();
    let tree = f.root.join("topic");
    fs::DirBuilder::new().mode(0o700).create(&tree).unwrap();
    write(&tree.join(".git"));
    write(&tree.join("file.rs"));
    let inspect = |names: &[&str]| {
        inspect_with(
            &f.root,
            Path::new("topic"),
            f.id,
            SystemTime::now(),
            |_, _, _| Ok(()),
            Contents::Tracked(names),
        )
    };
    assert!(inspect(&[]).is_err());
    assert!(inspect(&["missing"]).is_err());
    assert!(inspect(&["file.rs", "file.rs"]).is_err());
    assert!(inspect(&["file.rs", "../file"]).is_err());
    let reviewed = inspect(&["file.rs"]).unwrap();
    assert!(reviewed.latest_secs() > 0);
    let original = reviewed.fingerprint();
    let staged = f.root.join(".vapor-reclaim-topic");
    let result = reviewed.apply(|| {
        if staged.exists() {
            write(&staged.join("ignored"));
        }
        Ok(())
    });
    assert!(result.is_err());
    assert!(tree.join("ignored").is_file());
    assert!(tree.join("file.rs").is_file());
    assert!(inspect(&["file.rs"]).is_err());
    fs::remove_file(tree.join("ignored")).unwrap();
    let fresh = inspect(&["file.rs"]).unwrap();
    assert_ne!(original, fresh.fingerprint());
    fresh.apply(|| Ok(())).unwrap();
    assert!(!tree.exists() && !staged.exists());
}

// [shepherd.disk]
#[test]
fn a_lock_private_ref_or_new_registration_prevents_metadata_removal() {
    let f = Fixture::new();
    let admin = f.root.join("topic");
    fs::DirBuilder::new().mode(0o700).create(&admin).unwrap();
    for file in ["HEAD", "gitdir", "commondir", "index"] {
        write(&admin.join(file));
    }
    let inspect = || {
        inspect_with(
            &f.root,
            Path::new("topic"),
            f.id,
            SystemTime::now(),
            |_, _, _| Ok(()),
            Contents::Registration,
        )
    };
    let first = inspect().unwrap();
    for file in ["locked", "index.lock", "MERGE_HEAD", "extra"] {
        write(&admin.join(file));
        assert!(inspect().is_err());
        fs::remove_file(admin.join(file)).unwrap();
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(admin.join("refs"))
        .unwrap();
    let before = inspect().unwrap();
    write(&admin.join("refs/local"));
    assert!(inspect().is_err());
    assert!(before.verify().is_err());
    let prior = f.root.join("saved");
    fs::rename(&admin, &prior).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&admin).unwrap();
    write(&admin.join("HEAD"));
    assert!(first.apply(|| Ok(())).is_err());
    assert!(admin.join("HEAD").is_file());
    assert!(prior.join("refs/local").is_file());
}
