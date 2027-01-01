// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A local, single-use reference for a Rex terminal. A synced session, a
//! transcript, and a terminal's saved command cannot grant a restart alone.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vapor_os::private_file::{self, Create};
use vapor_proto::{
    AccountId, HostId, LOST_FACET, NATIVE_SESSION_FACET, ProviderKind, RESUME_FACET, SessionId,
    TaskRecord, TaskState,
};

use crate::trail::{random_conversation_id, uuid};

pub const FEATURE: &str = "local-rex-recovery-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub generation: String,
    pub continue_work: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub host_id: String,
    pub instance_id: String,
}

impl Server {
    pub fn restarted_from(&self, old: &Self) -> bool {
        self.host_id == old.host_id && self.instance_id != old.instance_id
    }
}

#[derive(Debug, Deserialize)]
pub struct Pane {
    pub session: String,
    pub window: Option<String>,
    pub foreground: Option<u32>,
    pub idle_shell: bool,
}

#[derive(Debug, Deserialize)]
pub struct View {
    pub server: Server,
    started: Option<String>,
    pub pane: Option<Pane>,
    missing: bool,
}

impl View {
    pub fn age(&self, now: u64) -> u64 {
        self.started
            .as_deref()
            .and_then(crate::antigravity::parse_rfc3339_to_unix_secs)
            .map_or(0, |start| now.saturating_sub(start))
    }

    /// A timeout, partial reply, or ambiguous label cannot prove a pane closed.
    pub fn inspect(binary: &Path, block: &str) -> Option<Self> {
        let args = serde_json::json!({ "block": block });
        let start = std::time::Instant::now();
        let out = vapor_os::command_output::capture_with_input(
            std::process::Command::new(binary)
                .env_remove("OSC7577_TOKEN")
                .env_remove("REX_BLOCK")
                .env_remove("REX_SESSION")
                .env_remove("REX_WINDOW")
                .args([
                    "--autostart=false",
                    "--timeout=2s",
                    "do",
                    "-e",
                    include_str!("rex_recovery.lua"),
                    "--args",
                    "-",
                    "--json",
                ]),
            &serde_json::to_vec(&args).ok()?,
            64 * 1024,
            || start.elapsed() > std::time::Duration::from_secs(3),
        )
        .ok()?;
        out.status
            .success()
            .then(|| Self::parse(&out.stdout))
            .flatten()
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let view: Self = serde_json::from_slice(bytes).ok()?;
        (uuid(&view.server.host_id)
            && uuid(&view.server.instance_id)
            && view.missing == view.pane.is_none()
            && view
                .pane
                .as_ref()
                .is_none_or(|p| vapor_proto::dispatch::usable_launch_id(&p.session)))
        .then_some(view)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub generation: String,
    pub host: HostId,
    pub session: SessionId,
    pub block: String,
    pub server: Option<Server>,
    /// Always empty. A service of 0.7 compares the whole record, and may have kept a second tab
    /// here.
    pub replacement: Option<serde_json::Value>,
    pub wrapper: u32,
    pub wrapper_birth: String,
    pub child: u32,
    pub child_birth: String,
    pub saved: u64,
    pub cwd: String,
    pub cwd_key: String,
    pub account: AccountId,
    pub provider: ProviderKind,
    pub profile_key: String,
    pub conversation: String,
    pub relative_file: PathBuf,
    pub working: bool,
    /// An enrolled terminal on a service that discards its lost session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier_terminal: Option<String>,
    pub options: Options,
}

/// The process Rex started presents only the reference and its new identity.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub reference: String,
    pub session: SessionId,
    pub pid: u32,
    pub block: String,
    pub digest: String,
}

/// Only these settings survive. A saved prompt, program, arbitrary flag, or
/// environment variable must never become input to the next client.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub sandbox: Option<String>,
    pub approval: Option<String>,
    pub mode: Option<String>,
    pub permissions: String,
    pub native_review: bool,
    pub launch_questions: bool,
    pub retries: bool,
    pub followup: bool,
    pub primer: bool,
}

impl Options {
    /// Turning off automatic actions never grants permission to copy a conversation.
    pub fn turn_off_approvals(&mut self) {
        self.permissions = if self.permissions.starts_with("no-copy:") {
            "no-copy:off".into()
        } else {
            "off".into()
        };
        self.native_review = false;
        self.launch_questions = false;
        self.retries = false;
        self.followup = false;
    }
}

