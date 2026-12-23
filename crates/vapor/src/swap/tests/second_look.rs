// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session whose own login has room again, beside clients that act as the installed ones
//! do when their conversation is opened a second time.

use super::*;

const HELD: &str = "\x1b[2J\x1b[H  >_ OpenAI Codex (v0.179.0)\r\n     ~/work\r\n\r\n› Build it.\r\n\r\n\r\n  🔒  This conversation is open in another app          r to retry\r\n      Close it there and press R to continue here.\r\n\r\n   r retry   f fork   ←/esc command center   ⌃c/q exit   ⌃t transcript";

/// The login stays full until the running client receives the host's focus report.
struct Meters {
    pool: PathBuf,
    account: AccountRecord,
    focused: PathBuf,
}

impl Meters {
    fn read(&self) {
        let mut account = self.account.clone();
        let usage = account.usage.as_mut().unwrap();
        usage.observed_at_secs = now_secs();
        usage.five_hour = Some(vapor_proto::QuotaWindow {
            used: if self.focused.exists() {
                vapor_proto::BasisPoints(0)
            } else {
                vapor_proto::BasisPoints::FULL
            },
            resets_at_secs: Some(now_secs() + 5 * 3600),
            window_secs: 18_000,
        });
        LocalPoolStore::open(self.pool.clone())
            .unwrap()
            .upsert_account(account)
            .unwrap();
    }
}

/// The host refocuses the pane while the client waits.
struct Host(BufWriter, Option<mpsc::Sender<Vec<u8>>>);

