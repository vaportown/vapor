// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] Fixtures exercise the observers without a network or a configured service.
use super::*;
use serde_json::json;
use std::fs;
use vapor_events::{Append, Draft, Origin, Retention, Subject, Timestamp};

pub(super) fn source(kind: Kind, target: &str) -> Source {
    Source {
        kind,
        target: target.into(),
        test: Test::Ready,
        value: String::new(),
        pointer: String::new(),
        sha256: String::new(),
    }
}

#[test]
fn unknown_is_distinct_from_a_negative_observation() {
    let mut s = source(Kind::Command, "probe");
    s.test = Test::Gt;
    s.value = "9007199254740992".into();
    assert_eq!(scalar(&s, "9007199254740993").unwrap().matched, Some(true));
    assert_eq!(scalar(&s, "-2.5").unwrap().matched, Some(false));
    assert!(scalar(&s, "NaN").is_err());
    assert!(scalar(&s, "2\n3").is_err());
    assert!(scalar(&s, "").is_err());
    assert!(scalar(&s, "inf").is_err());
    s.test = Test::Eq;
    s.value = "ready".into();
    let out = scalar(&s, "confidential").unwrap();
    assert_eq!(out.matched, Some(false));
    assert!(!format!("{out:?}").contains("confidential"));
}

// [missions.reads-only]
#[test]
fn file_content_and_visible_names_have_stable_distinct_stamps() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut file = source(Kind::File, "out/summary");
    let listing = source(Kind::Directory, "out");
    assert_eq!(local::observe(dir, &file).unwrap().matched, Some(false));
    fs::create_dir(dir.join("out")).unwrap();
    let empty = local::observe(dir, &listing).unwrap();
    assert_eq!(empty.matched, Some(true));
    fs::write(dir.join("out/.hidden"), "hidden").unwrap();
    assert_eq!(local::observe(dir, &listing).unwrap().stamp, empty.stamp);
    file.test = Test::Changed;
    let path = dir.join("out/summary");
    fs::write(&path, "first").unwrap();
    let initial = local::observe(dir, &file).unwrap();
    fs::write(&path, "first").unwrap();
    assert_eq!(local::observe(dir, &file).unwrap().stamp, initial.stamp);
    let names = local::observe(dir, &listing).unwrap().stamp;
    assert_ne!(names, empty.stamp);
    fs::write(&path, "second").unwrap();
    assert_ne!(local::observe(dir, &file).unwrap().stamp, initial.stamp);
    assert_eq!(local::observe(dir, &listing).unwrap().stamp, names);
    vapor_os::private_file::link(Path::new("out"), &dir.join("link")).unwrap();
    assert!(local::observe(dir, &source(Kind::File, "link/summary")).is_err());
    assert!(local::observe(dir, &source(Kind::Directory, "link")).is_err());
    fs::write(&path, vec![0; 1024 * 1024 + 1]).unwrap();
    assert!(local::observe(dir, &file).is_err());
    for bad in [
        "../test",
        "/etc/passwd",
        "out/.hidden",
        "keys/id_rsa",
        "bot/key.pem",
        "app/credentials.json",
    ] {
        assert!(local::observe(dir, &source(Kind::File, bad)).is_err());
    }
}

// [missions.reads-only]
#[tokio::test]
async fn only_the_pinned_script_can_run_and_its_output_stays_private() {
    crate::blocking::run(|| {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let script = dir.join("probe.sh");
        let mut s = source(Kind::Command, "probe.sh");
        let bytes = b"test -z \"$HOME\" && test \"$PATH\" = /usr/bin:/bin && printf confidential";
        s.sha256 = digest(bytes);
        s.test = Test::Eq;
        s.value = "confidential".into();
        fs::write(&script, bytes).unwrap();
        let out = local::observe(dir, &s).unwrap();
        assert_eq!(out.matched, Some(true));
        assert!(!format!("{out:?}").contains("confidential"));
        vapor_os::private_file::link(Path::new("probe.sh"), &dir.join("linked.sh")).unwrap();
        let mut linked = s.clone();
        linked.target = "linked.sh".into();
        assert!(local::observe(dir, &linked).is_err());
        fs::write(&script, b"touch unauthorized").unwrap();
        assert!(local::observe(dir, &s).is_err());
        assert!(!dir.join("unauthorized").exists());
        for bytes in [
            "printf 'first\\nsecond\\n'",
            "printf true; exit 1",
            "printf '%010000d' 1",
        ] {
            s.sha256 = digest(bytes.as_bytes());
            fs::write(&script, bytes).unwrap();
            assert!(local::observe(dir, &s).is_err());
        }
    })
    .await
    .unwrap();
}

