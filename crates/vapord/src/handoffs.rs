// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Removes old handoff files. The next client reads its file right after a switch, and later
//! only the same session names it. The file holds the last lines of a terminal, and a copy of
//! the whole conversation lies beside it.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};
use std::{fs, io};

use serde::Deserialize;
use vapor_proto::{SessionId, TaskState, TranscriptWatermark};

use crate::state::DaemonState;

const KEEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// What decides whether a handoff goes.
#[derive(Deserialize)]
struct Handoff {
    session_id: SessionId,
    watermark: Option<TranscriptWatermark>,
}

/// Removes each handoff that is older than [`KEEP`] and belongs to no open session. One that
/// can't be read or removed stays, and the others still go.
pub(crate) fn prune(state: &DaemonState, now: SystemTime) -> Result<u64, String> {
    let home = state.effective_home_dir();
    // A daemon with a state of its own doesn't know the sessions that name these files.
    let shared = vapor_store::default_vapor_db_path(&home);
    if state.database_path().is_some_and(|own| own != shared) {
        return Ok(0);
    }
    let sessions = state.list_tasks();
    let open: HashSet<&SessionId> = sessions
        .iter()
        .filter(|task| !matches!(task.state, TaskState::Exited | TaskState::Failed))
        .filter_map(|task| task.session_id.as_ref())
        .collect();
    let dir = home.join(".local/state/vapor/handoffs");
    let files = match fs::read_dir(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        files => files.map_err(|e| e.to_string())?,
    };
    let (mut gone, mut failed) = (0, None);
    for file in files.flatten() {
        let name = file.file_name();
        // The person can keep files of their own here too.
        let Some(id) = name.to_str().and_then(handoff_id) else {
            continue;
        };
        match remove(&dir, id, &open, now) {
            Ok(removed) => gone += u64::from(removed),
            Err(e) => failed = Some(format!("{id}: {e}")),
        }
    }
    failed.map_or(Ok(gone), Err)
}