impl Write for Host {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.0.write(buf)?;
        if self.0.text().contains("will try again")
            && let Some(keys) = self.1.take()
        {
            keys.send(b"\x1b[I".to_vec()).unwrap();
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Only the client that already owns the conversation may take the continuation.
pub(super) fn assert_goes_on(provider: ProviderKind, limit: &str, switching_off: bool) {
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
    let (idle, working) = if codex {
        (
            vapor_vt::samples::CODEX_IDLE,
            vapor_vt::samples::CODEX_WORKING,
        )
    } else {
        (
            vapor_vt::samples::CLAUDE_LIMIT_HISTORY,
            vapor_vt::samples::CLAUDE_WORKING,
        )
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
    let original = dir.join("original");
    let reopen = if codex {
        // Only one Codex can own this conversation at a time.
        format!(
            r#"while [ "$id" = client ] && kill -0 "$(< '{}')" 2>/dev/null; do
                    printf '%s' "$(< '{}')"
                    read -r -n 1 || exit 8
                done
                exec 3>>'{}'"#,
            original.display(),
            frame_file(&dir, "held", HELD),
            rollout.display()
        )
    } else {
        // Claude Code updates the time without appending a record, then replays history.
        format!(
            r#"touch -c 'login/projects/{slug}/'"$id.jsonl"
                printf '{{"pid":%s,"sessionId":"%s","cwd":{}}}' "$$" "$id" > '{}/sessions/'"$$.json""#,
            serde_json::to_string(&*dir).unwrap(),
            login.display()
        )
    };
    let typed = dir.join("typed");
    let starts = dir.join("starts");
    let focused = dir.join("focused");
    let script = dir.join("client.sh");
    write_script(
        &script,
        &format!(
            r#"#!/bin/bash
{MOCK_CLIENT_TIMEOUT}
echo start >> '{starts}'
stty -echo
while [ "$#" -gt 0 ]; do
    case "$1" in
        --session-id) echo '{{}}' > 'login/projects/{slug}/'"$2.jsonl" ;;
        resume|--resume)
            id=$2
            {reopen}
            printf '%s' "$(< '{idle}')"
            IFS= read -r line || exit 8
            printf '%s' "$line" > '{typed}'
            exit 0 ;;
    esac
    shift
done
echo $$ > '{original}'
{hold}
stty -icanon icrnl
printf '%s' "$(< '{limit}')"
IFS= read -r -n 3 focus || exit 9
[ "$focus" = $'\033[I' ] || exit 10
stty icanon icrnl
: > '{focused}'
IFS= read -r line || exit 11
printf '%s' "$line" > '{typed}'
printf '%s' "$(< '{working}')"
"#,
            working = frame_file(&dir, "working", working),
            starts = starts.display(),
            typed = typed.display(),
            original = original.display(),
            focused = focused.display(),
            idle = frame_file(&dir, "idle", idle),
            limit = frame_file(&dir, "limit", limit),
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
        focused,
    });
    let mut config = RunnerConfig::new(provider, dir.to_string_lossy().as_ref());
    config.session_id = SessionId("second-look".to_string());
    config.pace = Pace::default().faster(5);
    config.pace.idle_recheck = Duration::from_secs(1);
    config.handoff_dir = dir.join("handoffs");
    config.primer = false;
    let spare = switching_off.then(|| {
        let saved = dir.join(vapor_proto::settings::Saved::FILE);
        fs::create_dir_all(saved.parent().unwrap()).unwrap();
        fs::write(saved, r#"{"switch-logins":false}"#).unwrap();
        let reader = settings::Reader::start(
            &config,
            Permissions::default(),
            false,
            Some(dir.to_path_buf()),
            |_| None,
        )
        .unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        config.use_settings(reader, initial);
        let profile = dir.join("spare");
        fs::create_dir_all(&profile).unwrap();
        codex_account("spare", "Spare", &profile, false)
    });
    let program = script.to_string_lossy().into_owned();
    let (keys, typed_by_person) = mpsc::channel();
    let at_limit = Arc::clone(&meters);
    // The daemon goes on reading the meters for as long as the session waits.
    let (stop, stopped) = mpsc::channel::<()>();
    let readings = meters;
    let reader = std::thread::spawn(move || {
        while stopped.recv_timeout(Duration::from_millis(700))
            == Err(mpsc::RecvTimeoutError::Timeout)
        {
            if readings.focused.exists() {
                readings.read();
            }
        }
    });
    let out = BufWriter::default();
    let outcome = PtySessionRunner::new(config, store)
        .with_spawn_customizer(move |account, mut spec| {
            assert_eq!(account.id.0, "own");
            spec.program = program.clone();
            spec
        })
        .with_event_callback(move |event| {
            if matches!(event, PoolEvent::LimitHit { .. }) {
                at_limit.read();
                if let Some(spare) = &spare {
                    LocalPoolStore::open(at_limit.pool.clone())
                        .unwrap()
                        .upsert_account(spare.clone())
                        .unwrap();
                }
            }
        })
        .run_with_writer(Host(out.clone(), Some(keys)), Some(typed_by_person))
        .expect("runner should succeed");
    drop(stop);
    reader.join().unwrap();

    let typed = fs::read_to_string(typed).unwrap_or_default();
    let starts = fs::read_to_string(starts).unwrap().lines().count();
    assert_eq!(
        typed,
        CONTINUE_PROMPT,
        "{provider:?}: the session never went on after {starts} starts. Exit {}. Output:\n{}",
        outcome.exit_code,
        out.text()
    );
    assert_eq!(starts, 1);
    assert_eq!(outcome.swap_epoch, SwapEpoch(0));
    assert!(out.text().contains("esc to interrupt"));
    assert_eq!(outcome.exit_code, 0);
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
        // A background workflow says on that it works.
        assert!(is_limit_state(ScreenView::read(&client).classification).is_some());
        client.draw(b"\x1b]7501;state=working:id=workflow\x07");
        let router = InputRouter::new(Arc::clone(&client.writer));
        let before = router.typing();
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
                .continue_the_turn(&mut io::sink(), router.typing(), &config)
                .unwrap()
        );
        assert!(written.text().is_empty());
    }
}

#[test]
fn a_codex_model_offer_takes_only_escape_until_a_complete_editor_returns() {
    use vapor_vt::samples::{CODEX_RATE_WARNING, CODEX_USAGE_LIMIT};
    let offer = CODEX_RATE_WARNING.replace(
        "• Results available.",
        "■ You’ve hit your usage limit. Try again at 3:13 PM.",
    );
    for frame in [CODEX_RATE_WARNING, offer.as_str()] {
        let (mut client, _tx, written, _) = idle_handoff_client();
        client.provider = ProviderKind::Codex;
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut config = RunnerConfig::new(client.provider, "/work");
        config.pace.enter_delay = Duration::ZERO;
        let mut reader = FailureReader::new(&client, "/work");
        client.draw(frame.as_bytes());
        assert!(!client.can_continue(&ScreenView::read(&client)));
        assert!(!client.send_keys_if(b"\r", || true).unwrap());
        assert!(client.queue_continuation(router.typing(), Duration::ZERO));
        let start = Instant::now();
        let mut tick = |pty: &mut LivePty, second| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                start + Duration::from_secs(second),
            )
            .unwrap()
        };
        tick(&mut client, 1);
        tick(&mut client, 2);
        assert_eq!(written.text(), "\x1b");
        client.draw("\x1b[2J\x1b[H› Ask Co".as_bytes());
        tick(&mut client, 3);
        assert_eq!(written.text(), "\x1b");
        client.draw(CODEX_USAGE_LIMIT.as_bytes());
        assert!(matches!(
            tick(&mut client, 4),
            keeper::Update::Enter(keeper::Kind::Own)
        ));
        assert_eq!(written.text(), format!("\x1b{CONTINUE_PROMPT}\r"));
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

