// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::package::DesktopUpdate;
use crate::{Context, Override, consent, spool};
use serde_json::json;
use std::path::Path;

struct Fixture(Paths);

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("vapor-switch-{}", fsutil::uuid_v4()));
        Self(Paths {
            consent: dir.join("telemetry.json"),
            state_dir: dir.join("state"),
        })
    }

    fn recorder(&self, app: App, version: &'static str) -> Recorder {
        Recorder::new(
            Context {
                app,
                app_version: version,
                arch: "aarch64",
                channel: "stable",
                install_method: "script",
                os: "linux",
                os_version: "6.8".into(),
                build: "local",
            },
            self.0.clone(),
            vec![],
            false,
        )
    }

    fn cli(&self) -> Recorder {
        let cli = self.recorder(App::Cli, "1.0.0");
        cli.mark_notice_shown().unwrap();
        self.events();
        cli
    }

    fn events(&self) -> Vec<Value> {
        spool::take(&self.0.state_dir)
    }

    fn marker(&self) -> std::path::PathBuf {
        self.0.state_dir.join(RECEIPT)
    }

    fn brew(&self, version: &'static str) -> Recorder {
        let mut r = self.recorder(App::Daemon, version);
        r.context.install_method = "brew";
        r
    }

    fn desktop(&self, version: &'static str) -> Recorder {
        let mut r = self.recorder(App::Desktop, version);
        r.context.install_method = "unknown";
        r
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.consent.parent().unwrap());
    }
}

fn attempt(recorder: &Recorder) -> Attempt<'_> {
    Attempt::start(Some(recorder), UpdateMethod::Manual, "1.0.0", None)
}

fn switch(recorder: &Recorder) {
    attempt(recorder).applied("1.0.0", "2.0.0", "2.0.0+u9p1234");
}

const HELPER: &str = "/private/Synthetic.app/Contents/Helpers/vapor";

#[test]
fn brew_requires_a_newer_ready_daemon_from_the_same_formula() {
    let f = Fixture::new();
    f.cli();
    let one = Path::new("/private/Cellar/vapor/1.9.0/bin/vapord");
    let two = Path::new("/private/Cellar/vapor/1.10.0_1/bin/vapord");
    f.brew("1.9.0").brew_ready(one);
    f.brew("1.10.0").brew_ready(one);
    f.recorder(App::Daemon, "1.10.0").brew_ready(two);
    for bad in [
        "/private/Cellar/vapor/1.10.0/bin/vapor",
        "/private/homebrew/bin/vapord",
        "/private/Cellar/another/1.10.0/bin/vapord",
        "/private/Cellar/vapor/1.10.0_bad/bin/vapord",
    ] {
        f.brew("1.10.0").brew_ready(Path::new(bad));
    }
    assert!(f.events().is_empty());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let daemon = f.brew("1.10.0");
            scope.spawn(move || daemon.brew_ready(two));
        }
    });
    f.brew("1.9.0").brew_ready(one);
    f.brew("1.10.0").brew_ready(two);
    let events = f.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "update_applied");
    let props = &events[0]["properties"];
    assert_eq!(props["app"], "vapord");
    assert_eq!(props["method"], "brew");
    assert_eq!(props["from_version"], "1.9.0");
    assert_eq!(props["to_version"], "1.10.0");
    assert!(!props.to_string().contains("private"));
    f.brew("2.0.0")
        .brew_ready(Path::new("/other/Cellar/vapor/2.0.0/bin/vapord"));
    assert!(f.events().is_empty());
}

