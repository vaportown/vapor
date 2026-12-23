// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep filesystem and process inspection off the terminal forwarding loop.

use super::{
    Checkpoint, Recovery, Server, file_matches, home, now, options, profile, profile_key, server,
    uuid,
};
use crate::swap::RunnerConfig;
use crate::trail::NativeSource;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};
use vapor_proto::{AccountId, AccountRecord, HostId, ProviderKind, SessionId};
use vapor_providers::rex_recovery::{Options, Replacement, Settings, reference};

/// The record this wrapper owns, for the thread that runs while a signal ends it.
static OWNED: OnceLock<(Recovery, SessionId)> = OnceLock::new();
/// The signal that is ending this wrapper. Zero while none is.
static ENDED: AtomicI32 = AtomicI32::new(0);

/// Marks this wrapper's record while `signal` ends it. The recorder thread can
/// save once more before the process exits, so that save carries the mark too.
fn ended_by(signal: i32) {
    ENDED.store(signal, Ordering::Relaxed);
    if let Some((store, session)) = OWNED.get() {
        let _ = store.ended_by_signal(session, std::process::id(), signal);
    }
}

/// Rex Program Resume Protocol. Only the wrapper owns the record, even
/// when its child uses the same terminal protocol.
fn report(id: Option<&str>, pid: u32, time: u64, key: &str) -> String {
    let mut body = format!("pid={pid}:time={time}:");
    if let Some(id) = id {
        body.push_str("argv=");
        body.push_str(
            &["vapor", "rex", "restore", id]
                .map(|word| STANDARD.encode(word))
                .join(","),
        );
    } else {
        body.push_str("clear=1");
    }
    let mac = Sha256::new()
        .chain_update(&body)
        .chain_update(b":")
        .chain_update(key)
        .finalize();
    format!("\x1b]7577;{body}:mac={mac:x}\x1b\\")
}

fn publish(out: &mut impl Write, id: Option<&str>) {
    if let Ok(key) = std::env::var("OSC7577_TOKEN") {
        let bytes = report(id, std::process::id(), now(), &key);
        let _ = out.write_all(bytes.as_bytes()).and_then(|_| out.flush());
    }
}

struct Owner {
    settings: Settings,
    session: SessionId,
    host: HostId,
    block: String,
    cwd: String,
    cwd_key: String,
    server: Option<Server>,
    moved: Option<(String, Replacement)>,
    earlier_terminal: Option<String>,
}

struct Client {
    child: u32,
    account: AccountId,
    provider: ProviderKind,
    profile: PathBuf,
    options: Options,
    claude: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Activity {
    working: bool,
    approved: bool,
}

enum Change {
    Client(u64, Option<Box<Client>>),
    Activity(Activity),
    Registered(vapor_proto::session_approval::Subject),
}

pub(crate) struct Recorder {
    previous_terminal: Option<String>,
    registered: bool,
    tx: mpsc::Sender<Change>,
    ready: mpsc::Receiver<(u64, u32, Option<String>)>,
    worker: std::thread::JoinHandle<()>,
    generation: u64,
    child: Option<u32>,
    sent: Option<String>,
    activity: Activity,
}

impl Recorder {
    pub(crate) fn start(config: &RunnerConfig, restored: Option<&Checkpoint>) -> Option<Self> {
        if config.mission_run_id.is_some()
            || config.private_mailbox
            || !std::io::stdout().is_terminal()
            || !std::io::stdin().is_terminal()
            || std::env::var_os("OSC7577_TOKEN").is_none_or(|v| v.is_empty())
            || std::env::var_os("VAPOR_SESSION_ID").is_some()
        {
            return None;
        }
        let block = super::super::RexEnv::detect().block?;
        let home = home()?;
        let store = Recovery::new(&home);
        let settings = store.settings()?;
        let mut owner = Owner {
            settings,
            session: config.session_id.clone(),
            host: vapor_providers::host_identity::load_host_id(&home)?,
            block,
            cwd: config.cwd.clone(),
            cwd_key: profile_key(Path::new(&config.cwd))?,
            server: None,
            moved: restored.and_then(|c| Some((c.conversation.clone(), c.replacement.clone()?))),
            earlier_terminal: None,
        };
        let _ = OWNED.set((store.clone(), owner.session.clone()));
        crate::host_tty::on_end_signal(ended_by);
        let (tx, rx) = mpsc::channel();
        let (notify, ready) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("vapor-rex".into())
            .spawn(move || {
                owner.server = server(&owner.block, None);
                record(owner, store, rx, notify);
            })
            .ok()?;
        Some(Self {
            previous_terminal: restored.and_then(|item| item.earlier_terminal.clone()),
            registered: false,
            tx,
            ready,
            worker,
            generation: 0,
            child: None,
            sent: None,
            activity: Activity::default(),
        })
    }

