// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session whose own login has room again, beside clients that act as the installed ones
//! do when their conversation is opened a second time.

use super::*;

/// What happens while the conversation is opened a second time.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reopened {
    /// Nothing else. This checks the stand-in itself.
    Plain,
    /// Claude Code gives its log a new modification time and adds nothing.
    Touched,
    /// The history ends in the notice of the limit, directly above the empty editor.
    UnderTheNotice,
    /// Codex holds the conversation back until the other client has closed it.
    HeldByTheOriginal,
    /// The host terminal reports that it got the focus.
    FocusReported,
}

const RULE: &str = "────────────────────────────────────────";
const NOTICE: &str =
    "❯ Ship the patch.\r\n  ⎿  You've hit your weekly limit · resets Dec 26 at 3pm (Etc/UTC)\r\n";
const HELD: &str = "\x1b[2J\x1b[H  >_ OpenAI Codex (v0.179.0)\r\n     ~/work\r\n\r\n› Build it.\r\n\r\n\r\n  🔒  This conversation is open in another app          r to retry\r\n      Close it there and press R to continue here.\r\n\r\n   r retry   f fork   ←/esc command center   ⌃c/q exit   ⌃t transcript";

/// The meters of the one login. Each reading of them is newer than the last.
struct Meters {
    pool: PathBuf,
    account: AccountRecord,
    full: std::sync::atomic::AtomicBool,
    lifted: PathBuf,
}

impl Meters {
    fn read(&self) {
        let mut account = self.account.clone();
        let usage = account.usage.as_mut().unwrap();
        usage.observed_at_secs = now_secs();
        usage.five_hour = Some(vapor_proto::QuotaWindow {
            used: if self.full.load(Ordering::SeqCst) {
                vapor_proto::BasisPoints::FULL
            } else {
                vapor_proto::BasisPoints(0)
            },
            resets_at_secs: Some(now_secs() + 5 * 3600),
            window_secs: 18_000,
        });
        LocalPoolStore::open(self.pool.clone())
            .unwrap()
            .upsert_account(account)
            .unwrap();
    }

    fn lift(&self) {
        if self.full.swap(false, Ordering::SeqCst) {
            fs::write(&self.lifted, "").unwrap();
            self.read();
        }
    }
}

/// The host terminal. The login has room again once the session has begun to wait.
struct Host(BufWriter, Arc<Meters>);