#[test]
fn sparkle_requires_a_newer_relaunch_at_the_same_bundle_with_a_matching_build() {
    for cause in [
        "match", "unknown", "aborted", "reset", "wrong", "other", "same",
    ] {
        let f = Fixture::new();
        f.cli();
        let old = f.desktop("1.0.0");
        let helper = Path::new(HELPER);
        old.desktop_update(helper, DesktopUpdate::Ready(78));
        if cause != "unknown" {
            old.desktop_update(helper, DesktopUpdate::Installing(98453621));
        }
        if cause == "aborted" {
            old.desktop_update(helper, DesktopUpdate::Aborted);
        }
        if cause == "reset" {
            f.0.change_consent(crate::Change::Reset { force: false })
                .unwrap();
        }
        assert!(f.events().is_empty());
        let new = f.desktop(if cause == "same" { "1.0.0" } else { "1.0.1" });
        let path = if cause == "other" {
            Path::new("/other/Synthetic.app/Contents/Helpers/vapor")
        } else {
            helper
        };
        let ready = DesktopUpdate::Ready(if cause == "wrong" { 79 } else { 98453621 });
        new.desktop_update(path, ready);
        new.desktop_update(path, DesktopUpdate::Ready(98453621));
        let events = f.events();
        if cause == "match" {
            assert_eq!(events.len(), 1);
            let props = &events[0]["properties"];
            assert_eq!(events[0]["event"], "update_applied");
            assert_eq!(props["app"], "vapor-desktop");
            assert_eq!(props["method"], "sparkle");
            assert_eq!(props["from_version"], "1.0.0");
            assert_eq!(props["to_version"], "1.0.1");
            assert!(!props.to_string().contains("98453621"));
            assert!(!props.to_string().contains("Synthetic"));
        } else {
            assert!(events.is_empty(), "{cause}");
        }
    }
}