/// The UUID is a lookup key, never a credential. Deriving it from the local
/// session lets the reaper find one file without walking a directory.
pub fn reference(session: &SessionId) -> String {
    let hex = format!("{:x}", Sha256::digest(session.0.as_bytes()));
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

pub fn eligible(task: &TaskRecord, item: &Checkpoint) -> bool {
    item.matches(task)
        && task.state != TaskState::Exited
        && (task.state != TaskState::Failed || task.facets.contains_key(LOST_FACET))
        && task
            .facets
            .get(NATIVE_SESSION_FACET)
            .is_none_or(|id| item.names(id))
}

pub fn competing(other: &TaskRecord, item: &Checkpoint, owner: &str) -> bool {
    if other.id == owner || other.host_id.as_ref().is_some_and(|id| id != &item.host) {
        return false;
    }
    let live = !matches!(other.state, TaskState::Failed | TaskState::Exited);
    let same_pane = other.rex_block.as_ref() == Some(&item.block);
    (same_pane && (live || other.created_at_secs > item.saved))
        || other
            .facets
            .get(RESUME_FACET)
            .is_some_and(|r| r["from"] == owner)
        || (live
            && (other.provider == item.provider
                || other.conversation_provider() == Some(item.provider))
            && other
                .facets
                .get(NATIVE_SESSION_FACET)
                .is_some_and(|id| id["id"] == item.conversation))
}

impl Checkpoint {
    /// Only Rex restoring the original pane on a new instance can supply a
    /// missing registration.
    pub fn after_upgrade(&self, block: &str, server: &Server) -> bool {
        self.earlier_terminal
            .as_deref()
            .and_then(|id| id.strip_prefix("session-"))
            .is_some_and(vapor_proto::dispatch::usable_launch_id)
            && self.block == block
            && self
                .server
                .as_ref()
                .is_some_and(|old| server.restarted_from(old))
    }

    /// Rex brings a session back in its own pane.
    pub fn admits(&self, block: &str, server: &Server) -> bool {
        let same_host = |old: &Server| old.host_id == server.host_id;
        block == self.block && self.server.as_ref().is_none_or(same_host)
    }

    fn names(&self, native: &serde_json::Value) -> bool {
        native["id"] == self.conversation
            && native["account_id"] == self.account.0
            && native["provider"] == self.provider.as_str()
    }

    // The wrapper can already be on a new login. Only a checkpoint
    // for the exact saved conversation with automatic actions off
    // may bring back a different login.
    fn previous_login(&self, task: &TaskRecord) -> bool {
        task.account_id.is_some()
            && !self.working
            && matches!(self.options.permissions.as_str(), "off" | "no-copy:off")
            && !self.options.native_review
            && !self.options.launch_questions
            && !self.options.retries
            && !self.options.followup
            && task
                .facets
                .get(NATIVE_SESSION_FACET)
                .is_some_and(|id| self.names(id))
    }

    pub fn matches(&self, task: &TaskRecord) -> bool {
        task.session_id.as_ref() == Some(&self.session)
            && task.host_id.as_ref() == Some(&self.host)
            && task.pid == Some(self.wrapper)
            && task.rex_block.as_ref() == Some(&self.block)
            && ((task.account_id.as_ref() == Some(&self.account) && task.provider == self.provider)
                || self.previous_login(task))
            && task.cwd == self.cwd
            && !task.facets.contains_key("vapor.trigger")
            && !task.facets.contains_key("vapor.mission")
            && !task.id.starts_with("mission-")
    }

    pub fn digest(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).expect("checkpoint JSON"))
        )
    }

    pub fn processes_gone(&self) -> bool {
        [
            (self.wrapper, &self.wrapper_birth),
            (self.child, &self.child_birth),
        ]
        .into_iter()
        .all(|(pid, birth)| {
            !birth.is_empty()
                && pid > 0
                && pid <= i32::MAX as u32
                && match vapor_os::process::is_alive(pid) {
                    Some(false) => true,
                    Some(true) => {
                        vapor_os::peer::process_birth(pid).is_some_and(|current| current != *birth)
                    }
                    None => false,
                }
        })
    }
}

/// What a wrapper leaves beside its record when a signal other than a hangup ends it. Rex closes
/// a pane with a hangup, so the person didn't close this one. It is a file of its own, because
/// earlier releases read the record too.
#[derive(Debug, Serialize, Deserialize)]
struct Ended {
    wrapper: u32,
    wrapper_birth: String,
    signal: i32,
}

