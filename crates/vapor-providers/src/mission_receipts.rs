// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private host files join a wrapper's verified transcript identity to one Mission pass.
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vapor_os::private_file::{self, Create};
use vapor_proto::LeaseToken;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Source {
    pub harness: String,
    pub id: String,
    pub path: PathBuf,
}

pub fn run_dir(home: &Path, run: &str) -> io::Result<PathBuf> {
    if !run
        .strip_prefix("mission-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Mission pass ID",
        ));
    }
    Ok(home.join(".local/state/vapor/mission-runs").join(run))
}

fn private_directory(path: &Path) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || private_file::is_private(&metadata) != Some(true) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Mission pass directory must be private",
        ));
    }
    Ok(())
}

/// Publish a fully written immutable file. Power loss cannot leave half a receipt.
pub(crate) fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing receipt directory"))?;
    private_directory(parent)?;
    let temporary = parent.join(format!(".write-{:032x}", rand::random::<u128>()));
    let mut file = private_file::open(&temporary, Create::New)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::hard_link(&temporary, path)?;
        File::open(parent)?.sync_all()
    })();
    let _ = fs::remove_file(temporary);
    result
}

pub fn prepare(home: &Path, run: &str) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    private_file::create_dir(&dir, true)?;
    let token = format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    );
    match publish(&dir.join("capability"), token.as_bytes()) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => capability(home, run).map(drop),
        result => result,
    }
}

pub fn capability(home: &Path, run: &str) -> io::Result<String> {
    let path = run_dir(home, run)?.join("capability");
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() != 64 || private_file::is_private(&meta) != Some(true) {
        return Err(io::Error::other("invalid Mission pass capability file"));
    }
    fs::read_to_string(path)
}

pub fn checkpointed(home: &Path, run: &str) -> bool {
    run_dir(home, run).is_ok_and(|d| d.join("checkpoint").is_file())
}

fn mark(path: &Path) -> io::Result<()> {
    if path.is_file() {
        return Ok(());
    }
    match publish(path, b"1") {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

pub fn mark_checkpoint(home: &Path, run: &str) -> io::Result<()> {
    mark(&run_dir(home, run)?.join("checkpoint"))
}

/// Only the wrapper that claimed this pass can act on its stop request.
pub fn request_fuel_stop(home: &Path, run: &str) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    if completion(&dir)?.is_some() {
        return Ok(());
    }
    let Claim::Owner(owner) = claim(&dir)? else {
        return Err(io::Error::other("no active Mission wrapper"));
    };
    let bytes = format!("{run}/{owner}");
    let path = dir.join("fuel-stop");
    match publish(&path, bytes.as_bytes()) {
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fuel_stop_requested(home, run, owner) =>
        {
            Ok(())
        }
        result => result,
    }
}

pub fn fuel_stop_requested(home: &Path, run: &str, pid: u32) -> bool {
    let Ok(dir) = run_dir(home, run) else {
        return false;
    };
    if !dir.join("fuel-stop").is_file() {
        return false;
    }
    stop_marker_matches(&dir, run, pid)
        && claim(&dir).ok() == Some(Claim::Owner(pid))
        && matches!(completion(&dir), Ok(None))
}

/// A request remains visible in history after exit. It cannot authorize a
/// signal or prove that the wrapper saw it. Never return the marker contents.
pub fn recorded_fuel_stop(home: &Path, run: &str) -> bool {
    let Ok(dir) = run_dir(home, run) else {
        return false;
    };
    if !dir.join("fuel-stop").is_file() {
        return false;
    }
    let Ok(Claim::Owner(pid)) = claim(&dir) else {
        return false;
    };
    stop_marker_matches(&dir, run, pid)
}

fn stop_marker_matches(dir: &Path, run: &str, pid: u32) -> bool {
    let expected = format!("{run}/{pid}");
    read_marker_bounded(dir, "fuel-stop", expected.len())
        .is_ok_and(|marker| marker.as_deref() == Some(expected.as_bytes()))
}

fn segment(dir: &Path, token: LeaseToken) -> PathBuf {
    dir.join(format!("segment-{}", token.0))
}

pub fn start_segment(home: &Path, run: &str, token: LeaseToken) -> io::Result<()> {
    mark(&segment(&run_dir(home, run)?, token))
}

// spec[impl mission.fuel.stop]
/// Require a transcript before the child can run. Only a definite failure
/// to start the child cancels that requirement. An interruption, or an
/// error after spawn, leaves the segment in the pass.
pub fn spawn_segment<T>(
    home: &Path,
    run: &str,
    token: LeaseToken,
    spawn: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let dir = run_dir(home, run)?;
    let path = segment(&dir, token);
    // A repeated lease cannot take ownership of an earlier launch.
    publish(&path, b"1")?;
    let child = spawn();
    if child.is_err() {
        fs::remove_file(path)?;
        File::open(dir)?.sync_all()?;
    }
    child
}

pub fn observe(home: &Path, run: &str, token: LeaseToken, source: &Source) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    let path = dir.join(format!("source-{}", token.0));
    let bytes = serde_json::to_vec(source)?;
    if let Ok(previous) = fs::read(&path) {
        if previous != bytes {
            mark(&dir.join("ambiguous"))?;
        }
        return Ok(());
    }
    match publish(&path, &bytes) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read(path)? != bytes {
                mark(&dir.join("ambiguous"))?;
            }
            Ok(())
        }
        result => result,
    }
}