#[test]
fn consent_changes_and_broken_storage_do_not_create_package_upgrades() {
    let f = Fixture::new();
    let one = Path::new("/private/Cellar/vapor/1.0.0/bin/vapord");
    let two = Path::new("/private/Cellar/vapor/2.0.0/bin/vapord");
    f.brew("1.0.0").brew_ready(one);
    assert!(!f.0.state_dir.exists());
    let cli = f.cli();
    let mut overridden = f.brew("1.0.0");
    overridden.overrides = vec![Override::DoNotTrack];
    overridden.brew_ready(one);
    let mut debug = f.brew("1.0.0");
    debug.debug = true;
    debug.brew_ready(one);
    f.brew("2.0.0").brew_ready(two);
    assert!(f.events().is_empty());
    let marker = f.0.state_dir.join("brew-ready.json");
    assert!(marker.is_file());
    let stale = f.brew("1.0.0");
    f.0.change_consent(crate::Change::Disable).unwrap();
    stale.brew_ready(one);
    assert!(!marker.exists());
    f.0.change_consent(crate::Change::Enable).unwrap();
    cli.store_remote_config(br#"{"enabled":false}"#);
    stale.brew_ready(one);
    assert!(!marker.exists());
    cli.store_remote_config(br#"{"enabled":true}"#);
    stale.brew_ready(one);
    let bytes = std::fs::read(&marker).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private"));
    std::fs::write(&marker, &bytes[..bytes.len() - 1]).unwrap();
    f.brew("2.0.0").brew_ready(two);
    assert!(f.events().is_empty());
}

// spec[verify telemetry.event.allowlist] spec[verify telemetry.event.never-content]
#[test]
fn after_restart_only_the_matching_daemon_confirms_once() {
    let fixture = Fixture::new();
    let cli = fixture.cli();
    switch(&cli);
    let pending = Pending::load(&fixture.0).unwrap();
    let receipt = std::fs::read_to_string(fixture.marker()).unwrap();
    assert!(!receipt.contains("u9p1234"));
    let events = fixture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "update_lifecycle");
    assert_eq!(events[0]["properties"]["to_version"], "unknown");
    assert_eq!(events[0]["properties"]["result"], "started");
    assert_eq!(events[1]["event"], "update_applied");
    assert_eq!(events[1]["properties"]["to_version"], "2.0.0");

    for (app, version, name) in [
        (App::Cli, "2.0.0", "2.0.0+u9p1234"),
        (App::Daemon, "1.0.0", "2.0.0+u9p1234"),
        (App::Daemon, "2.0.0", "2.0.0+u9p9999"),
    ] {
        fixture.recorder(app, version).update_ready(name);
    }
    assert!(fixture.events().is_empty());
    assert!(fixture.marker().is_file());

    std::thread::scope(|scope| {
        for _ in 0..3 {
            let daemon = fixture.recorder(App::Daemon, "2.0.0");
            scope.spawn(move || daemon.update_ready("2.0.0+u9p1234"));
        }
    });
    let confirmed = fixture.events();
    assert_eq!(confirmed.len(), 1);
    let ready = &confirmed[0];
    assert_eq!(ready["event"], "update_lifecycle");
    let props = &ready["properties"];
    assert_eq!(props["app"], "vapord");
    assert_eq!(props["stage"], "restart");
    assert_eq!(props["result"], "ready");
    assert_eq!(props["method"], "manual");
    assert_eq!(props["from_version"], "1.0.0");
    assert_eq!(props["to_version"], "2.0.0");
    assert_eq!(ready["distinct_id"], events[0]["distinct_id"]);
    assert!(!ready.to_string().contains("u9p1234"));
    assert!(!ready.to_string().contains(&pending.release));
    assert!(!fixture.marker().exists());
}

#[test]
fn cancellation_and_failure_leave_the_previous_switch_pending() {
    let fixture = Fixture::new();
    let cli = fixture.cli();
    switch(&cli);
    let saved = std::fs::read(fixture.marker()).unwrap();
    fixture.events();
    attempt(&cli).canceled();
    drop(Attempt::start(
        Some(&cli),
        UpdateMethod::Auto,
        "/tmp/private",
        Some("name@example.test"),
    ));
    let events = fixture.events();
    assert_eq!(events.len(), 4);
    for (event, result) in events
        .iter()
        .zip(["started", "canceled", "started", "failed"])
    {
        assert_eq!(event["properties"]["result"], result);
        assert_eq!(event["properties"]["to_version"], "unknown");
    }
    assert_eq!(events[3]["properties"]["from_version"], "unknown");
    assert_eq!(std::fs::read(fixture.marker()).unwrap(), saved);

    // An interrupted process leaves only a start.
    let interrupted = std::panic::catch_unwind(|| {
        let _underway = attempt(&cli);
        panic!("interrupted download");
    });
    assert!(interrupted.is_err());
    assert_eq!(fixture.events().len(), 1);
    assert_eq!(std::fs::read(fixture.marker()).unwrap(), saved);
}

#[test]
fn rollback_supersedes_the_forward_switch_before_confirmation() {
    let fixture = Fixture::new();
    let cli = fixture.cli();
    switch(&cli);
    fixture.events();
    Attempt::start(Some(&cli), UpdateMethod::Rollback, "2.0.0", None)
        .applied("2.0.0", "1.0.0", "1.0.0");
    fixture
        .recorder(App::Daemon, "2.0.0")
        .update_ready("2.0.0+u9p1234");
    fixture.recorder(App::Daemon, "1.0.0").update_ready("1.0.0");
    let events = fixture.events();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["properties"]["method"], "rollback");
    assert_eq!(events[1]["properties"]["result"], "superseded");
    assert_eq!(events[1]["properties"]["method"], "manual");
    assert_eq!(events[2]["event"], "update_applied");
    assert_eq!(events[3]["properties"]["method"], "rollback");
    assert_eq!(events[3]["properties"]["result"], "ready");
    assert_eq!(events[3]["properties"]["to_version"], "1.0.0");
}