impl Write for Host {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.0.write(buf)?;
        if self.0.text().contains("will try again") {
            self.1.lift();
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The one login fills up, has room again, and the session has to go on with the sentence
/// that continues its turn. Only the client that already owns the conversation may take it.
fn assert_goes_on(provider: ProviderKind, reopened: Reopened) {
    let dir = unique_temp_dir("second-look");
    let login = dir.join("login");
    let slug = claude::slug_for_cwd(dir.to_str().unwrap());
    fs::create_dir_all(login.join("sessions/2026")).unwrap();
    fs::create_dir_all(login.join("projects").join(&slug)).unwrap();
    let rollout = login.join("sessions/2026/rollout-1.jsonl");
    let meta = serde_json::json!({"type":"session_meta","payload":{
        "id":"client", "cwd":&*dir, "source":"cli", "thread_source":"user"
    }});
    fs::write(&rollout, format!("{meta}\n")).unwrap();

    let codex = provider == ProviderKind::Codex;
    let (limit, idle) = match (codex, reopened) {
        (true, _) => (
            vapor_vt::samples::CODEX_USAGE_LIMIT.to_owned(),
            vapor_vt::samples::CODEX_IDLE.to_owned(),
        ),
        (false, Reopened::UnderTheNotice) => {
            let editor = format!("{RULE}\r\n❯ \r\n{RULE}\r\n  ? for shortcuts");
            (
                format!("\x1b[2J\x1b[H{NOTICE}\r\n{editor}"),
                format!(
                    "\x1b[2J\x1b[H{NOTICE}     /upgrade to increase your usage limit.\r\n                    ◐ medium · /effort\r\n{editor}"
                ),
            )
        }
        (false, _) => (
            vapor_vt::samples::CLAUDE_LIMIT_WAIT.to_owned(),
            vapor_vt::samples::CLAUDE_IDLE.to_owned(),
        ),
    };
    // Codex records the turn that the limit cuts off.
    let hold = if codex {
        format!(
            "exec 3>>'{}'\n\
             now=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)\n\
             for payload in '\"task_started\"' '\"user_message\",\"message\":\"Build it.\"' \
             '\"task_complete\",\"last_agent_message\":null,\"error\":{{\"codex_error_info\":\"usage_limit_exceeded\"}}'; do\n\
             printf '{{\"timestamp\":\"%s\",\"type\":\"event_msg\",\"payload\":{{\"turn_id\":\"one\",\"type\":%s}}}}\\n' \"$now\" \"$payload\" >&3\n\
             done",
            rollout.display()
        )
    } else {
        String::new()
    };
    let open = if codex {
        format!("exec 3>>'{}'", rollout.display())
    } else {
        format!(
            r#"printf '{{"pid":%s,"sessionId":"%s","cwd":{}}}' "$$" "$id" > '{}/sessions/'"$$.json""#,
            serde_json::to_string(&*dir).unwrap(),
            login.display()
        )
    };
    let original = dir.join("original");
    let reopen = match reopened {
        Reopened::Touched => format!("touch 'login/projects/{slug}/'\"$id.jsonl\""),
        Reopened::HeldByTheOriginal => format!(
            "stty -icanon\n\
             while kill -0 \"$(< '{}')\" 2>/dev/null; do\n\
             printf '%s' \"$(< '{}')\"\n\
             read -r -n 1 || exit 8\n\
             done\n\
             stty icanon",
            original.display(),
            frame_file(&dir, "held", HELD)
        ),
        _ => String::new(),
    };
    let typed = dir.join("typed");
    let starts = dir.join("starts");
    let lifted = dir.join("lifted");
    let script = dir.join("client.sh");
    write_script(
        &script,
        &format!(
            r#"#!/bin/bash
( sleep 45; kill -KILL $$ ) </dev/null >/dev/null 2>&1 &
watchdog=$!
trap 'kill $watchdog 2>/dev/null' EXIT
want=$(< '{want}')
echo start >> '{starts}'
stty -echo
while [ "$#" -gt 0 ]; do
    case "$1" in
        --session-id) echo '{{}}' > 'login/projects/{slug}/'"$2.jsonl" ;;
        resume|--resume)
            id=$2
            {reopen}
            {open}
            printf '%s' "$(< '{idle}')"
            IFS= read -r line || exit 8
            printf '%s' "$line" > '{typed}'
            exit 0 ;;
    esac
    shift
done
echo $$ > '{original}'
{hold}
stty -icanon
printf '%s' "$(< '{limit}')"
got=
while IFS= read -r -n 1 key; do
    [ -e '{lifted}' ] || continue
    got=$got$key
    case "$got" in *"$want") printf '%s' "$want" > '{typed}'; exit 0 ;; esac
done
"#,
            want = frame_file(&dir, "want", CONTINUE_PROMPT),
            starts = starts.display(),
            typed = typed.display(),
            original = original.display(),
            lifted = lifted.display(),
            idle = frame_file(&dir, "idle", &idle),
            limit = frame_file(&dir, "limit", &limit),
        ),
    );

    let account = if codex {
        codex_account("own", "Own", &login, false)
    } else {
        claude_account("own", &login, AccountReadiness::Ready)
    };
    let pool = dir.join("pool.json");
    let store = LocalPoolStore::open(pool.clone()).unwrap();
    store.upsert_account(account.clone()).unwrap();
    let meters = Arc::new(Meters {
        pool,
        account,
        full: Default::default(),
        lifted,
    });
    let mut config = RunnerConfig::new(provider, dir.to_string_lossy().as_ref());
    config.session_id = SessionId("second-look".to_string());
    config.pace = Pace::default().faster(5);
    config.handoff_dir = dir.join("handoffs");
    config.primer = false;
    let program = script.to_string_lossy().into_owned();
    let (keys, typed_by_person) = mpsc::channel();
    let clients = AtomicU64::new(0);
    let at_limit = Arc::clone(&meters);
    // The daemon goes on reading the meters for as long as the session waits.
    let (stop, stopped) = mpsc::channel::<()>();
    let readings = Arc::clone(&meters);
    let reader = std::thread::spawn(move || {
        while stopped.recv_timeout(Duration::from_millis(700))
            == Err(mpsc::RecvTimeoutError::Timeout)
        {
            readings.read();
        }
    });
    let out = BufWriter::default();
    let outcome = PtySessionRunner::new(config, store)
        .with_spawn_customizer(move |_, mut spec| {
            if clients.fetch_add(1, Ordering::SeqCst) == 1 && reopened == Reopened::FocusReported {
                keys.send(b"\x1b[I".to_vec()).unwrap();
            }
            spec.program = program.clone();
            spec
        })
        .with_event_callback(move |event| {
            if matches!(event, PoolEvent::LimitHit { .. }) {
                at_limit.full.store(true, Ordering::SeqCst);
                at_limit.read();
            }
        })
        .run_with_writer(Host(out.clone(), meters), Some(typed_by_person))
        .expect("runner should succeed");
    drop(stop);
    reader.join().unwrap();

    let typed = fs::read_to_string(typed).unwrap_or_default();
    let starts = fs::read_to_string(starts).unwrap().lines().count();
    assert_eq!(
        typed,
        CONTINUE_PROMPT,
        "{provider:?}, {reopened:?}: the session never went on after {starts} starts. Exit {}. Output:\n{}",
        outcome.exit_code,
        out.text()
    );
    assert_eq!(starts, 1);
    assert_eq!(outcome.exit_code, 0);
}