pub fn sources(home: &Path, run: &str) -> io::Result<Option<Vec<(LeaseToken, Source)>>> {
    let dir = run_dir(home, run)?;
    if dir.join("ambiguous").exists() {
        return Ok(None);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|n| n.strip_prefix("segment-")) else {
            continue;
        };
        let path = dir.join(format!("source-{token}"));
        let Ok(token) = token.parse::<u64>() else {
            return Ok(None);
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return Ok(None);
        };
        if !meta.is_file() || meta.len() > 16384 || result.len() >= 128 {
            return Ok(None);
        }
        result.push((LeaseToken(token), serde_json::from_slice(&fs::read(path)?)?));
    }
    Ok((!result.is_empty()).then_some(result))
}

pub fn claim_wrapper(home: &Path, run: &str, pid: u32) -> io::Result<()> {
    validate_pid(pid)?;
    publish(
        &run_dir(home, run)?.join("wrapper"),
        pid.to_string().as_bytes(),
    )
}

const FENCED: &[u8] = b"fenced-before-start";

// is_alive reports an impossible process number as absent. Never let a bad
// claim count as evidence that the wrapper died.
fn validate_pid(pid: u32) -> io::Result<u32> {
    if pid == 0 || i32::try_from(pid).is_err() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(pid)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Claim {
    Vacant,
    Fenced,
    Owner(u32),
}

fn parse_claim(bytes: &[u8]) -> io::Result<Claim> {
    if bytes == FENCED {
        return Ok(Claim::Fenced);
    }
    let pid = std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|pid| pid.to_string().as_bytes() == bytes)
        .ok_or(io::ErrorKind::InvalidData)?;
    validate_pid(pid).map(Claim::Owner)
}

fn read_marker(dir: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    read_marker_bounded(dir, name, FENCED.len())
}

fn read_marker_bounded(dir: &Path, name: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
    // The configured root may be an alias. The pass and its marker may not.
    let (root, pass) = dir
        .parent()
        .zip(dir.file_name())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let file = match private_file::open_regular_below(root, &Path::new(pass).join(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !private_file::owned_private_regular(&file)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Keep one extra byte to reject a prefix.
    let mut bytes = Vec::with_capacity(limit + 1);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn claim(dir: &Path) -> io::Result<Claim> {
    match read_marker(dir, "wrapper")? {
        Some(bytes) => parse_claim(&bytes),
        None => Ok(Claim::Vacant),
    }
}

pub fn wrapper_claimed(home: &Path, run: &str) -> io::Result<bool> {
    Ok(matches!(claim(&run_dir(home, run)?)?, Claim::Owner(_)))
}

/// Win the same immutable gate as /context, or recognize an earlier recovery
/// that won it and crashed before refunding SQLite. A recorded PID, including
/// a dead or reused one, always belongs to the original wrapper.
pub fn fence_unstarted_wrapper(home: &Path, run: &str) -> io::Result<bool> {
    let dir = run_dir(home, run)?;
    match claim(&dir)? {
        Claim::Fenced => return Ok(true),
        Claim::Owner(_) => return Ok(false),
        Claim::Vacant => {}
    }
    match publish(&dir.join("wrapper"), FENCED) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(claim(&dir)? == Claim::Fenced),
        Err(err) => Err(err),
    }
}

pub fn finish_wrapper(home: &Path, run: &str, pid: u32, success: bool) -> io::Result<()> {
    let dir = run_dir(home, run)?;
    if claim(&dir)? != Claim::Owner(pid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Mission pass has another wrapper",
        ));
    }
    publish(
        &dir.join("finished"),
        if success { b"ok" } else { b"failed" },
    )
}