    pub(crate) fn follow(
        &mut self,
        config: &RunnerConfig,
        account: &AccountRecord,
        route: Option<&vapor_providers::mission_routing::ModelRoute>,
        child: Option<u32>,
        native: Option<&str>,
        out: &mut impl Write,
    ) {
        let client = (|| {
            Some(Box::new(Client {
                child: child?,
                account: account.id.clone(),
                provider: account.provider,
                profile: profile(account)?,
                options: options::capture(config, account.provider, route)?,
                claude: native.map(str::to_owned),
            }))
        })();
        self.generation = self.generation.wrapping_add(1);
        self.child = child;
        self.activity = Activity::default();
        while self.ready.try_recv().is_ok() {}
        if self.sent.take().is_some() {
            publish(out, None);
        }
        let _ = self.tx.send(Change::Client(self.generation, client));
    }

    /// Tell the daemon when the current client owns a new conversation.
    pub(crate) fn observe(
        &mut self,
        session: &SessionId,
        working: bool,
        approved: bool,
        registration: Option<&vapor_proto::session_approval::Subject>,
        out: &mut impl Write,
    ) -> Option<String> {
        // A quick reopen can keep the terminal's first record across
        // several wrappers. Only carry that ID after a fresh enrollment.
        if !self.registered
            && let Some(binding) = registration
        {
            self.registered = true;
            if binding.task_id.strip_prefix("session-") == Some(session.0.as_str())
                || self.previous_terminal.as_ref() == Some(&binding.task_id)
            {
                let _ = self.tx.send(Change::Registered(binding.clone()));
            }
        }
        let change = Activity { working, approved };
        if self.activity != change {
            self.activity = change;
            let _ = self.tx.send(Change::Activity(change));
        }
        let mut changed = None;
        while let Ok((client_gen, pid, id)) = self.ready.try_recv() {
            if client_gen == self.generation && self.child == Some(pid) && self.sent != id {
                publish(out, id.as_ref().map(|_| reference(session)).as_deref());
                self.sent.clone_from(&id);
                changed = id;
            }
        }
        changed
    }