#[test]
fn a_claude_session_goes_on_after_its_reset() {
    assert_goes_on(ProviderKind::Claude, Reopened::Plain);
}

#[test]
fn a_codex_session_goes_on_after_its_reset() {
    assert_goes_on(ProviderKind::Codex, Reopened::Plain);
}

// [limit.wait] Claude Code 2.1.357 does this within milliseconds of `--resume`.
#[test]
fn a_new_modification_time_does_not_keep_a_session_at_its_limit() {
    assert_goes_on(ProviderKind::Claude, Reopened::Touched);
}

// [limit.wait] The resumed client draws the history it was given, the old limit included.
#[test]
fn an_old_limit_in_the_history_does_not_keep_a_session_at_its_limit() {
    assert_goes_on(ProviderKind::Claude, Reopened::UnderTheNotice);
}

// [limit.wait] Codex 0.179 opens a conversation in one client at a time.
#[test]
fn a_conversation_the_original_holds_does_not_keep_a_session_at_its_limit() {
    assert_goes_on(ProviderKind::Codex, Reopened::HeldByTheOriginal);
}

// [limit.wait] Looking at another pane while the client starts must not end the wait.
#[test]
fn a_focus_report_does_not_keep_a_session_at_its_limit() {
    assert_goes_on(ProviderKind::Claude, Reopened::FocusReported);
}

// [limit.wait] The machine slept from just after the refusal until after the reset.
#[test]
fn a_wait_whose_login_was_never_read_as_full_still_ends() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let window = |used, resets_at| {
        Some(vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(used),
            resets_at_secs: Some(resets_at),
            window_secs: 18_000,
        })
    };
    let mut before = claude_account("own", dir.path(), AccountReadiness::Ready);
    let usage = before.usage.as_mut().unwrap();
    usage.observed_at_secs = 100;
    usage.five_hour = window(9_600, 1_000);
    let runner = PtySessionRunner::new(
        RunnerConfig::new(ProviderKind::Claude, cwd),
        LocalPoolStore::in_memory(),
    );
    runner
        .own_wait
        .replace(Some(own_login::OwnWait::new(&before, 101, None, 0)));
    assert!(!runner.own_login_returned(std::slice::from_ref(&before), 102));
    let mut after = before.clone();
    let goes_on = (2_000..2_005).any(|now| {
        let usage = after.usage.as_mut().unwrap();
        usage.observed_at_secs = now;
        usage.five_hour = window(0, 20_000);
        runner.own_login_returned(std::slice::from_ref(&after), now)
    });
    assert!(goes_on, "five readings after the reset show an empty login");
}

// [limit.wait] A terminal report can arrive after the paste, before Enter.
#[test]
fn only_personal_input_or_a_new_question_can_take_the_editor() {
    use vapor_vt::samples::{ANTIGRAVITY_USAGE_LIMIT, CLAUDE_LIMIT_WAIT, CODEX_USAGE_LIMIT};
    for (provider, frame) in [
        (ProviderKind::Claude, CLAUDE_LIMIT_WAIT),
        (ProviderKind::Codex, CODEX_USAGE_LIMIT),
        (ProviderKind::Antigravity, ANTIGRAVITY_USAGE_LIMIT),
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        client.provider = provider;
        if provider == ProviderKind::Antigravity {
            client.screen = VtScreen::new(24, 54, SCREEN_SCROLLBACK);
        }
        client.draw(frame.as_bytes());
        let router = InputRouter::new(Arc::clone(&client.writer));
        let before = router.selection();
        router.forward(b"\x1b[I\x1b[8;24;80t\x1b[3;2R\x1b]11;rgb:0000/0000/0000\x07");
        let mut config = RunnerConfig::new(provider, "/work");
        config.pace.enter_delay = Duration::ZERO;
        assert!(
            client
                .continue_the_turn(&mut io::sink(), before, &config)
                .unwrap(),
            "{provider:?}"
        );
        assert!(written.text().ends_with(&format!("{CONTINUE_PROMPT}\r")));
        router.forward(b"mine");
        assert!(
            !client
                .continue_the_turn(&mut io::sink(), before, &config)
                .unwrap()
        );
        assert!(written.text().ends_with("mine"));
    }

    for frame in [
        vapor_vt::samples::CLAUDE_LIMIT_MENU.to_owned(),
        vapor_vt::samples::CLAUDE_FOLDER_QUESTION.to_owned(),
        CLAUDE_LIMIT_WAIT.replace("❯ ", "❯ my draft"),
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        client.draw(frame.as_bytes());
        let router = InputRouter::new(Arc::clone(&client.writer));
        let config = RunnerConfig::new(client.provider, "/work");
        assert!(
            !client
                .continue_the_turn(&mut io::sink(), router.selection(), &config)
                .unwrap()
        );
        assert!(written.text().is_empty());
    }
}