// [limit.switch] Claude Code 2.1.357's words when neither the week nor credits are left.
#[test]
fn a_refusal_that_names_a_day_a_time_zone_and_spent_credits_is_a_limit_with_its_end() {
    let refused_at = 1_798_050_000; // 23 December 2026
    for said in [
        "resets Dec 28 at 11pm (America/Puerto_Rico) · out of usage credits",
        "resets Dec 28 at 11pm\r\n     (America/Puerto_Rico) · out of usage credits",
    ] {
        let mut screen = VtScreen::new(24, 120, 0);
        let frame = vapor_vt::samples::CLAUDE_LIMIT_HISTORY.replace("resets 3pm", said);
        screen.feed(frame.as_bytes());
        let state = classify(vapor_vt::ProviderKind::ClaudeCode, &screen);
        assert!(is_limit_state(state).is_some(), "{said}: {state:?}");
        let left = own_login::reset_time(&screen, refused_at).unwrap() - refused_at;
        assert!((4 * 86_400..6 * 86_400).contains(&left), "{said}: {left}");
    }
}

#[test]
fn repainting_the_same_refusal_after_a_reset_is_not_another_refusal() {
    let (mut client, _tx, _, pace) = idle_handoff_client();
    client.provider = ProviderKind::Codex;
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut reader = FailureReader::new(&client, "/work");
    reader.child_pid = None;
    let mut tracker = StatusTracker::new(SessionId("redraw".into()), Instant::now(), pace);
    let mut attempts = own_login::Attempts::default();
    let refusal = vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes();
    client.draw(refusal);
    attempts.submitted(&client, router.typing().generation);
    for part in [&refusal[..30], &refusal[30..]] {
        client.draw(part);
        assert!(matches!(
            attempts.observe(
                &client,
                &ScreenView::read(&client),
                router.typing(),
                &mut reader,
                &mut tracker
            ),
            own_login::Response::Waiting
        ));
    }
    assert!(attempts.pending());
    assert_eq!(attempts.refusals, 0);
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
        attempts.submitted(&client, router.typing().generation);
        client.draw(CLAUDE_LIMIT_WAIT.as_bytes());
        assert!(matches!(
            attempts.observe(
                &client,
                &ScreenView::read(&client),
                router.typing(),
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
    attempts.submitted(&client, router.typing().generation);
    client.draw(CLAUDE_WORKING.as_bytes());
    assert!(matches!(
        attempts.observe(
            &client,
            &ScreenView::read(&client),
            router.typing(),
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

/// Every moment of the installed clients at a limit, up to the byte where each was recorded:
/// may Vapor type the sentence there?
#[test]
fn second_look_the_sentence_goes_into_each_recorded_wait_and_into_no_menu() {
    #[derive(Debug, PartialEq)]
    enum Now {
        /// The editor is empty and the client waits.
        Type,
        /// A menu stands there. Vapor has to answer it first.
        Menu,
        /// Codex offers a smaller model over the refusal.
        Offer,
    }
    use Now::{Menu, Offer, Type};
    let claude = ProviderKind::Claude;
    let codex = ProviderKind::Codex;
    let agy = ProviderKind::Antigravity;
    let mut wrong = Vec::new();
    for (provider, scene, at, size, expected) in [
        (claude, "claude-week-claimed", 5689, (40, 120), Menu),
        (claude, "claude-week-claimed", 7404, (40, 120), Type),
        (claude, "claude-week-auto", 4760, (40, 120), Type),
        (claude, "claude-week-again", 6194, (40, 120), Type),
        (claude, "claude-week-again", 13767, (40, 120), Menu),
        (claude, "claude-credits-nothing", 5043, (40, 120), Menu),
        (claude, "claude-credits-agents", 9211, (40, 120), Menu),
        (claude, "claude-credits-workflow", 7218, (40, 120), Menu),
        (claude, "claude-helpers-agents", 9302, (40, 120), Menu),
        (claude, "claude-helpers-agents", 17869, (40, 120), Type),
        (claude, "claude-helpers-workflow", 7352, (40, 120), Menu),
        (claude, "claude-helpers-workflow", 9218, (40, 120), Type),
        (
            claude,
            "claude-title-and-status-line",
            6734,
            (40, 120),
            Type,
        ),
        (claude, "claude-copied-wide", 8327, (40, 120), Type),
        (claude, "claude-copied-narrow", 9419, (24, 80), Type),
        (claude, "claude-copied-cut", 9329, (24, 80), Type),
        (claude, "claude-opus-limit", 3961, (40, 120), Menu),
        (codex, "codex-limit", 21866, (40, 120), Offer),
        (codex, "codex-limit", 24007, (40, 120), Type),
        (codex, "codex-limit-keep-model", 23182, (40, 120), Type),
        (codex, "codex-limit-keep-model", 24642, (40, 120), Type),
        (codex, "codex-limit-no-offer", 21411, (40, 120), Type),
        (codex, "codex-week-limit", 21499, (40, 120), Offer),
        (codex, "codex-week-limit", 23520, (40, 120), Type),
        (codex, "codex-helpers", 24941, (40, 120), Type),
        (codex, "codex-helpers", 25141, (40, 120), Type),
        (codex, "codex-choices-in-place", 27633, (40, 120), Type),
        (agy, "agy-quota-pro", 10089, (40, 120), Type),
        (agy, "agy-quota-ultra", 10264, (40, 120), Type),
        (agy, "agy-quota", 10068, (40, 120), Type),
        (agy, "agy-quota-typed", 10_039, (40, 120), Type),
        (agy, "agy-third-party-week", 10_134, (40, 120), Type),
        (agy, "agy-third-party-five", 10253, (40, 120), Type),
    ] {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vapor-vt/tests/fixtures/limits"
        );
        let raw = fs::read(format!("{folder}/{scene}.raw")).unwrap();
        let (mut client, _output, _written, _) = idle_handoff_client();
        client.provider = provider;
        client.account.provider = provider;
        client.screen = VtScreen::new(size.0, size.1, SCREEN_SCROLLBACK);
        for chunk in raw[..at].chunks(4096) {
            client.draw(chunk);
        }
        let view = ScreenView::read(&client);
        let found = match (client.can_continue(&view), client.codex_model_offer()) {
            (true, false) => Type,
            (false, true) => Offer,
            (false, false) => Menu,
            (true, true) => panic!("{scene} at {at}: both"),
        };
        if found != expected {
            wrong.push(format!(
                "{scene} at {at}: {found:?} instead of {expected:?}, read as {:?}, turn {:?}, report {:?}",
                view.classification,
                client.turn_activity(),
                client.native_activity()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each recorded client draws the sentence where it drew mine. Then Enter has to follow.
#[test]
fn second_look_each_recorded_client_gets_the_sentence_and_enter() {
    /// Draws what was typed as soon as it was typed.
    struct Echo {
        written: BufWriter,
        reader: ScriptedReader,
        frames: Vec<String>,
    }
    impl Write for Echo {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = self.written.write(bytes)?;
            if self.written.text().contains(CONTINUE_PROMPT) {
                for frame in std::mem::take(&mut self.frames) {
                    let _ = self.reader.send(PtyEvent::Output(frame.into_bytes()));
                }
            }
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let end = 3 + CONTINUE_PROMPT.len();
    let claude = |down: usize, row: usize| {
        vec![format!(
            "\x1b[?2026h\x1b[H\r\x1b[2C\x1b[{down}B{CONTINUE_PROMPT}\x1b[7m \x1b[27m\x1b[40;1H\x1b[{row};{end}H\x1b[?2026l"
        )]
    };
    let codex = vec![
        "\x1b[?2026h\x1b[39m\x1b[49m\x1b[0m\x1b[37;3H\x1b[?25h\x1b[?2026l".to_owned(),
        format!(
            "\x1b]7501;state=idle:app=codex\x1b\\\x1b[?2026h\x1b[?25l\x1b[37;3H{CONTINUE_PROMPT}\
             \x1b[40;3H \x1b[40;5H   \x1b[40;9H      \x1b[40;16H \x1b[40;18H \x1b[40;20H   \
             \x1b[40;24H         \x1b[39m\x1b[49m\x1b[0m\x1b[37;{end}H\x1b[?25h\x1b[?2026l"
        ),
    ];
    let (first, rest) = CONTINUE_PROMPT.split_at(1);
    let agy = vec![
        format!("\x1b[?2026h{first}\x1b[?2026l"),
        format!(
            "\x1b[?2026h{rest}\n\n\r\x1b[96C\x1b[1K \x1b[2mG\x1b[m\x1b[2A\r\x1b[{}C\x1b[?2026l",
            end - 1
        ),
    ];
    let mut wrong = Vec::new();
    for (provider, scene, at, frames) in [
        (
            ProviderKind::Claude,
            "claude-week-claimed",
            7404,
            claude(35, 36),
        ),
        (
            ProviderKind::Claude,
            "claude-helpers-agents",
            17869,
            claude(31, 32),
        ),
        (ProviderKind::Codex, "codex-limit", 24007, codex.clone()),
        (ProviderKind::Codex, "codex-week-limit", 23520, codex),
        (ProviderKind::Antigravity, "agy-quota-pro", 10089, agy),
    ] {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vapor-vt/tests/fixtures/limits"
        );
        let raw = fs::read(format!("{folder}/{scene}.raw")).unwrap();
        let (mut client, reader, written, _) = idle_handoff_client();
        client.provider = provider;
        client.account.provider = provider;
        client.screen = VtScreen::new(40, 120, SCREEN_SCROLLBACK);
        for chunk in raw[..at].chunks(4096) {
            client.draw(chunk);
        }
        client.writer = Arc::new(Mutex::new(Box::new(Echo {
            written: written.clone(),
            reader,
            frames,
        })));
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut config = RunnerConfig::new(provider, "/work");
        config.pace.enter_delay = Duration::from_millis(1);
        let sent = client
            .continue_the_turn(&mut io::sink(), router.typing(), &config)
            .unwrap();
        let shows = client.shows_prompt(CONTINUE_PROMPT);
        if !sent || !shows || !written.text().ends_with('\r') {
            let rows = client.screen.visible_lines();
            let rows: Vec<_> = rows.iter().filter(|row| !row.trim().is_empty()).collect();
            wrong.push(format!(
                "{scene}: sent {sent}, shows it {shows}, typed {:?}\n{}",
                written.text(),
                rows[rows.len().saturating_sub(9)..]
                    .iter()
                    .map(|row| row.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Ctrl+S puts a draft aside in Claude Code. The editor is empty then, and "draft stashed"
/// stands above it. After the next Enter the client puts the draft back, where the menu of a
/// limit can hide it. Both times it is text of the person's, and a move would lose it.
#[test]
fn second_look_a_draft_that_was_put_aside_is_still_there() {
    const DRAFT: &str = "My long unfinished draft.";
    let sent = &["Now do the long task.", "\r"][..];
    let mut wrong = Vec::new();
    for (scene, at, keys, expected) in [
        // The reset is near, so no menu opens.
        (
            "claude-put-aside-in-a-turn",
            9_154,
            &["Wait a moment.", "\r", DRAFT, "\x13"][..],
            false,
        ),
        // The draft is back in the editor, behind the menu.
        (
            "claude-put-aside",
            5_040,
            &[DRAFT, "\x13", "Now do the long task.", "\r"][..],
            false,
        ),
        // The menu and the wait after a turn without a draft.
        ("claude-week-claimed", 5_689, sent, true),
        ("claude-week-claimed", 7_404, sent, true),
    ] {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vapor-vt/tests/fixtures/limits"
        );
        let raw = fs::read(format!("{folder}/{scene}.raw")).unwrap();
        let (mut client, _output, _written, _) = idle_handoff_client();
        client.provider = ProviderKind::Claude;
        client.account.provider = ProviderKind::Claude;
        client.screen = VtScreen::new(40, 120, SCREEN_SCROLLBACK);
        let router = InputRouter::new(Arc::clone(&client.writer));
        for key in keys {
            router.forward(key.as_bytes());
        }
        // Every frame is seen, as in a session.
        for frame in raw[..at].split_inclusive(|byte| *byte == b'l') {
            client.draw(frame);
        }
        let view = ScreenView::read(&client);
        let nothing = limit::nothing_typed(&client, &view, &router);
        if nothing != expected {
            wrong.push(format!(
                "{scene} at {at}: nothing typed {nothing}, read as {:?}",
                view.classification
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