/// The ID in a name that Vapor gives to a handoff file.
fn handoff_id(name: &str) -> Option<&str> {
    let id = name.strip_suffix(".json")?;
    let digits = id.strip_prefix("handoff-")?;
    (digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

fn remove(dir: &Path, id: &str, open: &HashSet<&SessionId>, now: SystemTime) -> io::Result<bool> {
    let file = dir.join(format!("{id}.json"));
    let about = fs::symlink_metadata(&file)?;
    let age = now.duration_since(about.modified()?).unwrap_or_default();
    if !about.is_file() || age <= KEEP {
        return Ok(false);
    }
    let handoff: Handoff = serde_json::from_slice(&fs::read(&file)?)?;
    if open.contains(&handoff.session_id) {
        return Ok(false);
    }
    let copy = dir.join("staged-transcripts").join(id);
    if copy.try_exists()? {
        // A client removes conversations of its own. Then this copy can be the last one.
        let original = handoff.watermark.is_some_and(|original| {
            fs::metadata(&original.path).is_ok_and(|found| found.len() >= original.byte_len)
        });
        if !original {
            return Ok(false);
        }
        fs::remove_dir_all(copy)?;
    }
    fs::remove_file(file)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::missions::bench::task;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{AccountId, HandoffBundle, ProviderKind, TaskRecord};
    use vapor_providers::stage;

    struct Bed {
        home: crate::TempDir,
        state: DaemonState,
    }

    impl Bed {
        fn new() -> Self {
            let home = crate::TempDir::new("vapord-handoffs");
            let state = vapor_store::default_vapor_db_path(&home).with_file_name("pool.json");
            let state = DaemonState::new(RoutingPolicy::default(), Some(state), None)
                .with_home_dir(home.to_path_buf());
            Self { home, state }
        }

        fn dir(&self) -> PathBuf {
            self.home.join(".local/state/vapor/handoffs")
        }

        fn original(&self) -> PathBuf {
            self.home.join("talk.jsonl")
        }

        fn session(&self, state: TaskState) {
            self.state.hold_tasks().upsert(TaskRecord {
                session_id: Some(SessionId("s".into())),
                state,
                ..task("s")
            });
        }

        /// What the wrapper of the session leaves at a switch: the file, and the copy of the
        /// conversation.
        fn handoff(&self) -> [PathBuf; 2] {
            fs::write(self.original(), "a conversation").unwrap();
            let [source_account, target_account] = ["a", "b"].map(|id| AccountId(id.into()));
            let session_id = SessionId("s".into());
            let id = stage::generate_handoff_id(&session_id, &source_account, &target_account);
            let copy = self.dir().join("staged-transcripts").join(&id);
            stage::stage_file_atomic(&self.original(), &copy.join("talk.jsonl")).unwrap();
            let bundle = HandoffBundle {
                handoff_id: id,
                session_id,
                cwd: "/work".into(),
                source_provider: ProviderKind::Claude,
                source_account,
                target_provider: ProviderKind::Claude,
                target_account,
                active_prompt: None,
                recent_turns: vec![],
                last_final_answer_index: None,
                background_note: None,
                redacted_screen_tail: String::new(),
                staged_transcript_path: None,
                watermark: Some(stage::capture_watermark(&self.original()).unwrap()),
                continuation_prompt: String::new(),
            };
            [
                stage::write_handoff_json(&self.dir(), &bundle).unwrap(),
                copy,
            ]
        }

        /// How many handoffs go `days` after the file was written.
        fn prune(&self, file: &Path, days: u64) -> Result<u64, String> {
            let written = fs::metadata(file).unwrap().modified().unwrap();
            prune(
                &self.state,
                written + Duration::from_secs(days * 24 * 60 * 60),
            )
        }
    }

    #[test]
    fn a_handoff_goes_two_weeks_later_when_its_session_has_ended() {
        let bed = Bed::new();
        assert_eq!(prune(&bed.state, SystemTime::now()), Ok(0));
        let left = bed.handoff();
        bed.session(TaskState::Idle);
        assert_eq!(bed.prune(&left[0], 15), Ok(0));
        bed.session(TaskState::Exited);
        assert_eq!(bed.prune(&left[0], 13), Ok(0));
        assert!(left.iter().all(|path| path.exists()));

        assert_eq!(bed.prune(&left[0], 15), Ok(1));
        assert!(!left.iter().any(|path| path.exists()));
        assert!(bed.original().exists());
    }

    #[test]
    fn the_last_copy_of_a_conversation_stays() {
        let bed = Bed::new();
        let left = bed.handoff();
        fs::write(bed.original(), "cut").unwrap();
        assert_eq!(bed.prune(&left[0], 15), Ok(0));
        fs::remove_file(bed.original()).unwrap();
        assert_eq!(bed.prune(&left[0], 15), Ok(0));
        assert!(left.iter().all(|path| path.exists()));
    }

    #[test]
    fn a_second_daemon_with_another_state_or_none_removes_nothing() {
        let mut bed = Bed::new();
        let [file, _] = bed.handoff();
        // It shares the home folder, and doesn't know the sessions that name these files.
        for own in [Some(bed.home.join("second/pool.json")), None] {
            let second = DaemonState::load_or_new(RoutingPolicy::default(), own, None).unwrap();
            let second = second.with_home_dir(bed.home.to_path_buf());
            let first = std::mem::replace(&mut bed.state, second);
            assert_eq!(bed.prune(&file, 15), Ok(0));
            bed.state = first;
        }
        assert_eq!(bed.prune(&file, 15), Ok(1));
    }

    #[test]
    fn a_file_that_is_no_handoff_stays_and_holds_up_no_other() {
        let bed = Bed::new();
        let [file, _] = bed.handoff();
        let others = [
            "handoff-0123456789abcdef.json",
            "handoff-0123456789abcdef.txt",
            "handoff-manual-20261216.json",
            "notes.md",
        ]
        .map(|name| bed.dir().join(name));
        for other in &others {
            fs::write(other, "mine").unwrap();
        }
        let failed = bed.prune(&file, 15).unwrap_err();
        assert!(failed.starts_with("handoff-0123456789abcdef: "), "{failed}");
        assert!(!file.exists());
        assert!(others.iter().all(|path| path.exists()));
    }

    #[tokio::test(start_paused = true)]
    async fn the_running_daemon_removes_old_handoffs() {
        let bed = Bed::new();
        let [file, _] = bed.handoff();
        let written = fs::File::options().write(true).open(&file).unwrap();
        written.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        let running = crate::events_v2::spawn_retention(bed.state.clone());
        let gone = async {
            while file.exists() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let gone = tokio::time::timeout(Duration::from_secs(60), gone).await;
        running.abort();
        gone.expect("the handoff stayed");
    }
}
