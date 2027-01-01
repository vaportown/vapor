// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep filesystem and process inspection off the terminal forwarding loop.

use super::{
    Checkpoint, Recovery, Server, file_matches, home, now, options, profile, profile_key, server,
};
use crate::swap::RunnerConfig;
use crate::swap::running::Kept;
use crate::trail::{NativeSource, antigravity_presence};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use vapor_proto::{AccountId, AccountRecord, HostId, ProviderKind, SessionId};
use vapor_providers::rex_recovery::{Options, Settings, reference};

/// Removes this wrapper's record, unless a signal from elsewhere is ending the wrapper.
fn clear(store: &Recovery, session: &SessionId) {
    let _ = store.clear_own(session, std::process::id());
}

fn retire_inherited(store: &Recovery, session: &SessionId, block: &str) {
    let pid = std::process::id();
    if let Some(item) = store.get(&reference(session))
        && item.session == *session
        && item.block == block
        && item.wrapper == pid
        && vapor_os::peer::process_birth(pid).as_ref() == Some(&item.wrapper_birth)
    {
        // Consume compares the entire checkpoint again under its file lock.
        let _ = store.consume(&item);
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
    earlier_terminal: Option<String>,
}

struct Client {
    child: u32,
    account: AccountId,
    provider: ProviderKind,
    profile: PathBuf,
    options: Options,
    explicit_id: Option<String>,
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
    /// The session ended in order.
    Over,
}

pub(crate) struct Recorder {
    previous_terminal: Option<String>,
    registered: bool,
    tx: mpsc::Sender<Change>,
    ready: mpsc::Receiver<(u64, u32, String)>,
    worker: std::thread::JoinHandle<()>,
    generation: u64,
    child: Option<u32>,
    sent: Option<String>,
    activity: Activity,
}

impl Recorder {
    fn block() -> Option<String> {
        if !std::io::stdout().is_terminal()
            || !std::io::stdin().is_terminal()
            || std::env::var_os("OSC7577_TOKEN").is_none_or(|v| v.is_empty())
            || std::env::var_os("VAPOR_SESSION_ID").is_some()
        {
            return None;
        }
        super::super::RexEnv::detect().block
    }

    /// [missions.recover] A release handover replaces the wrapper in place.
    /// Rex still has the command published by the previous release under our PID.
    pub(crate) fn withdraw_mission(session: &SessionId, out: &mut impl Write) {
        let Some(block) = Self::block() else { return };
        publish(out, None);
        if let Some(home) = home() {
            let session = session.clone();
            let _ = std::thread::Builder::new()
                .name("vapor-rex".into())
                .spawn(move || {
                    retire_inherited(&Recovery::new(&home), &session, &block);
                });
        }
    }

    pub(crate) fn start(config: &RunnerConfig, restored: Option<&Checkpoint>) -> Option<Self> {
        let block = Self::block()?;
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
            earlier_terminal: None,
        };
        let (marks, session) = (store.clone(), owner.session.clone());
        crate::host_tty::on_end_signal(move |signal| {
            let _ = marks.ended_by_signal(&session, std::process::id(), signal);
        });
        let (tx, rx) = mpsc::channel();
        let (notify, ready) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("vapor-rex".into())
            .spawn(move || {
                owner.server = server(&owner.block);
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
        used: Option<&Kept>,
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
                options: options::capture(config, account.provider, &account.id, used)?,
                explicit_id: native.map(str::to_owned),
            }))
        })();
        self.generation = self.generation.wrapping_add(1);
        self.child = child;
        self.activity = Activity::default();
        while self.ready.try_recv().is_ok() {}
        // A replacement uses the same Rex reference. Keep it published
        // while the recorder checks the new conversation.
        if client.is_none() && self.sent.take().is_some() {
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
            let id = Some(id);
            if client_gen == self.generation && self.child == Some(pid) && self.sent != id {
                publish(out, Some(&reference(session)));
                self.sent.clone_from(&id);
                changed = id;
            }
        }
        changed
    }

    /// The client ended, and the wrapper is about to say so. Without this call, for example when
    /// the terminal is gone, the record stays.
    pub(crate) fn finish(self, out: &mut impl Write) {
        if self.sent.is_some() {
            publish(out, None);
        }
        let _ = self.tx.send(Change::Over);
        let _ = self.worker.join();
    }
}