fn completion(dir: &Path) -> io::Result<Option<bool>> {
    match read_marker(dir, "finished")?.as_deref() {
        None => Ok(None),
        Some(b"ok") => Ok(Some(true)),
        Some(b"failed") => Ok(Some(false)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

pub fn finished(home: &Path, run: &str) -> Option<bool> {
    completion(&run_dir(home, run).ok()?).ok()?
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WrapperState {
    Unclaimed,
    InFlight,
    Finished,
}

/// Only the owning host can observe its wrapper. A different program may
/// occupy the same terminal or PID. A live or unknown PID keeps the claim.
// spec[impl mission.supervision.lost-observed]
pub fn reconcile_wrapper(home: &Path, run: &str) -> io::Result<WrapperState> {
    let dir = run_dir(home, run)?;
    if completion(&dir)?.is_some() {
        return Ok(WrapperState::Finished);
    }
    let Claim::Owner(pid) = claim(&dir)? else {
        return Ok(WrapperState::Unclaimed);
    };
    if vapor_os::process::is_alive(pid) != Some(false) {
        return Ok(WrapperState::InFlight);
    }
    // Remember the observed failure across a host crash or later PID reuse.
    // The wrapper may have published its own outcome immediately before exit.
    match finish_wrapper(home, run, pid, false) {
        Ok(()) => Ok(WrapperState::Finished),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && completion(&dir)?.is_some() => {
            Ok(WrapperState::Finished)
        }
        Err(e) => Err(e),
    }
}

pub fn record_rex(home: &Path, run: &str, session: &str, block: &str) -> io::Result<()> {
    publish(
        &run_dir(home, run)?.join("rex"),
        &serde_json::to_vec(&(session, block))?,
    )
}

pub fn rex_identity(home: &Path, run: &str) -> Option<(String, String)> {
    serde_json::from_slice(&fs::read(run_dir(home, run).ok()?.join("rex")).ok()?).ok()
}

/// Fence the one checkpoint reminder outside the mutable database. A restored
/// older database cannot reserve a second reminder for this pass.
pub fn claim_checkpoint_reminder(
    home: &Path,
    run: &str,
    pid: u32,
    exchange: &str,
    ended_at_ms: u64,
) -> io::Result<bool> {
    let dir = run_dir(home, run)?;
    if claim(&dir)? != Claim::Owner(pid)
        || dir.join("checkpoint").try_exists()?
        || dir.join("finished").try_exists()?
    {
        return Ok(false);
    }
    let receipt = serde_json::to_vec(&(exchange, ended_at_ms))?;
    match publish(&dir.join("checkpoint-reminder"), &receipt) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn checkpoint_reminder_submitted(home: &Path, run: &str) -> io::Result<()> {
    mark(&run_dir(home, run)?.join("checkpoint-reminder-submitted"))
}

/// Reports the local handoff separately from the eventual checkpoint outcome.
pub fn checkpoint_reminder_state(home: &Path, run: &str) -> Option<&'static str> {
    let dir = run_dir(home, run).ok()?;
    private_file::open_regular_below(&dir, Path::new("checkpoint-reminder")).ok()?;
    if private_file::open_regular_below(&dir, Path::new("checkpoint-reminder-submitted")).is_ok() {
        Some("submitted")
    } else {
        Some("delivery_unconfirmed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_claim_has_one_encoding(pid in 1..=i32::MAX as u32, bytes in prop::collection::vec(any::<u8>(), 0..40)) {
            let canonical = pid.to_string();
            prop_assert_eq!(parse_claim(canonical.as_bytes()).unwrap(), Claim::Owner(pid));
            match parse_claim(&bytes) {
                Ok(Claim::Owner(n)) => {
                    prop_assert!((1..=i32::MAX as u32).contains(&n));
                    prop_assert_eq!(n.to_string().into_bytes(), bytes);
                }
                Ok(Claim::Fenced) => prop_assert_eq!(bytes, FENCED),
                Ok(Claim::Vacant) => prop_assert!(false),
                Err(_) => {}
            }
        }
    }

    // spec[verify mission.supervision.lost-observed]
    #[test]
    fn recovery_preserves_the_first_outcome_and_refuses_broken_claims() {
        let home =
            std::env::temp_dir().join(format!("vapor-recovery-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        prepare(&home, run).unwrap();
        let pid = std::process::id();
        assert_eq!(
            reconcile_wrapper(&home, run).unwrap(),
            WrapperState::Unclaimed
        );
        claim_wrapper(&home, run, pid).unwrap();
        assert_eq!(
            reconcile_wrapper(&home, run).unwrap(),
            WrapperState::InFlight
        );
        assert_eq!(finished(&home, run), None);
        finish_wrapper(&home, run, pid, true).unwrap();
        assert_eq!(
            reconcile_wrapper(&home, run).unwrap(),
            WrapperState::Finished
        );
        assert_eq!(finished(&home, run), Some(true));
        for (n, bad) in [
            "",
            "0",
            "-1",
            "+1",
            "00042",
            "4294967295",
            "3\n",
            "fenced-before-startx",
        ]
        .iter()
        .enumerate()
        {
            let id = format!("mission-{n:032x}");
            prepare(&home, &id).unwrap();
            let dir = run_dir(&home, &id).unwrap();
            publish(&dir.join("wrapper"), bad.as_bytes()).unwrap();
            assert!(reconcile_wrapper(&home, &id).is_err());
            assert!(fence_unstarted_wrapper(&home, &id).is_err());
            assert!(!dir.join("finished").exists());
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn an_alias_cannot_borrow_another_pass_or_complete_it() {
        let home =
            std::env::temp_dir().join(format!("vapor-alias-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        let alias = "mission-00000000000000000000000000000001";
        prepare(&home, run).unwrap();
        claim_wrapper(&home, run, i32::MAX as u32).unwrap();
        let dir = run_dir(&home, run).unwrap();
        vapor_os::update::symlink(&dir, &run_dir(&home, alias).unwrap()).unwrap();
        let result = reconcile_wrapper(&home, alias);
        let wrote = dir.join("finished").exists();
        fs::remove_dir_all(&home).unwrap();
        assert!(result.is_err() && !wrote);
    }

    // spec[verify mission.fuel.stop]
    #[test]
    fn only_a_definite_spawn_failure_can_release_its_own_segment() {
        let home =
            std::env::temp_dir().join(format!("vapor-segments-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        prepare(&home, run).unwrap();
        let current = || sources(&home, run).unwrap();
        let first = LeaseToken(1);
        let source = Source {
            harness: "claude".into(),
            id: "first".into(),
            path: home.join("first.jsonl"),
        };
        spawn_segment(&home, run, first, || Ok(())).unwrap();
        observe(&home, run, first, &source).unwrap();
        let failed = spawn_segment(&home, run, LeaseToken(2), || {
            assert!(current().is_none());
            Err::<(), _>(io::ErrorKind::NotFound.into())
        });
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(current(), Some(vec![(first, source)]));

        let third = LeaseToken(3);
        spawn_segment(&home, run, third, || Ok(())).unwrap();
        // Assembly can fail even after the child starts. A repeat launch
        // must neither run a second child nor erase the missing source.
        let repeated = spawn_segment::<()>(&home, run, third, || panic!("duplicate spawn"));
        assert_eq!(repeated.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(current().is_none());
        observe(
            &home,
            run,
            third,
            &Source {
                harness: "claude".into(),
                id: "third".into(),
                path: home.join("third.jsonl"),
            },
        )
        .unwrap();
        assert_eq!(current().unwrap().len(), 2);

        let interrupted = std::panic::catch_unwind(|| {
            let _ = spawn_segment::<()>(&home, run, LeaseToken(4), || panic!("interrupted"));
        });
        assert!(interrupted.is_err());
        assert!(current().is_none());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn invalid_process_numbers_cannot_claim_a_pass() {
        let home =
            std::env::temp_dir().join(format!("vapor-claim-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        prepare(&home, run).unwrap();
        let invalid = [0, u32::MAX].map(|pid| claim_wrapper(&home, run, pid).is_err());
        fs::remove_dir_all(home).unwrap();
        assert_eq!(invalid, [true, true]);
    }

    // spec[verify mission.fuel.stop]
    #[test]
    fn a_fuel_stop_obeys_the_same_claim_as_wrapper_recovery() {
        let home = std::env::temp_dir().join(format!("vapor-stop-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        let other = "mission-fedcba9876543210fedcba9876543210";
        prepare(&home, run).unwrap();
        prepare(&home, other).unwrap();
        assert!(fence_unstarted_wrapper(&home, run).unwrap());
        assert!(request_fuel_stop(&home, run).is_err());
        let dir = run_dir(&home, other).unwrap();
        publish(&dir.join("wrapper"), u32::MAX.to_string().as_bytes()).unwrap();
        assert!(wrapper_claimed(&home, other).is_err());
        let result = request_fuel_stop(&home, other);
        let accepted = fuel_stop_requested(&home, other, u32::MAX);
        fs::remove_dir_all(home).unwrap();
        assert!(result.is_err());
        assert!(!accepted);
    }

    // spec[verify mission.fuel.stop]
    #[test]
    fn a_fuel_stop_only_reaches_the_wrapper_of_the_overdrawn_pass() {
        let home = std::env::temp_dir().join(format!("vapor-stop-{:032x}", rand::random::<u128>()));
        let run = "mission-0123456789abcdef0123456789abcdef";
        let other = "mission-fedcba9876543210fedcba9876543210";
        prepare(&home, run).unwrap();
        prepare(&home, other).unwrap();
        claim_wrapper(&home, run, 101).unwrap();
        claim_wrapper(&home, other, 101).unwrap();
        assert!(!fuel_stop_requested(&home, run, 101));
        request_fuel_stop(&home, run).unwrap();
        request_fuel_stop(&home, run).unwrap();
        assert!(fuel_stop_requested(&home, run, 101));
        assert!(!fuel_stop_requested(&home, run, 102));
        assert!(!fuel_stop_requested(&home, other, 101));
        let marker = fs::read(run_dir(&home, run).unwrap().join("fuel-stop")).unwrap();
        publish(&run_dir(&home, other).unwrap().join("fuel-stop"), &marker).unwrap();
        assert!(!fuel_stop_requested(&home, other, 101));
        assert!(request_fuel_stop(&home, other).is_err());
        finish_wrapper(&home, run, 101, false).unwrap();
        assert!(!fuel_stop_requested(&home, run, 101));
        assert!(recorded_fuel_stop(&home, run));
        assert!(!recorded_fuel_stop(&home, other));
        let dir = run_dir(&home, run).unwrap();
        fs::write(dir.join("wrapper"), b"102").unwrap();
        assert!(!recorded_fuel_stop(&home, run));
        fs::write(dir.join("wrapper"), b"101").unwrap();
        let path = dir.join("fuel-stop");
        fs::write(&path, [marker.as_slice(), b"!"].concat()).unwrap();
        assert!(!recorded_fuel_stop(&home, run));
        let saved = dir.join("previous");
        fs::rename(&path, &saved).unwrap();
        fs::write(&saved, &marker).unwrap();
        match vapor_os::update::symlink(&saved, &path) {
            Ok(()) => assert!(!recorded_fuel_stop(&home, run)),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::Unsupported),
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_the_same_live_pass_can_claim_one_reminder_and_publish_its_write_state() {
        let home = std::env::temp_dir().join(format!(
            "vapor-mission-reminder-{:032x}",
            rand::random::<u128>()
        ));
        let run = "mission-0123456789abcdef0123456789abcdef";
        prepare(&home, run).unwrap();
        let pid = std::process::id();
        claim_wrapper(&home, run, pid).unwrap();
        let claim = |owner| {
            claim_checkpoint_reminder(&home, run, owner, "e_0123456789abcdef01234567", 4).unwrap()
        };
        assert!(!claim(pid + 1));
        assert!(checkpoint_reminder_state(&home, run).is_none());
        assert!(claim(pid));
        assert_eq!(
            checkpoint_reminder_state(&home, run),
            Some("delivery_unconfirmed")
        );
        assert!(!claim(pid));
        checkpoint_reminder_submitted(&home, run).unwrap();
        assert_eq!(checkpoint_reminder_state(&home, run), Some("submitted"));
        let dir = run_dir(&home, run).unwrap();
        fs::remove_file(dir.join("checkpoint-reminder")).unwrap();
        mark_checkpoint(&home, run).unwrap();
        assert!(!claim(pid));
        fs::remove_dir_all(home).unwrap();
    }
}