#[test]
fn https_disallows_local_networks_and_compares_a_scalar_only_on_success() {
    for target in [
        "http://public.example/status",
        "https://user@public.example/status",
        "https://public.example:444/status",
        "https://public.example/status?token=private",
        "https://public.example/status#anchor",
        "https://public.example//another.example",
        "https://127.0.0.1/",
    ] {
        assert!(
            http::endpoint(&source(Kind::Http, target)).is_err(),
            "{target}"
        );
    }
    for ip in [
        "127.0.0.1",
        "169.254.169.254",
        "192.168.1.1",
        "10.20.30.40",
        "172.16.0.1",
        "100.64.0.2",
        "0.0.0.0",
        "::1",
        "::ffff:127.0.0.1",
        "fc00::1",
        "fe80::1",
        "2001:db8::1",
    ] {
        assert!(!http::public(ip.parse().unwrap()), "{ip}");
    }
    assert!(http::public("1.1.1.1".parse().unwrap()));
    let mut s = source(Kind::Http, "https://status.example.com/health");
    assert!(http::endpoint(&s).is_ok());
    assert_eq!(http::interpret(&s, 302, b"").unwrap().matched, Some(false));
    s.pointer = "/check/0".into();
    s.test = Test::Ge;
    s.value = "0.5".into();
    let page = br#"{"check":[0.75],"note":"confidential"}"#;
    let out = http::interpret(&s, 200, page).unwrap();
    assert_eq!(out.matched, Some(true));
    assert!(!format!("{out:?}").contains("confidential"));
    assert!(http::interpret(&s, 404, page).is_err());
    assert!(http::interpret(&s, 200, b"{}").is_err());
    assert!(http::interpret(&s, 200, br#"{"check":[{}]}"#).is_err());
}

#[test]
fn a_run_can_match_a_status_before_completion_and_a_conclusion_afterwards() {
    let mut s = source(Kind::GithubRun, "org/project#77@2");
    let poll = |s: &Source, status: &str, conclusion: Option<&str>| {
        github::run(
            s,
            vapor_core::monitors::GithubRunObservation::Poll {
                status: status.into(),
                conclusion: conclusion.map(str::to_owned),
            },
        )
    };
    assert_eq!(poll(&s, "in_progress", None).unwrap().matched, Some(false));
    for result in ["success", "failure", "cancelled", "timed_out"] {
        let completed = poll(&s, "completed", Some(result)).unwrap();
        assert!(completed.summary.contains(result));
    }
    assert!(poll(&s, "completed", Some("confidential")).is_err());
    assert_eq!(
        poll(&s, "completed", Some("failure")).unwrap().matched,
        Some(true)
    );
    s.test = Test::Eq;
    s.value = "in_progress".into();
    assert_eq!(poll(&s, "in_progress", None).unwrap().matched, Some(true));
    s.value = "success".into();
    assert_eq!(
        poll(&s, "completed", Some("failure")).unwrap().matched,
        Some(false)
    );
    assert!(poll(&s, "completed", None).is_err());
    let pr = source(Kind::PullRequest, "org/project#77");
    assert!(github::interpret(&pr, &json!({"state":"closed"})).is_err());
    let release = source(Kind::Release, "org/project@v2");
    assert!(github::interpret(&release, &json!({"tag_name":"v1","draft":false,"id":1})).is_err());
    let published = json!({"tag_name":"v2","draft":false,"id":2});
    assert_eq!(
        github::interpret(&release, &published).unwrap().matched,
        Some(true)
    );
}

#[test]
fn event_baseline_filters_by_type_and_subject_and_recovers_across_retention() {
    let tmp = tempfile::tempdir().unwrap();
    let db = VaporStore::open(&tmp.path().join("events.db"), "local").unwrap();
    let append = |event_type: &'static str, id: &str| {
        let event = Append::built_in(
            Draft {
                event_type,
                subject: Subject::new("session", id).unwrap(),
                refs: Default::default(),
                time: None,
                data: json!({"note":"confidential"}),
            },
            "local",
            Origin::INTERNAL,
            Timestamp::from_millis(1),
        )
        .unwrap();
        db.append_event(&event).unwrap();
    };
    let s = source(Kind::Event, "session.ended@session/a");
    let poll = |cursor: Option<&str>| native::event(&db, "local", &s, cursor).unwrap();
    append("session.ended", "a");
    let base = poll(None);
    assert_eq!(base.matched, Some(false));
    append("session.ended", "b");
    append("session.started", "a");
    let unrelated = poll(base.cursor.as_deref());
    assert_eq!(unrelated.matched, Some(false));
    append("session.ended", "a");
    let yes = poll(unrelated.cursor.as_deref());
    assert_eq!(yes.matched, Some(true));
    assert!(!format!("{yes:?}").contains("confidential"));
    assert_eq!(poll(yes.cursor.as_deref()).matched, Some(false));
    append("session.ended", "a");
    append("session.ended", "a");
    db.prune_events(
        Retention {
            max_rows: 1,
            max_age_ms: 100,
        },
        2,
    )
    .unwrap();
    let gap = poll(yes.cursor.as_deref());
    assert_eq!(gap.matched, None);
    assert!(gap.summary.contains("expired"));
    assert_eq!(poll(gap.cursor.as_deref()).matched, Some(true));
    assert_eq!(poll(Some("different:1")).matched, None);
}

#[test]
fn calendar_coalesces_late_polls_and_a_clock_rollback_cannot_repeat_a_tick() {
    let s = source(Kind::Calendar, "weekdays@09:30");
    let poll = |day: u64, minute: u64, cursor: Option<&str>| {
        native::calendar(&s, day * 86400 + minute * 60, cursor).unwrap()
    };
    let thursday = poll(0, 570, None);
    assert_eq!(thursday.matched, Some(true));
    let replay = poll(0, 570, thursday.cursor.as_deref());
    assert_eq!(replay.matched, Some(false));
    let friday = poll(1, 590, replay.cursor.as_deref());
    assert_eq!(friday.matched, Some(true));
    let rollback = poll(1, 500, friday.cursor.as_deref());
    assert_eq!(
        poll(1, 570, rollback.cursor.as_deref()).matched,
        Some(false)
    );
    let weekend = poll(3, 600, friday.cursor.as_deref());
    assert_eq!(weekend.matched, Some(false));
    assert_eq!(poll(4, 571, weekend.cursor.as_deref()).matched, Some(true));
    assert_eq!(poll(4, 571, None).matched, Some(false));
}

// [missions.reads-only]
#[tokio::test]
#[ignore = "runs Git against a real repository under the observer deadline (scripts/long-tests.sh)"]
async fn git_uses_only_project_refs_and_never_treats_a_ref_as_an_option() {
    crate::blocking::run(|| {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| crate::missions::bench::git(root, args);
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-qm", "first"]);
        let mut s = source(Kind::Git, "HEAD");
        s.test = Test::Eq;
        s.value = git(&["rev-parse", "HEAD"]);
        // On macOS, PATH can select a different Git during setup. Let the
        // system launcher resolve its toolchain before timing the two reads.
        #[cfg(target_os = "macos")]
        {
            let version = std::process::Command::new("/usr/bin/git")
                .current_dir(root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C")
                .arg("--version")
                .output()
                .unwrap();
            assert!(version.status.success(), "System Git failed to start");
        }
        assert_eq!(local::observe(root, &s).unwrap().matched, Some(true));
        for invalid in ["--help", "HEAD:secret", "HEAD~1"] {
            s.target = invalid.into();
            assert_eq!(local::observe(root, &s).unwrap_err(), local::READ);
        }
        // A timeout cannot stand in for Git rejecting a missing ref.
        s.target = "absent".into();
        assert_eq!(local::observe(root, &s).unwrap_err(), local::REF);
    })
    .await
    .unwrap();
}

// [missions.turn] A worker can hold a successful answer open across a failed replay.
#[tokio::test]
async fn a_peer_wait_requires_final_completion_for_auto_stop() {
    use vapor_core::missions::{Manager, StopOutcome};
    use vapor_proto::missions::{Author, Status, StopPolicy};
    use vapor_store::missions::{MissionStep, NewMission};
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::load_or_new(
        Default::default(),
        Some(home.path().join("pool.json")),
        None,
    )
    .unwrap()
    .with_home_dir(home.path().into());
    let db = state.vapor_store().unwrap();
    let create = |key: &str, auto_stop| {
        db.create_mission(
            &NewMission {
                key: key.into(),
                title: key.into(),
                brief: "Check the build.".into(),
                folder: home.path().to_string_lossy().into_owned(),
                by: Author::Person,
                auto_stop,
            },
            1,
        )
        .unwrap()
        .0
    };
    let observer = create("observe", None);
    let peer = create("peer", Some(StopPolicy::default()));
    let periodic = create("periodic", None);
    let check = |id: &str, status, done, outcome, expected| {
        let mut manager = Manager::default();
        manager.stop.outcome = outcome;
        let step = MissionStep {
            id: id.into(),
            revision: db.mission_record(id).unwrap().unwrap().revision,
            manager: manager.json(),
            busy: true,
            status,
            status_line: "confidential".into(),
            done,
            check_at: (status == Status::Active).then_some(300),
            run_at: None,
            read_to: 0,
            lines: vec![],
            messages: vec![],
            asks: vec![],
            withdraw: vec![],
            notices: vec![],
            clear_notices: vec![],
            limit: None,
            auto_stop: None,
        };
        assert!(db.step_mission(&state.host_id().0, &step, 100).unwrap());
        let mut s = source(Kind::Mission, id);
        for test in [Test::Ready, Test::Eq] {
            s.test = test;
            if test == Test::Eq {
                s.value = "done".into();
            }
            let result = sample(&state, &db, &observer, &s, None, 200);
            assert_eq!(result.matched, Some(expected), "{status:?} {test:?}");
            assert!(!format!("{result:?}").contains("confidential"));
        }
    };
    check(&peer.id, Status::Active, true, None, false);
    check(&peer.id, Status::Active, false, None, false);
    check(&peer.id, Status::Paused, true, None, false);
    let finished = Some(StopOutcome::Finished);
    check(&peer.id, Status::Paused, true, finished, true);
    check(&peer.id, Status::Active, true, finished, false);
    check(&periodic.id, Status::Active, true, None, true);
}

#[tokio::test]
async fn native_sources_observe_project_local_states_without_text() {
    use vapor_proto::{TaskState, field, missions::Author, work};
    use vapor_store::{landings::NewLanding, missions::NewMission};
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::load_or_new(
        Default::default(),
        Some(home.path().join("pool.json")),
        None,
    )
    .unwrap()
    .with_home_dir(home.path().into());
    let db = state.vapor_store().unwrap();
    let new = |key: &str, folder: &str| {
        let path = home.path().join(folder);
        fs::create_dir_all(&path).unwrap();
        db.create_mission(
            &NewMission {
                key: key.into(),
                title: key.into(),
                brief: "confidential".into(),
                folder: path.to_string_lossy().into_owned(),
                by: Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap()
        .0
    };
    let mission = new("observe", "src");
    let peer = new("peer", "src");
    let foreign = new("foreign", "other");
    let read = |s: &Source| {
        let sample = sample(&state, &db, &mission, s, None, 200);
        assert!(!format!("{sample:?}").contains("confidential"));
        sample.matched
    };
    assert_eq!(read(&source(Kind::Mission, &peer.id)), Some(false));
    for id in [&mission.id, &foreign.id] {
        assert_eq!(read(&source(Kind::Mission, id)), None);
    }
    // [missions.reads-only] A connection session stays private even in this project.
    let mut private = crate::missions::bench::task("private");
    private.host_id = Some(state.host_id().clone());
    private.cwd = mission.folder.clone();
    private.state = TaskState::Idle;
    private.facets.insert(
        vapor_proto::connection::SPACE_FACET.into(),
        serde_json::json!("sample"),
    );
    state.add_session(private).await.unwrap();
    for kind in [Kind::Session, Kind::Idle] {
        assert_eq!(read(&source(kind, "private")), None);
    }
    for (id, context) in [("same", &peer), ("other", &foreign)] {
        let mut task = crate::missions::bench::task(id);
        task.host_id = Some(state.host_id().clone());
        task.cwd = context.folder.clone();
        task.state = TaskState::Idle;
        task.updated_at_secs = 150;
        task.headline = "confidential".into();
        state.add_session(task).await.unwrap();
        let expected = if id == "same" { Some(true) } else { None };
        let mut idle = source(Kind::Idle, id);
        idle.test = Test::Ge;
        idle.value = "50".into();
        assert_eq!(read(&idle), expected);
        idle.value = "51".into();
        assert_ne!(read(&idle), Some(true));
        let mut session = source(Kind::Session, id);
        session.test = Test::Eq;
        session.value = "idle".into();
        assert_eq!(read(&session), expected);
        let project = vapor_field::project(&context.folder).unwrap();
        let work = db
            .work_start(
                &work::Subject::Session(id.into()),
                &project,
                id,
                "confidential",
                "next",
                100,
                &context.folder,
            )
            .unwrap();
        let mut s = source(Kind::Work, &work.id.to_string());
        s.test = Test::Eq;
        s.value = "open".into();
        assert_eq!(read(&s), expected);
    }
    let project = vapor_field::project(&mission.folder).unwrap();
    let topic = source(Kind::Field, "release");
    assert_eq!(read(&topic), Some(false));
    db.field_write(
        &project,
        vapor_store::field::Author::Person,
        &field::Draft {
            kind: field::Kind::Decision,
            topic: topic.target.clone(),
            text: "confidential".into(),
            file: None,
            source: None,
            replaces: None,
        },
        || 100,
    )
    .unwrap();
    assert_eq!(read(&topic), Some(true));
    assert_eq!(read(&source(Kind::Field, "check:release")), Some(false));
    for (id, host) in [("1", "github.com"), ("2", "other.example.org")] {
        db.landing_register(
            &NewLanding {
                id,
                host: &state.host_id().0,
                repo: "org/tool",
                pr: id.parse().unwrap(),
                url: &format!("https://{host}/org/tool/pull/{id}"),
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: "{}",
                session: None,
            },
            100,
        )
        .unwrap();
        let mut s = source(Kind::Landing, &format!("org/tool#{id}"));
        s.test = Test::Eq;
        s.value = "checking".into();
        assert_eq!(read(&s), if id == "1" { Some(true) } else { None });
    }
}

// [missions.reads-only] Exercise the same HTTP/1 driver over two memory
// pipes. No DNS, trust store, network interface, or external credential.
#[tokio::test]
async fn a_get_sends_no_credentials_and_caps_the_body_without_following_redirects() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn exchange(source: &Source, status: &str, body: &[u8]) -> Reading {
        let (client, mut server) = tokio::io::duplex(80 * 1024);
        let serve = async move {
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(server.read_u8().await.unwrap());
                assert!(bytes.len() < 4096);
            }
            let request = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /health http/1.1\r\n"));
            assert!(request.contains("\r\nhost: status.example.com\r\n"));
            assert!(!request.contains("authorization") && !request.contains("cookie"));
            let headers = format!(
                "HTTP/1.1 {status}\r\nLocation: https://other.example/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            server.write_all(headers.as_bytes()).await.unwrap();
            server.write_all(body).await.unwrap();
            server.shutdown().await.unwrap();
        };
        let uri = http::endpoint(source).unwrap();
        tokio::join!(serve, http::exchange(source, &uri, client)).1
    }
    let mut s = source(Kind::Http, "https://status.example.com/health");
    assert_eq!(
        exchange(&s, "302 Found", b"").await.unwrap().matched,
        Some(false)
    );
    s.pointer = "/ready".into();
    let body = br#"{"ready":true,"detail":"confidential"}"#;
    assert!(exchange(&s, "302 Found", body).await.is_err());
    let yes = exchange(&s, "200 OK", body).await.unwrap();
    assert_eq!(yes.matched, Some(true));
    assert!(!format!("{yes:?}").contains("confidential"));
    let mut over = body.to_vec();
    over.resize(64 * 1024 + 1, b' ');
    assert!(exchange(&s, "200 OK", &over).await.is_err());
}

// [missions.reads-only]
#[cfg(unix)]
#[tokio::test]
async fn approved_script_gets_only_the_credential_free_proxy() {
    const FLAG: &str = "VAPOR_TEST_PROBE_PROXY";
    let Ok(mode) = std::env::var(FLAG) else {
        let temp = tempfile::tempdir().unwrap();
        for (mode, proxy) in [
            ("expected", "http://local.invalid:8123"),
            ("private", "http://name:secret@local.invalid:8123"),
        ] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", temp.path())
                .env(FLAG, mode)
                .env("HTTPS_PROXY", proxy)
                .env("no_proxy", "localhost,example.com")
                .env("OTHER_PRIVATE_VALUE", "unrelated")
                .args([
                    "--exact",
                    "missions::observe::tests::approved_script_gets_only_the_credential_free_proxy",
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{out:?}"
            );
        }
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let bytes = br#"test -z "$HOME$OTHER_PRIVATE_VALUE$VAPOR_TEST_PROBE_PROXY" &&
        test "$HTTPS_PROXY" = http://local.invalid:8123 &&
        test "$no_proxy" = localhost,example.com &&
        echo ready"#;
    fs::write(dir.path().join("check.sh"), bytes).unwrap();
    let mut s = source(Kind::Command, "check.sh");
    s.sha256 = digest(bytes);
    s.test = Test::Eq;
    s.value = "ready".into();
    let reading = crate::blocking::run(move || local::observe(dir.path(), &s))
        .await
        .unwrap();
    if mode == "expected" {
        let reading = reading.unwrap();
        assert_eq!(reading.matched, Some(true));
        assert!(!format!("{reading:?}").contains("local.invalid"));
    } else {
        let reason = reading.unwrap_err();
        assert!(reason.contains("proxy"));
        assert!(!reason.contains("secret"));
    }
}