    pub(crate) fn finish(self, out: &mut impl Write) {
        if self.sent.is_some() {
            publish(out, None);
        }
        drop(self.tx);
        let _ = self.worker.join();
    }
}

fn record(
    mut owner: Owner,
    store: Recovery,
    rx: mpsc::Receiver<Change>,
    ready: mpsc::Sender<(u64, u32, Option<String>)>,
) {
    let mut generation = 0u64;
    let mut active = None;
    let mut last: Option<Checkpoint> = None;
    let mut state = Activity::default();
    // Rex can publish the foreground process after the wrapper starts. An
    // activity update must neither defer the retry nor cause a probe per event.
    let mut probed = Instant::now();
    let mut retry = Duration::from_secs(2);
    loop {
        let mut delay = Duration::from_secs(if last.is_some() { 15 } else { 2 });
        if active.is_some() && owner.server.is_none() {
            delay = delay.min(retry.saturating_sub(probed.elapsed()));
        }
        match rx.recv_timeout(delay) {
            Ok(Change::Client(client_gen, client)) => {
                if last.take().is_some() {
                    let _ = store.clear(&owner.session);
                }
                generation = client_gen;
                active = client;
                state = Activity::default();
            }
            Ok(Change::Activity(activity)) => state = activity,
            Ok(Change::Registered(binding)) => {
                if binding.host_id == owner.host.0 && binding.session_id == owner.session.0 {
                    owner.earlier_terminal = Some(binding.task_id);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let Some(client) = &active else { continue };
        if owner.server.is_none() && probed.elapsed() >= retry {
            owner.server = server(&owner.block, None);
            probed = Instant::now();
            retry = (retry * 2).min(Duration::from_secs(60));
        }
        let mut next = checkpoint(&owner, client, state);
        if let (Some(prev), Some(item)) = (&last, &mut next)
            && item.saved.saturating_sub(prev.saved) < 60
        {
            item.saved = prev.saved;
        }
        if next == last {
            continue;
        }
        if let Some(item) = &next {
            if store.save(item).is_err() {
                break;
            }
            if let Some((conversation, previous)) = owner.moved.take()
                && previous.previous.is_some()
                && item.conversation == conversation
            {
                let _ = server(&owner.block, Some(&previous));
            }
        } else {
            let _ = store.clear(&owner.session);
        }
        let id = next.as_ref().map(|s| s.conversation.clone());
        if ready.send((generation, client.child, id)).is_err() {
            break;
        }
        last = next;
    }
    let _ = store.clear(&owner.session);
}

fn checkpoint(owner: &Owner, client: &Client, state: Activity) -> Option<Checkpoint> {
    let root = client.profile.canonicalize().ok()?;
    let profile_key = profile_key(&root)?;
    let (conversation, path) = if client.provider == ProviderKind::Antigravity {
        let id = presence(&root, vapor_os::process::writable_files(client.child)?)?;
        let file = root.join("conversations").join(format!("{id}.db"));
        (id, file)
    } else {
        let source = NativeSource {
            harness: client.account.0.clone(),
            pid: client.child,
            profile: root.clone(),
            bin: String::new(),
            cwd: owner.cwd.clone(),
            profile_key: profile_key.clone(),
            kind: client.provider,
            mission_run_id: None,
            explicit_id: client.claude.clone(),
        };
        source.receipt_source()?
    };
    let mut options = client.options.clone();
    if !state.approved {
        options.permissions = "off".into();
        options.native_review = false;
        options.launch_questions = false;
        options.retries = false;
        options.followup = false;
    }
    let item = Checkpoint {
        generation: owner.settings.generation.clone(),
        host: owner.host.clone(),
        session: owner.session.clone(),
        block: owner.block.clone(),
        server: owner.server.clone(),
        replacement: None,
        wrapper: std::process::id(),
        wrapper_birth: vapor_os::peer::process_birth(std::process::id())?,
        child: client.child,
        child_birth: vapor_os::peer::process_birth(client.child)?,
        saved: now(),
        cwd: owner.cwd.clone(),
        cwd_key: owner.cwd_key.clone(),
        account: client.account.clone(),
        provider: client.provider,
        profile_key,
        conversation,
        relative_file: path.strip_prefix(&root).ok()?.to_owned(),
        working: state.working && owner.settings.continue_work && options.retries,
        earlier_terminal: owner.earlier_terminal.clone(),
        ended_by_signal: Some(ENDED.load(Ordering::Relaxed)).filter(|signal| *signal != 0),
        options,
    };
    file_matches(&item, &root).then_some(item)
}

/// Antigravity can keep several databases open. Its own writable presence
/// lock names the foreground conversation, including while it is idle.
fn presence(root: &Path, files: Vec<PathBuf>) -> Option<String> {
    let dir = root.join("presence");
    let mut ids = files
        .iter()
        .filter(|p| p.parent() == Some(&dir) && p.extension().is_some_and(|e| e == "lock"))
        .filter_map(|p| p.file_stem()?.to_str())
        .filter(|id| uuid(id));
    let first = ids.next()?;
    ids.all(|id| id == first).then(|| first.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "12345678-aaaa-4bbb-8ccc-0123456789ab";

    #[test]
    fn reports_only_the_fixed_argv_and_can_clear_its_own_record() {
        assert_eq!(
            report(Some(ID), 22, 123, "fixture"),
            concat!(
                "\x1b]7577;pid=22:time=123:argv=dmFwb3I=,cmV4,cmVzdG9yZQ==,",
                "MTIzNDU2NzgtYWFhYS00YmJiLThjY2MtMDEyMzQ1Njc4OWFi:",
                "mac=d2205f235ddbb3229d021e2ba4880881f73cfefface5a3c4cfc3e9937afc9746\x1b\\"
            )
        );
        assert_eq!(
            report(None, 22, 123, "fixture"),
            concat!(
                "\x1b]7577;pid=22:time=123:clear=1:",
                "mac=c3e8f1992492468bbb9c43c67df7b6cadbfa65641fab6dcd1b53a487a78b697d\x1b\\"
            )
        );
    }

    #[test]
    fn a_signal_from_elsewhere_marks_the_record_this_wrapper_owns() {
        let home = tempfile::tempdir().unwrap();
        let store = Recovery::new(home.path());
        store.configure(Some(true)).unwrap();
        let item = Checkpoint {
            generation: store.settings().unwrap().generation,
            host: HostId("here".into()),
            session: SessionId("fixture".into()),
            block: "pane".into(),
            server: None,
            replacement: None,
            wrapper: std::process::id(),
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
            ended_by_signal: None,
            options: Options::default(),
        };
        store.save(&item).unwrap();
        OWNED
            .set((store.clone(), item.session.clone()))
            .ok()
            .unwrap();
        ended_by(15);
        // A save by the recorder thread before the process exits carries the mark.
        assert_eq!(ENDED.swap(0, Ordering::Relaxed), 15);
        let saved = store.get(&reference(&item.session)).unwrap();
        assert_eq!(saved.ended_by_signal, Some(15));
    }

    #[test]
    fn agy_may_open_many_databases_but_must_own_one_presence_lock() {
        let root = Path::new("/local");
        let mut files = vec![
            root.join(format!("conversations/{ID}.db")),
            root.join(format!("unrelated/{ID}.lock")),
            root.join("presence/not-an-id.lock"),
        ];
        assert!(presence(root, files.clone()).is_none());
        let held = root.join(format!("presence/{ID}.lock"));
        files.extend([held.clone(), held]);
        assert_eq!(presence(root, files.clone()).as_deref(), Some(ID));
        files.push(root.join("presence/12345678-aaaa-4bbb-8ccc-0123456789ac.lock"));
        assert!(presence(root, files).is_none());
    }
}