fn ended_name(id: &str) -> String {
    format!("{id}.ended")
}

#[derive(Clone)]
pub struct Recovery(PathBuf);

impl Recovery {
    pub fn new(home: &Path) -> Self {
        Self(home.join(".local/state/vapor/rex-recovery"))
    }

    fn directory(&self) -> io::Result<()> {
        let meta = self.0.symlink_metadata()?;
        if !meta.is_dir() || private_file::is_private(&meta) != Some(true) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.directory().ok()?;
        let file = private_file::open_regular_below(&self.0, Path::new(name)).ok()?;
        if !private_file::owned_private_regular(&file).ok()? {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(16385).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 16384 {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    fn replace(&self, name: &str, value: &impl Serialize) -> io::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() > 16384 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let tmp = self.0.join(format!(".write-{}", random_conversation_id()));
        let mut file = private_file::open(&tmp, Create::New)?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, self.0.join(name))?;
            File::open(&self.0)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn settings(&self) -> Option<Settings> {
        self.read::<Settings>("enabled")
            .filter(|s| uuid(&s.generation))
    }

    /// The person turned recovery off since, so a record of this generation can't be used any
    /// more. A setting that can't be read says nothing about that.
    pub fn revoked(&self, generation: &str) -> bool {
        match self.settings() {
            Some(settings) => settings.generation != generation,
            None => matches!(self.0.join("enabled").try_exists(), Ok(false)),
        }
    }

    pub fn configure(&self, enable: Option<bool>) -> io::Result<()> {
        private_file::create_dir(&self.0, true)?;
        self.directory()?;
        let _lock = private_file::lock(&self.0.join("lock"))?;
        if let Some(continue_work) = enable {
            let generation = self
                .settings()
                .map(|s| s.generation)
                .unwrap_or_else(random_conversation_id);
            self.replace(
                "enabled",
                &Settings {
                    generation,
                    continue_work,
                },
            )
        } else {
            match fs::remove_file(self.0.join("enabled")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result.and_then(|_| File::open(&self.0)?.sync_all()),
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<Checkpoint> {
        if !uuid(id) {
            return None;
        }
        let settings = self.settings()?;
        let item: Checkpoint = self.read(id)?;
        (item.generation == settings.generation
            && id == reference(&item.session)
            && uuid(&item.conversation)
            && !item.block.is_empty()
            && Path::new(&item.cwd).is_absolute())
        .then_some(item)
    }

    pub fn save(&self, item: &Checkpoint) -> io::Result<()> {
        self.directory()?;
        let _lock = private_file::lock(&self.0.join("lock"))?;
        if self
            .settings()
            .is_none_or(|s| s.generation != item.generation)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.replace(&reference(&item.session), item)
    }

    /// Only the wrapper that the record names may say that a signal ended it.
    pub fn ended_by_signal(
        &self,
        session: &SessionId,
        wrapper: u32,
        signal: i32,
    ) -> io::Result<()> {
        self.directory()?;
        let _lock = private_file::lock(&self.0.join("lock"))?;
        let id = reference(session);
        let item = self
            .get(&id)
            .filter(|item| item.wrapper == wrapper)
            .ok_or(io::ErrorKind::NotFound)?;
        self.replace(
            &ended_name(&id),
            &Ended {
                wrapper,
                wrapper_birth: item.wrapper_birth,
                signal,
            },
        )
    }

    /// The signal that ended the wrapper of this record, if it left a mark. The mark of an
    /// earlier wrapper says nothing about this one.
    pub fn signal_that_ended(&self, item: &Checkpoint) -> Option<i32> {
        self.read::<Ended>(&ended_name(&reference(&item.session)))
            .filter(|mark| mark.wrapper == item.wrapper && mark.wrapper_birth == item.wrapper_birth)
            .map(|mark| mark.signal)
    }

    /// Removes the record of a wrapper that is done with it. One that a signal is ending keeps
    /// its record, which brings the session back.
    pub fn clear_own(&self, session: &SessionId, wrapper: u32) -> io::Result<()> {
        self.directory()?;
        let _lock = private_file::lock(&self.0.join("lock"))?;
        if self
            .get(&reference(session))
            .is_some_and(|item| item.wrapper == wrapper && self.signal_that_ended(&item).is_some())
        {
            return Ok(());
        }
        self.remove(session)
    }

    fn remove(&self, session: &SessionId) -> io::Result<()> {
        let id = reference(session);
        // The mark goes first. Without its record it would stay for ever.
        match fs::remove_file(self.0.join(ended_name(&id))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        fs::remove_file(self.0.join(id))?;
        File::open(&self.0)?.sync_all()
    }

    /// A crash after this point must not replay a turn that may have started.
    pub fn consume(&self, expected: &Checkpoint) -> io::Result<Settings> {
        self.directory()?;
        let _lock = private_file::lock(&self.0.join("lock"))?;
        if self.get(&reference(&expected.session)).as_ref() != Some(expected) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let settings = self.settings().ok_or(io::ErrorKind::PermissionDenied)?;
        self.remove(&expected.session)?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_usage::test_dir;
    use proptest::prelude::*;

    const ID: &str = "12345678-aaaa-4bbb-8ccc-0123456789ab";

    fn example(files: &Recovery) -> Checkpoint {
        files.configure(Some(true)).unwrap();
        Checkpoint {
            generation: files.settings().unwrap().generation,
            host: HostId("here".into()),
            session: SessionId("fixture".into()),
            block: "pane".into(),
            server: Some(Server {
                host_id: ID.into(),
                instance_id: ID.into(),
            }),
            replacement: None,
            wrapper: 1,
            wrapper_birth: "first".into(),
            child: 2,
            child_birth: "second".into(),
            saved: 10,
            cwd: "/work".into(),
            cwd_key: "folder".into(),
            account: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            profile_key: "profile".into(),
            conversation: ID.into(),
            relative_file: PathBuf::from(format!("projects/-work/{ID}.jsonl")),
            working: true,
            earlier_terminal: None,
            options: Options::default(),
        }
    }

    #[test]
    fn only_the_recorded_wrapper_marks_its_record_as_ended_by_a_signal() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let item = example(&files);
        files.save(&item).unwrap();
        let key = reference(&item.session);
        assert!(files.ended_by_signal(&item.session, 9, 15).is_err());
        assert_eq!(files.signal_that_ended(&item), None);
        files.ended_by_signal(&item.session, 1, 15).unwrap();
        assert_eq!(files.signal_that_ended(&item), Some(15));
        // Earlier releases read the record, and a later one may say more in the mark.
        let folder = dir.join(".local/state/vapor/rex-recovery");
        let record = fs::read(folder.join(&key)).unwrap();
        assert_eq!(record, serde_json::to_vec(&item).unwrap());
        let mut mark: serde_json::Value = files.read(&ended_name(&key)).unwrap();
        mark["by"] = 7.into();
        files.replace(&ended_name(&key), &mark).unwrap();
        assert_eq!(files.signal_that_ended(&item), Some(15));
        // A later save by the same wrapper keeps the mark.
        files.save(&item).unwrap();
        assert_eq!(files.signal_that_ended(&item), Some(15));
        // A wrapper started later for the same session is not the one that was ended.
        let later = Checkpoint {
            wrapper: 7,
            wrapper_birth: "later".into(),
            ..item.clone()
        };
        assert_eq!(files.signal_that_ended(&later), None);
        let reused = Checkpoint {
            wrapper_birth: "later".into(),
            ..item.clone()
        };
        assert_eq!(files.signal_that_ended(&reused), None);
    }

    #[test]
    fn a_wrapper_that_a_signal_is_ending_keeps_its_record_and_removal_takes_the_mark() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let item = example(&files);
        let key = reference(&item.session);
        let folder = dir.join(".local/state/vapor/rex-recovery");
        // Without a mark the wrapper clears its record as before.
        files.save(&item).unwrap();
        files.clear_own(&item.session, 1).unwrap();
        assert_eq!(files.get(&key), None);
        // With one, the record stays, also for the wrapper's last clear on its way out.
        files.save(&item).unwrap();
        files.ended_by_signal(&item.session, 1, 15).unwrap();
        files.clear_own(&item.session, 1).unwrap();
        assert_eq!(files.get(&key), Some(item.clone()));
        assert_eq!(files.signal_that_ended(&item), Some(15));
        // The session that reopens it consumes the record, and the mark goes with it.
        files.consume(&item).unwrap();
        assert_eq!(files.get(&key), None);
        assert!(!folder.join(format!("{key}.ended")).exists());
        // A mark never outlives its record, so none is written without one.
        assert!(files.ended_by_signal(&item.session, 1, 15).is_err());
        assert!(!folder.join(format!("{key}.ended")).exists());
    }

    #[test]
    fn a_missing_registration_needs_the_earlier_host_and_the_same_restored_pane() {
        let dir = test_dir();
        let mut item = example(&Recovery::new(&dir));
        let old = item.server.clone().unwrap();
        let next = Server {
            host_id: old.host_id.clone(),
            instance_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(),
        };
        assert!(!item.after_upgrade("pane", &next));
        item.earlier_terminal = Some("dispatch-fixture".into());
        assert!(!item.after_upgrade("pane", &next));
        item.earlier_terminal = Some("session-fixture".into());
        assert!(item.after_upgrade("pane", &next));
        assert!(!item.after_upgrade("other", &next));
        assert!(!item.after_upgrade("pane", &old));
        assert!(!item.after_upgrade(
            "pane",
            &Server {
                host_id: "other".into(),
                ..next.clone()
            }
        ));
        item.server = None;
        assert!(!item.after_upgrade("pane", &next));
    }

    #[test]
    fn only_one_claim_survives_a_lost_reply_and_restart() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let item = example(&files);
        let id = reference(&item.session);
        assert!(uuid(&id) && !id.contains("fixture"));
        files.save(&item).unwrap();
        let waiting = std::sync::Barrier::new(2);
        let count = std::thread::scope(|scope| {
            let claim = || {
                waiting.wait();
                Recovery::new(&dir).consume(&item).is_ok()
            };
            let first = scope.spawn(claim);
            let second = scope.spawn(claim);
            usize::from(first.join().unwrap()) + usize::from(second.join().unwrap())
        });
        assert_eq!(count, 1);
        assert!(Recovery::new(&dir).get(&id).is_none());
    }

    #[test]
    fn a_session_comes_back_only_in_its_own_pane_on_the_same_computer() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let mut item = example(&files);
        let same = item.server.clone().unwrap();
        let restarted = Server {
            instance_id: random_conversation_id(),
            ..same.clone()
        };
        let other = Server {
            host_id: random_conversation_id(),
            ..same.clone()
        };
        assert!(item.admits("pane", &same) && item.admits("pane", &restarted));
        assert!(!item.admits("other", &same) && !item.admits("pane", &other));
        // An earlier release may have written down a second tab, which Vapor doesn't open now.
        item.replacement = Some(serde_json::json!({"server": same, "title": "Recovered"}));
        files.save(&item).unwrap();
        assert_eq!(files.get(&reference(&item.session)), Some(item));
    }

    #[test]
    fn off_revokes_an_outstanding_reference_even_after_opt_in() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let item = example(&files);
        files.save(&item).unwrap();
        let id = reference(&item.session);
        files.configure(Some(false)).unwrap();
        assert!(!files.settings().unwrap().continue_work);
        assert_eq!(files.get(&id), Some(item.clone()));
        assert!(!files.revoked(&item.generation));
        files.configure(None).unwrap();
        assert!(files.get(&id).is_none());
        assert!(files.revoked(&item.generation));
        files.configure(Some(true)).unwrap();
        assert!(files.revoked(&item.generation));
        assert!(files.save(&item).is_err());
        assert!(files.get(&id).is_none());
        assert!(files.consume(&item).is_err());
    }

    #[test]
    fn a_corrupt_oversized_or_misnamed_file_cannot_grant_a_launch() {
        let dir = test_dir();
        let files = Recovery::new(&dir);
        let mut item = example(&files);
        let id = reference(&item.session);
        files.save(&item).unwrap();
        assert!(files.get("../enabled").is_none());
        assert!(files.get("enabled").is_none());
        files.replace(ID, &item).unwrap();
        assert!(files.get(ID).is_none());
        let old = item.clone();
        item.working = false;
        files.save(&item).unwrap();
        assert!(files.consume(&old).is_err());
        assert_eq!(files.get(&id), Some(item.clone()));
        let path = files.0.join(&id);
        let mut bogus = serde_json::to_value(&item).unwrap();
        bogus["command"] = "ignored".into();
        for bad in [
            serde_json::to_vec(&bogus).unwrap(),
            vec![b' '; 16_385],
            b"{".to_vec(),
        ] {
            fs::write(&path, bad).unwrap();
            assert!(files.get(&id).is_none());
        }
    }

    #[test]
    fn a_manual_resume_closed_session_or_different_owner_blocks_recovery() {
        let dir = test_dir();
        let item = example(&Recovery::new(&dir));
        let mut task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"original","host_id":item.host, "session_id":item.session,
            "provider":item.provider,"account_id":item.account,"pid":item.wrapper,
            "rex_session":"project","rex_block":item.block,"cwd":item.cwd,
            "title":"work","project":"project","prompt":"","headline":"",
            "created_at_secs":2,"updated_at_secs":10,"state":"working"
        }))
        .unwrap();
        assert!(eligible(&task, &item));
        assert!(!competing(&task, &item, "original"));
        task.state = TaskState::Exited;
        assert!(!eligible(&task, &item));
        task.state = TaskState::Failed;
        assert!(!eligible(&task, &item));
        task.facets
            .insert(LOST_FACET.into(), serde_json::json!({"at":20}));
        assert!(eligible(&task, &item));
        task.account_id = Some(AccountId("unrelated".into()));
        assert!(!eligible(&task, &item));
        let mut saved = item.clone();
        saved.working = false;
        saved.options.turn_off_approvals();
        let mut switched = task.clone();
        switched.provider = ProviderKind::Codex;
        switched.account_id = Some(AccountId("codex:b".into()));
        assert!(!eligible(&switched, &saved));
        switched.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({"id":item.conversation,"provider":item.provider,"account_id":item.account}),
        );
        assert!(eligible(&switched, &saved));
        assert!(!eligible(&switched, &item));
        let mut other = switched.clone();
        other.state = TaskState::Working;
        other.rex_block = Some("elsewhere".into());
        assert!(competing(&other, &saved, "another"));
        for field in ["id", "provider", "account_id"] {
            let mut wrong = switched.clone();
            wrong.facets.get_mut(NATIVE_SESSION_FACET).unwrap()[field] = "another".into();
            assert!(!eligible(&wrong, &saved));
        }
        let mut wrong = saved.clone();
        wrong.options.retries = true;
        assert!(!eligible(&switched, &wrong));
        for field in ["host", "wrapper", "block", "cwd", "session"] {
            let mut wrong = serde_json::to_value(&saved).unwrap();
            wrong[field] = if field == "wrapper" {
                33.into()
            } else {
                "other".into()
            };
            assert!(!eligible(
                &switched,
                &serde_json::from_value(wrong).unwrap()
            ));
        }
        task.id = "different".into();
        task.state = TaskState::Working;
        assert!(competing(&task, &item, "original"));
        task.rex_block = Some("elsewhere".into());
        assert!(!competing(&task, &item, "original"));
        task.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({"id":item.conversation}),
        );
        assert!(competing(&task, &item, "original"));
        task.state = TaskState::Exited;
        task.facets
            .insert(RESUME_FACET.into(), serde_json::json!({"from":"original"}));
        assert!(competing(&task, &item, "original"));
    }

    #[test]
    fn a_live_or_unknown_process_blocks_reopening() {
        let dir = test_dir();
        let mut item = example(&Recovery::new(&dir));
        let pid = std::process::id();
        item.wrapper = pid;
        item.wrapper_birth = vapor_os::peer::process_birth(pid).unwrap();
        item.child = pid;
        item.child_birth = "prior".into();
        assert!(!item.processes_gone());
        std::mem::swap(&mut item.wrapper_birth, &mut item.child_birth);
        assert!(!item.processes_gone());
        item.child_birth.clear();
        assert!(!item.processes_gone());
        item.child_birth = "prior".into();
        assert!(item.processes_gone());
    }

    proptest! {
        #[test]
        fn missing_needs_a_complete_reply(host in ".{0,44}", arbitrary in prop::collection::vec(any::<u8>(),0..128)) {
            let _ = View::parse(&arbitrary);
            let data = serde_json::json!({"server":{"host_id":host, "instance_id":ID}, "missing":true});
            prop_assert_eq!(View::parse(&serde_json::to_vec(&data).unwrap()).is_some(), uuid(&host));
            let incomplete = serde_json::json!({"server":{"host_id":ID, "instance_id":ID}, "missing":false});
            prop_assert!(View::parse(&serde_json::to_vec(&incomplete).unwrap()).is_none());
        }
    }
}