/// Keeps the record of the session. It goes when the session ended in order. In every other case
/// the daemon opens the session again from it, unless the person closed the pane. When a newer
/// one can't be written, for example on a full disk, the last one stays, unless the person has
/// switched Vapor's approvals off since.
fn record(
    mut owner: Owner,
    store: Recovery,
    rx: mpsc::Receiver<Change>,
    ready: mpsc::Sender<(u64, u32, String)>,
) {
    let mut generation = 0u64;
    let mut active = None;
    let mut last: Option<Checkpoint> = None;
    let mut state = Activity::default();
    // Rex can publish the foreground process after the wrapper starts. An
    // activity update must neither defer the retry nor cause a probe per event.
    let mut probed = Instant::now();
    let mut retry = Duration::from_secs(2);
    let mut unwritten = Duration::ZERO;
    loop {
        let mut delay = Duration::from_secs(if last.is_some() { 15 } else { 2 }).max(unwritten);
        if active.is_some() && owner.server.is_none() {
            delay = delay.min(retry.saturating_sub(probed.elapsed()));
        }
        let change = rx.recv_timeout(delay);
        if crate::host_tty::ending() {
            return;
        }
        match change {
            Ok(Change::Client(client_gen, client)) => {
                if let Some(prior) = &mut last {
                    // Keep the last usable conversation until its successor
                    // has a record. Never resume work or reuse approvals from
                    // the old client. Both current processes must exit first.
                    let kept = client.as_ref().and_then(|client| {
                        prior.child = client.child;
                        prior.child_birth = vapor_os::peer::process_birth(client.child)?;
                        prior.working = false;
                        prior.options.turn_off_approvals();
                        store.save(prior).ok()
                    });
                    if kept.is_none() {
                        last = None;
                        clear(&store, &owner.session);
                    }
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
            Ok(Change::Over) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let Some(client) = &active else { continue };
        if owner.server.is_none() && probed.elapsed() >= retry {
            owner.server = server(&owner.block);
            probed = Instant::now();
            retry = (retry * 2).min(Duration::from_secs(60));
        }
        // The client can be gone, or between two conversations. The last one is still the best.
        let Some(mut next) = checkpoint(&owner, client, state) else {
            continue;
        };
        if generation > 1
            && last.as_ref().is_none_or(|old| {
                old.account != next.account || old.conversation != next.conversation
            })
            && !crate::swap::saved_turn(
                next.provider,
                &client.profile,
                Some(&next.relative_file),
                &next.conversation,
            )
        {
            continue;
        }
        if let Some(prev) = &last
            && next.saved.saturating_sub(prev.saved) < 60
        {
            next.saved = prev.saved;
        }
        if last.as_ref() == Some(&next) {
            continue;
        }
        if store.save(&next).is_err() {
            if store.revoked(&next.generation) {
                break;
            }
            let wider = |last: &mut Checkpoint| !state.approved && last.options != next.options;
            if last.take_if(wider).is_some() {
                clear(&store, &owner.session);
            }
            unwritten = (unwritten * 2).clamp(Duration::from_secs(2), Duration::from_secs(60));
            continue;
        }
        unwritten = Duration::ZERO;
        let id = next.conversation.clone();
        if ready.send((generation, client.child, id)).is_err() {
            return;
        }
        last = Some(next);
    }
    clear(&store, &owner.session);
}

fn checkpoint(owner: &Owner, client: &Client, state: Activity) -> Option<Checkpoint> {
    let root = client.profile.canonicalize().ok()?;
    let profile_key = profile_key(&root)?;
    let (conversation, path) = if client.provider == ProviderKind::Antigravity {
        let id = antigravity_presence(&root, &vapor_os::process::writable_files(client.child)?)?;
        let file = root.join("conversations").join(format!("{id}.db"));
        (id, file)
    } else {
        let source = NativeSource {
            pid: client.child,
            profile: root.clone(),
            bin: String::new(),
            cwd: owner.cwd.clone(),
            profile_key: profile_key.clone(),
            kind: client.provider,
            explicit_id: client.explicit_id.clone(),
            request_after_ms: None,
        };
        source.receipt_source()?
    };
    let mut options = client.options.clone();
    if !state.approved {
        options.turn_off_approvals();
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
        options,
    };
    file_matches(&item, &root).then_some(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "12345678-aaaa-4bbb-8ccc-0123456789ab";

    // [missions.recover] A new wrapper inherits the PID and terminal of the
    // old release. A different pane or a reused PID belongs to someone else.
    #[cfg(unix)]
    #[test]
    fn a_mission_handover_retires_only_its_own_checkpoint() {
        let home = tempfile::tempdir().unwrap();
        let store = Recovery::new(home.path());
        store.configure(Some(true)).unwrap();
        let pid = std::process::id();
        let birth = vapor_os::peer::process_birth(pid).unwrap();
        let session = SessionId("mission-chat".into());
        let key = reference(&session);
        for (block, wrapper, born, keep) in [
            ("other", pid, &birth[..], true),
            ("pane", pid + 1, &birth, true),
            ("pane", pid, "earlier", true),
            ("pane", pid, &birth, false),
        ] {
            let item: Checkpoint = serde_json::from_value(serde_json::json!({
                "generation": store.settings().unwrap().generation, "host": "here", "session": session,
                "block": block, "wrapper": wrapper, "wrapper_birth": born, "child": 1, "child_birth": "one",
                "saved": 1, "cwd": "/work", "cwd_key": "folder", "account": "claude:a", "provider": "claude",
                "conversation": ID, "relative_file": "log", "profile_key": "a", "working": false,
                "options": Options::default(),
            })).unwrap();
            store.save(&item).unwrap();
            retire_inherited(&store, &session, "pane");
            assert_eq!(store.get(&key), keep.then_some(item));
        }
    }

    /// When Rex ends, the wrapper lives on for a moment, and its client can be gone before it.
    #[cfg(unix)]
    #[test]
    fn a_record_stays_until_the_session_ends_in_order() {
        for (case, kept) in [
            ("the client is gone, and the wrapper fails", true),
            ("the new client saved only a session header", true),
            ("nobody can read the client's conversation", true),
            ("a signal ends the client and the wrapper", true),
            ("the disk is full, and the wrapper fails", true),
            ("approvals end on a full disk, and the wrapper fails", false),
            ("recovery is off, and the wrapper fails", false),
            ("the person ends the client", false),
        ] {
            let home = tempfile::tempdir().unwrap();
            let (profile, cwd) = (home.path().join("login"), "/work".to_owned());
            let file = vapor_providers::claude::conversation_path(&profile, &cwd, ID);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                &file,
                "{\"type\":\"user\",\"message\":{\"content\":\"Check the export.\"}}\n",
            )
            .unwrap();
            let store = Recovery::new(home.path());
            store.configure(Some(true)).unwrap();
            let session = SessionId("fixture".into());
            let owner = Owner {
                settings: store.settings().unwrap(),
                session: session.clone(),
                host: HostId("here".into()),
                block: "pane".into(),
                cwd,
                cwd_key: "folder".into(),
                server: None,
                earlier_terminal: None,
            };
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let client = Client {
                child: child.id(),
                account: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                profile,
                options: Options {
                    permissions: "no-copy:fixed-auto".into(),
                    ..Options::default()
                },
                explicit_id: Some(ID.into()),
            };
            let (tx, rx) = mpsc::channel();
            let (notify, ready) = mpsc::channel();
            let files = store.clone();
            let recorder = std::thread::spawn(move || record(owner, files, rx, notify));
            tx.send(Change::Client(1, Some(Box::new(client)))).unwrap();
            assert_eq!(ready.recv(), Ok((1, child.id(), ID.to_owned())));
            let mut saved = store.get(&reference(&session));
            assert_eq!(saved.as_ref().unwrap().options.permissions, "no-copy:off");
            let earlier = |task_id: &str| {
                let subject = vapor_proto::session_approval::Subject {
                    host_id: "here".into(),
                    task_id: task_id.into(),
                    created_at_secs: 1,
                    session_id: session.0.clone(),
                };
                tx.send(Change::Registered(subject)).unwrap();
            };
            if case.starts_with("the new client") {
                let working = Activity {
                    working: true,
                    approved: true,
                };
                tx.send(Change::Activity(working)).unwrap();
                assert!(ready.recv_timeout(Duration::from_secs(5)).is_ok());
                let profile = home.path().join("other");
                let id = "22345678-aaaa-4bbb-8ccc-0123456789ab";
                let path = vapor_providers::claude::conversation_path(&profile, "/work", id);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "{\"type\":\"session-owner\"}\n").unwrap();
                let replacement = Client {
                    child: child.id(),
                    account: AccountId("claude:b".into()),
                    provider: ProviderKind::Claude,
                    profile,
                    options: Options::default(),
                    explicit_id: Some(id.into()),
                };
                tx.send(Change::Client(2, Some(Box::new(replacement))))
                    .unwrap();
            } else if case.starts_with("nobody") {
                std::fs::remove_file(&file).unwrap();
            } else if case.starts_with("recovery is off") {
                store.configure(None).unwrap();
                earlier("session-earlier");
            } else if case.starts_with("approvals end") {
                let approved = Activity {
                    working: false,
                    approved: true,
                };
                tx.send(Change::Activity(approved)).unwrap();
                assert!(ready.recv().is_ok(), "{case}");
                earlier(&"x".repeat(20_000));
            } else if case.starts_with("the disk") {
                // A record is never this long, so it fails as on a full disk. The next one fits.
                earlier(&"x".repeat(20_000));
                earlier("session-earlier");
                assert!(ready.recv().is_ok(), "{case}");
                saved = store.get(&reference(&session));
                let terminal = saved.as_ref().and_then(|it| it.earlier_terminal.as_deref());
                assert_eq!(terminal, Some("session-earlier"));
                earlier(&"x".repeat(20_000));
            } else {
                child.kill().unwrap();
                child.wait().unwrap();
            }
            if case.starts_with("a signal") {
                let marked = store.ended_by_signal(&session, std::process::id(), libc::SIGTERM);
                marked.unwrap();
            }
            // It looks once more before it hears of the end.
            let activity = Activity {
                working: true,
                approved: false,
            };
            // Without recovery it has stopped by itself.
            let _ = tx.send(Change::Activity(activity));
            if case.starts_with("a signal") || case.starts_with("the person") {
                tx.send(Change::Over).unwrap();
            }
            drop(tx);
            recorder.join().unwrap();
            let left = store.get(&reference(&session));
            assert_eq!(left, saved.filter(|_| kept), "{case}");
            let files = home.path().join(".local/state/vapor/rex-recovery");
            let on_disk = files.join(reference(&session)).exists();
            assert_eq!(on_disk, kept, "{case}");
            let _ = child.kill();
            let _ = child.wait();
        }
    }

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
}
