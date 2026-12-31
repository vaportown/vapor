// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::process::{Command, Output};
use vapor_proto::field::{Board, Query};
use vapor_store::{VaporStore, default_vapor_db_path};

fn board(output: Output) -> Board {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn release_version_needs_no_project_or_database() {
    let version = Command::new(env!("CARGO_BIN_EXE_vapor-field"))
        .env_clear()
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    assert_eq!(
        version.stdout,
        concat!("vapor-field ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}

// [field.project]
#[test]
fn open_the_same_database_before_and_after_starting_vapor() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let repo = home.join("project");
    std::fs::create_dir(&repo).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_vapor-field"))
            .env_clear()
            .env("HOME", home)
            .current_dir(&repo)
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    // [field.project] A new board has an identity before its first write.
    let first = run(&[]);
    let empty: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(empty["project"]["source"], "current_folder");
    assert_eq!(empty["project"]["id"].as_str().unwrap().len(), 12);
    assert!(board(first).entries.is_empty());
    let path = "src/upload.rs";
    let task = ["work", "upload", "Test the limit.", "--file", path];
    let managed = Command::new(env!("CARGO_BIN_EXE_vapor-field"))
        .env_clear()
        .env("HOME", home)
        .env("VAPOR_SESSION_ID", "one")
        .current_dir(&repo)
        .args(["--as", "ada"])
        .args(task)
        .output()
        .unwrap();
    assert!(!managed.status.success());
    assert!(String::from_utf8_lossy(&managed.stderr).contains("Use vapor field"));
    assert!(board(run(&[])).entries.is_empty());
    assert!(!run(&task).status.success());
    let claim = |name| run(&[&["--as", name][..], &task].concat());
    assert!(!claim("local:ada").status.success());
    assert!(!claim("Ada").status.success());
    let reserved = claim("ada");
    let reply: serde_json::Value = serde_json::from_slice(&reserved.stdout).unwrap();
    assert_eq!(reply["project"], empty["project"]);
    let ada = board(reserved).entries.remove(0);
    assert_eq!(ada.session.as_deref(), Some("local:ada"));
    let declined = claim("ben");
    assert!(!declined.status.success());
    assert!(String::from_utf8_lossy(&declined.stderr).contains("Reservation #"));
    let current = board(run(&["--kind", "work"]));
    assert!(vapor_field::render(&current, 0, false, "vapor-field").contains("Reservation #"));
    assert_eq!(
        serde_json::to_value(&current).unwrap()["entries"][0]["kind"],
        "work"
    );
    let db = VaporStore::open(&default_vapor_db_path(home), "host").unwrap();
    let key = vapor_field::project(repo.to_str().unwrap()).unwrap();
    let read = || {
        db.field_read(&key, &Query::default(), ada.at)
            .unwrap()
            .entries
    };
    assert_eq!(read(), std::slice::from_ref(&ada));
    let id = ada.id.to_string();
    assert!(!run(&["--as", "ben", "done", &id]).status.success());
    let done = board(run(&["--as", "ada", "done", &id])).entries.remove(0);
    assert!(done.ended.is_some());
    assert!(
        db.field_read(&key, &Query::default(), done.ended.unwrap())
            .unwrap()
            .entries
            .is_empty()
    );
    assert!(board(run(&["find", "--file", path])).entries.is_empty());
    assert_eq!(board(run(&["--history"])).entries, [done]);
    assert_eq!(
        board(claim("ben")).entries[0].session.as_deref(),
        Some("local:ben")
    );
}

// [field.project]
#[test]
fn ask_suggests_the_replacement_and_keeps_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_vapor-field"))
            .env_clear()
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let question = "When should an upload retry?";
    let empty = run(&["ask", question]);
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("vapor-field find"));

    let save = ["--as", "ada", "decide", "upload.retry"];
    let file = "src/upload.rs";
    let old = board(run(&[
        &save[..],
        &["Retry an upload at once.", "--file", file, "--json"],
    ]
    .concat()));
    let number = old.entries[0].id.to_string();
    let source = "https://example.org/upload";
    let rule = "When should an upload retry? Wait for the lock.";
    let latest = board(run(&[
        &save[..],
        &[rule, "--replaces", &number, "--source", source, "--json"],
    ]
    .concat()));
    let hits = board(run(&["ask", question, "--file", file, "--json"]));
    assert_eq!(hits.entries, latest.entries);
    assert_eq!(hits.entries[0].draft.source.as_deref(), Some(source));
    assert!(hits.chapters.is_empty() && !hits.more);
    let text = run(&["ask", question]);
    assert!(text.status.success());
    let output = String::from_utf8(text.stdout).unwrap();
    assert!(output.contains(rule) && output.contains(source));
    assert!(!output.contains("at once"));
    assert!(
        board(run(&["ask", question, "--file", "other.rs", "--json"]))
            .entries
            .is_empty()
    );
}