// [limit.wait] No meter has to answer at the time the client named.
#[test]
fn a_client_deadline_does_not_authorize_a_second_try() {
    let (mut client, _reader, _, _) = idle_handoff_client();
    client.draw(vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT.as_bytes());
    let at = own_login::reset_time(&client.screen, 100).unwrap();
    assert_eq!(at, 100 + 21 * 3600 + 4 * 60 + 32);
    client.draw(
        vapor_vt::samples::CLAUDE_LIMIT_WAIT
            .replace("10pm", "10pm (UTC)")
            .as_bytes(),
    );
    assert_eq!(own_login::reset_time(&client.screen, 100), Some(22 * 3600));
    client.draw(
        vapor_vt::samples::CODEX_USAGE_LIMIT
            .replace("3:13 PM", "3:13 PM (UTC)")
            .as_bytes(),
    );
    assert_eq!(
        own_login::reset_time(&client.screen, 100),
        Some(15 * 3600 + 13 * 60)
    );
    client.draw(
        vapor_vt::samples::CODEX_USAGE_LIMIT
            .replace("3:13 PM", "25:01 PM")
            .as_bytes(),
    );
    assert_eq!(own_login::reset_time(&client.screen, 100), None);
}

// [limit.wait] Submitting the sentence doesn't count as success.
#[test]
fn a_fresh_refusal_counts_until_the_client_starts_work() {
    use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_LIMIT_WAIT, CLAUDE_WORKING};
    let (mut client, _reader, _, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut reader = FailureReader::new(&client, "/work");
    let mut attempts = own_login::Attempts::default();
    let session = SessionId("test-session".into());
    let mut tracker = StatusTracker::new(session.clone(), Instant::now(), pace);
    for n in 1..=3 {
        client.draw(CLAUDE_IDLE.as_bytes());
        attempts.submitted(&client, router.selection().generation, pace);
        client.draw(CLAUDE_LIMIT_WAIT.as_bytes());
        assert!(matches!(
            attempts.observe(
                &client,
                &ScreenView::read(&client),
                router.selection(),
                &mut reader,
                &mut tracker
            ),
            own_login::Response::Refused
        ));
        assert_eq!(attempts.refusals, n);
        assert!(!attempts.pending());
        let event = tracker.poll(Instant::now(), 100, false);
        if n == 3 {
            assert!(matches!(event, Some(PoolEvent::SessionStatus {
                session_id, attention: Some(attention), ..
            }) if session_id == session && attention.kind == AttentionKind::Error));
            assert!(tracker.poll(Instant::now(), 101, false).is_none());
        } else {
            assert!(event.is_none());
        }
    }
    attempts.submitted(&client, router.selection().generation, pace);
    client.draw(CLAUDE_WORKING.as_bytes());
    assert!(matches!(
        attempts.observe(
            &client,
            &ScreenView::read(&client),
            router.selection(),
            &mut reader,
            &mut tracker
        ),
        own_login::Response::Worked
    ));
    assert_eq!(attempts.refusals, 0);
    assert!(tracker.hold_kind().is_none());
}

// [limit.wait] The reading that precedes a lease can end the wait by itself.
#[test]
fn the_running_login_takes_priority_over_a_ready_spare() {
    let dir = tempfile::tempdir().unwrap();
    let config = RunnerConfig::new(ProviderKind::Codex, "/work");
    let mut request = asks(&config);
    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
    let mut own = codex_account("codex:a", "A", dir.path(), false);
    let spare = codex_account("codex:b", "B", dir.path(), false);
    let now = now_secs();
    own.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        five_hour: Some(window(500, Some(now + 18_000))),
        ..Default::default()
    });
    request.exclude_accounts.push(own.id.clone());
    runner.transport.upsert_account(own.clone()).unwrap();
    runner.transport.upsert_account(spare.clone()).unwrap();
    for (refused, expected) in [(now - 1, None), (now, Some(spare.id))] {
        runner
            .own_wait
            .replace(Some(own_login::OwnWait::new(&own, refused, None, 0)));
        let lease = runner
            .acquire(request.clone(), Some((&mut Default::default(), false)))
            .unwrap();
        assert_eq!(lease.map(|lease| lease.account_id), expected);
    }
}
