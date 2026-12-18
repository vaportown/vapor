// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::Entry;
use std::fs;
use std::os::unix::fs::symlink;

fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().canonicalize().unwrap().join("chosen");
    fs::create_dir(&path).unwrap();
    (tmp, path)
}

// spec[verify files.preview.directory]
#[test]
fn only_named_descendants_can_be_read_and_replacing_a_parent_retires_them() {
    let (_tmp, path) = fixture();
    let other = path.with_file_name("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("report.md"), "private").unwrap();
    fs::create_dir(path.join("Drafts")).unwrap();
    fs::write(path.join("Drafts/report.md"), "visible").unwrap();
    fs::write(path.join(".hide.md"), "private").unwrap();
    symlink(&other, path.join("shortcut")).unwrap();
    symlink(other.join("report.md"), path.join("linked.md")).unwrap();
    fs::hard_link(other.join("report.md"), path.join("outside.md")).unwrap();
    let pipe = std::ffi::CString::new(path.join("stream").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: The nul-terminated fixture path stays alive for the call.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let root = Entry::select(&path).unwrap();
    let (entries, limited) = root.children().unwrap();
    assert!(!limited);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name(), Some("Drafts"));
    let report = entries[0].children().unwrap().0.pop().unwrap();
    assert_eq!(report.name(), Some("report.md"));
    assert_eq!(report.bytes(), 7);
    let mut data = [0; 7];
    report.read(&mut data).unwrap();
    assert_eq!(&data, b"visible");
    assert!(report.read(&mut [0; 8]).is_err());
    fs::rename(path.join("Drafts"), path.join("removed")).unwrap();
    symlink(&other, path.join("Drafts")).unwrap();
    assert!(report.read(&mut data).is_err());
    assert!(entries[0].children().is_err());
    assert!(Entry::select(&path.join("Drafts")).is_err());
}

// spec[verify files.preview.directory]
#[test]
fn selecting_a_root_is_explicit_and_never_follows_an_alias_or_replacement() {
    use std::os::unix::fs::MetadataExt;
    let (_tmp, path) = fixture();
    let alias = path.with_file_name("alias");
    fs::create_dir(path.join("folder")).unwrap();
    symlink(&path, &alias).unwrap();
    for p in [
        std::path::Path::new("/"),
        std::path::Path::new("."),
        &alias.join("folder"),
        &path.join("folder/.."),
    ] {
        assert!(Entry::select(p).is_err());
    }
    let entry = Entry::select(&path).unwrap();
    let meta = fs::metadata(&path).unwrap();
    let identity = format!("{}:{}", meta.dev(), meta.ino());
    assert!(entry.matches_root(identity.as_ref()));
    for bad in [
        "",
        "1",
        "1:2:3",
        "0:0",
        &format!("0{identity}"),
        &format!("+{identity}"),
        &format!("{identity} "),
    ] {
        assert!(!entry.matches_root(bad.as_ref()));
    }
    fs::rename(&path, path.with_file_name("replaced")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(entry.check().is_err());
    assert!(!entry.matches_root(identity.as_ref()));
}

// spec[verify files.preview.directory]
#[test]
fn changed_files_are_unavailable_even_if_the_byte_count_did_not_change() {
    let (_tmp, path) = fixture();
    let p = path.join("draft.md");
    fs::write(&p, "hello").unwrap();
    let file = Entry::select(&path)
        .unwrap()
        .children()
        .unwrap()
        .0
        .pop()
        .unwrap();
    fs::write(&p, "other").unwrap();
    // A second write can share the original timestamp on coarse clocks.
    fs::File::open(&p)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert!(file.read(&mut [0; 5]).is_err());
}

#[test]
fn hidden_entries_and_depth_still_count_against_the_walk_budget() {
    let (_tmp, path) = fixture();
    for n in 0..129 {
        fs::write(path.join(format!(".private-{n}")), "").unwrap();
    }
    let (seen, limited) = Entry::select(&path).unwrap().children().unwrap();
    assert!(limited && seen.is_empty());

    let deep = path.with_file_name("deep");
    fs::create_dir_all(deep.join("1/2/3/4/5/6/7/8")).unwrap();
    fs::write(deep.join("1/2/3/4/5/6/7/visible.md"), "sample").unwrap();
    let mut folder = Entry::select(&deep).unwrap();
    for _ in 1..8 {
        let (mut children, limited) = folder.children().unwrap();
        assert!(!limited && children.len() == 1);
        folder = children.pop().unwrap();
    }
    let (items, limited) = folder.children().unwrap();
    assert!(limited && items.len() == 1);
    assert_eq!(items[0].name(), Some("visible.md"));
}