// spec[verify telemetry.consent.notice-first] spec[verify telemetry.consent.opt-out]
// spec[verify telemetry.identity.re-enable-rotates]
#[test]
fn no_switch_can_cross_an_identity_change_or_start_without_consent() {
    let fixture = Fixture::new();
    let cli = fixture.recorder(App::Cli, "1.0.0");
    switch(&cli);
    assert!(!fixture.marker().exists());
    assert!(fixture.events().is_empty());
    let cli = fixture.cli();
    let daemon = fixture.recorder(App::Daemon, "2.0.0");
    let underway = attempt(&cli);
    assert_eq!(fixture.events().len(), 1);
    consent::disable(&fixture.0.consent).unwrap();
    consent::enable(&fixture.0.consent).unwrap();
    underway.applied("1.0.0", "2.0.0", "2.0.0");
    assert!(!fixture.marker().exists());
    assert!(fixture.events().is_empty());
    switch(&cli);
    assert!(fixture.marker().exists());
    fixture.events();
    consent::reset(&fixture.0.consent, false).unwrap();
    daemon.update_ready("2.0.0+u9p1234");
    assert!(fixture.events().is_empty());
    assert!(!fixture.marker().exists());

    for (overrides, debug) in [(vec![Override::DoNotTrack], false), (vec![], true)] {
        let local = Recorder::new(cli.context.clone(), fixture.0.clone(), overrides, debug);
        switch(&local);
        assert!(fixture.events().is_empty());
        assert!(!fixture.marker().exists());
    }
    let underway = attempt(&cli);
    fixture.events();
    daemon.store_remote_config(br#"{"enabled":false}"#);
    underway.applied("1.0.0", "2.0.0", "2.0.0");
    assert!(fixture.events().is_empty());
    assert!(!fixture.marker().exists());
}

#[test]
fn interrupted_or_invalid_receipts_cannot_authorize_an_event() {
    let fixture = Fixture::new();
    switch(&fixture.cli());
    fixture.events();
    let path = fixture.marker();
    let original = std::fs::read(&path).unwrap();
    let daemon = fixture.recorder(App::Daemon, "2.0.0");
    let mut invalid: Value = serde_json::from_slice(&original).unwrap();
    invalid["change"]["from_version"] = json!("1.0.0-private@example.test");
    for corrupt in [
        original[..original.len() - 1].to_vec(),
        [original.clone(), vec![b' '; 512]].concat(),
        serde_json::to_vec(&invalid).unwrap(),
        b"{}".to_vec(),
    ] {
        fsutil::write_private_atomic(&path, &corrupt).unwrap();
        daemon.update_ready("2.0.0+u9p1234");
        assert!(fixture.events().is_empty());
        assert!(!path.exists());
    }
    let elsewhere = path.with_extension("elsewhere");
    fsutil::write_private_atomic(&elsewhere, &original).unwrap();
    vapor_os::update::symlink(&elsewhere, &path).unwrap();
    daemon.update_ready("2.0.0+u9p1234");
    assert_eq!(std::fs::read(elsewhere).unwrap(), original);
    assert!(fixture.events().is_empty());
}

#[test]
fn late_confirmation_expires_once() {
    let fixture = Fixture::new();
    switch(&fixture.cli());
    fixture.events();
    let mut pending = Pending::load(&fixture.0).unwrap();
    pending.installed_at = 1;
    fsutil::write_private_atomic(&fixture.marker(), &serde_json::to_vec(&pending).unwrap())
        .unwrap();
    for _ in 0..2 {
        fixture
            .recorder(App::Daemon, "2.0.0")
            .update_ready("2.0.0+u9p1234");
    }
    let events = fixture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["properties"]["result"], "expired");
}

// Check the Rust decision at the time and identity boundaries represented
// by the generation, folder, version, and expiry states in UpdateTelemetry.
#[test]
fn only_the_matching_release_within_the_window_can_be_ready() {
    let pending = Pending {
        install_id: "same".into(),
        change: Change::new(UpdateMethod::Auto, "1.0.0", "2.0.0"),
        installed_at: 1,
        release: fsutil::salted_sha256("same", "build"),
    };
    for id in ["same", "rotated"] {
        for now in [0, 1, WINDOW, WINDOW + 1, u64::MAX] {
            for version in ["2.0.0", "1.0.0"] {
                for release in ["build", "rebuild"] {
                    let observed = Observation::Serving { version, release };
                    let expected = match (id, now, version, release) {
                        ("same", 1..=WINDOW, "2.0.0", "build") => Decision::Finish(Outcome::Ready),
                        ("same", 1..=WINDOW, _, _) => Decision::Keep,
                        ("same", 1.., _, _) => Decision::Finish(Outcome::Expired),
                        _ => Decision::Discard,
                    };
                    assert_eq!(pending.decide(id, now, observed), expected);
                }
            }
        }
    }
}
