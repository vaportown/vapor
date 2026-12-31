// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Whole sessions with a question below their client.

use super::*;
use crate::below::Rows;
use crate::below::tests::{asking, question};
use vapor_proto::below::Asks;

/// Exercise the separate terminal used by OpenCode and by a named
/// connection, with a real shell as the client. A child test owns the
/// outer PTY so changing its terminal state cannot change the runner's.
// [sessions.live]
#[cfg(unix)]
#[tokio::test]
#[ignore = "runs a shell through two real PTYs (scripts/long-tests.sh)"]
async fn a_direct_client_keeps_its_draft_and_recovers_the_terminal() {
    use std::{
        io::{Read, Write},
        process::Command,
    };
    const INNER: &str = "VAPOR_TEST_REX_DIRECT";
    if std::env::var_os(INNER).is_some() {
        // The kernel sets PENDIN when canonical mode returns.
        let attrs = || host_tty::tests::lflag(libc::STDIN_FILENO) & !libc::PENDIN;
        let before = attrs();
        let mut shell = Command::new("/bin/sh");
        shell
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("-c")
            .arg(format!(
                "{AWAITS}stty raw -echo\n\
             printf '\\033[2J\\033[H'\n\
             awaits '[ \"$(stty size)\" = \"22 80\" ]'\nprintf 'ready-%s' \"$(stty size)\"\n\
             awaits '[ \"$(stty size)\" = \"8 80\" ]'\nprintf 'open-%s' \"$(stty size)\"\n\
             awaits '[ \"$(stty size)\" = \"7 80\" ]'\n\
             trap 'echo >drawn' WINCH\nprintf 'split-%s' \"$(stty size)\"\n\
             awaits '[ -f drawn ]'\n[ -f drawn ] || exit 5\n\
             awaits '[ \"$(stty size)\" = \"7 80\" ]'\nprintf 'paint-%s' \"$(stty size)\"\n\
             awaits '[ \"$(stty size)\" = \"20 80\" ]'\nprintf 'back-%s' \"$(stty size)\"\n\
             result=$(dd bs=1 count=5 2>/dev/null)\nprintf 'last-%s' \"$result\"\n\
             [ \"$result\" = draft ] || exit 4\nexit 23\n"
            ));
        let mut child = direct::Child::spawn(shell).unwrap();
        let rows = child.rows().unwrap();
        rows.details(Some(crate::below::tests::details()));
        let status = tokio::time::timeout(Duration::from_secs(18), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(23));
        assert_eq!(attrs(), before);
        assert!(child.rows().is_none());
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            ..PtySize::default()
        })
        .unwrap();
    let mut program = CommandBuilder::new(std::env::current_exe().unwrap());
    program.env_clear();
    program.args([
        "--exact",
        "swap::tests::rows_below::a_direct_client_keeps_its_draft_and_recovers_the_terminal",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ]);
    program.env("HOME", dir.path());
    program.cwd(dir.path());
    program.env("PATH", "/usr/bin:/bin");
    program.env("TERM", "xterm-256color");
    program.env("TERM_PROGRAM", "rex");
    program.env("REX_BLOCK", "test-pane");
    program.env(INNER, "yes");
    let mut child = pty.slave.spawn_command(program).unwrap();
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let mut writer = pty.master.take_writer().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let pump = std::thread::spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(n @ 1..) = reader.read(&mut bytes) {
            if send.send(bytes[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut output = Vec::new();
    let mut see = |word: &str| {
        while !String::from_utf8_lossy(&output).contains(word) {
            if let Ok(bytes) = receive.recv_timeout(Duration::from_secs(8)) {
                output.extend(bytes);
            } else {
                let _ = child.kill();
                let _ = child.wait();
                panic!("Missing {word} in {}", String::from_utf8_lossy(&output));
            }
        }
        output.len()
    };
    see("ready-22 80");
    see("F6 Details");
    writer.write_all(b"dr\x1b[17~").unwrap();
    see("open-8 80");
    let whole = see("Esc close");
    // At both 23 and 22 rows the reader leaves the client seven.
    // The second resize can still have erased its picture.
    let resize = |rows| {
        pty.master
            .resize(PtySize {
                rows,
                cols: 80,
                ..PtySize::default()
            })
            .unwrap();
    };
    resize(23);
    let split = see("split-7 80");
    resize(22);
    see("paint-7 80");
    writer.write_all(b"discard\r\x1b[17~").unwrap();
    see("back-20 80");
    writer.write_all(b"aft").unwrap();
    see("last-draft");
    let status = child.wait().unwrap();
    pump.join().unwrap();
    output.extend(receive.try_iter().flatten());
    assert!(status.success(), "{}", String::from_utf8_lossy(&output));
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(&output[..whole]);
    screen.resize(23, 80);
    screen.feed(&output[whole..split]);
    screen.resize(22, 80);
    screen.feed(&output[split..]);
    let text = screen.visible_lines().join("\n");
    assert!(!text.contains("F6 Details"), "{text}");
}

const WHOLE: TermSize = TermSize { rows: 24, cols: 80 };
const SHORT: [&str; 2] = ["Yes", "No"];
/// Each of these needs a row of its own.
const LONG: [&str; 2] = [
    "Remove every build that is older than a month",
    "Keep the builds and remove the archive instead",
];
/// The sh lines of `awaits TEST`, which goes on after a few seconds in any case.
const AWAITS: &str = "awaits() { n=0; until eval \"$1\" || [ $n -gt 500 ]; do\n\
     n=$((n+1)); sleep 0.01; done; }\n";

fn asks(labels: &[&str]) -> Asks {
    Asks {
        needs: vec![question("q", labels)],
        ..Asks::default()
    }
}

/// The rows that such a question takes.
fn height(labels: &[&str]) -> u16 {
    let rows = asking(vec![question("q", labels)]);
    u16::try_from(rows.latest().lines.len()).unwrap()
}

/// A session of one login, which asks a question. Its client runs `body` in `dir`.
fn session(dir: &Path, body: &str) -> (PtySessionRunner<LocalPoolStore>, Rows) {
    let store = LocalPoolStore::in_memory();
    let login = claude_account("claude:a", &dir.join("a"), AccountReadiness::Ready);
    store.upsert_account(login).unwrap();
    let script = dir.join("client.sh");
    let body = format!(
        "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n{AWAITS}cd '{}'\n{body}",
        dir.display()
    );
    write_script(&script, &body);
    let program = script.to_string_lossy().into_owned();
    let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy());
    config.pace = Pace::default().faster(10);
    let runner = PtySessionRunner::new(config, store).with_spawn_customizer(move |_, mut spec| {
        spec.program = program.clone();
        spec.argv.clear();
        spec.env.clear();
        spec
    });
    let rows = runner.approval_control.below.clone();
    rows.set(asks(&SHORT));
    (runner, rows)
}

/// What stands on the terminal after all this. Nothing of the question does, and the shell has
/// every row.
fn left_on_the_terminal(bytes: &[u8]) -> String {
    let words = "Which folder may I remove?";
    assert!(String::from_utf8_lossy(bytes).contains(words));
    let mut terminal = VtScreen::new(WHOLE.rows.into(), WHOLE.cols.into(), 0);
    terminal.feed(bytes);
    let text = terminal.visible_lines().join("\n");
    assert!(!text.contains(words), "{text}");
    terminal.feed(b"\x1b[24;1Hlast\r\n");
    assert_eq!(terminal.visible_lines()[22], "last", "{text}");
    text
}

// [queue.first]
#[test]
fn a_question_has_its_rows_until_the_session_ends() {
    let dir = unique_temp_dir("question-rows");
    let body = "awaits '[ \"$(stty size)\" != \"24 80\" ]'\nprintf 'It has %s.' \"$(stty size)\"\n";
    let (runner, _) = session(&dir, body);
    let out = BufWriter::default();
    let outcome = runner
        .with_size_source(|| Some(WHOLE))
        .run_with_writer(out.clone(), None)
        .expect("session runs");
    assert_eq!(outcome.exit_code, 0, "{}", out.text());
    let text = left_on_the_terminal(out.text().as_bytes());
    let rows = WHOLE.rows - height(&SHORT);
    assert!(text.contains(&format!("It has {rows} 80.")), "{text}");
}

/// `vapor claude -p "Sum it up" >report` has the terminal for its input only. The session has a
/// program of its own here, so that this one keeps its output.
// [queue.first]
#[test]
fn a_question_never_stands_in_a_report() {
    const FOLDER: &str = "VAPOR_TEST_WRITES_A_REPORT";
    if let Some(dir) = std::env::var_os(FOLDER).map(PathBuf::from) {
        let (runner, _) = session(&dir, "printf 'All done.'\nsleep 0.1\n");
        runner.run_interactive().expect("session runs");
        return;
    }
    let dir = unique_temp_dir("question-report");
    let size = PtySize {
        rows: WHOLE.rows,
        cols: WHOLE.cols,
        ..PtySize::default()
    };
    let terminal = native_pty_system().openpty(size).unwrap();
    let mut program = CommandBuilder::new("/bin/sh");
    program.args(["-c", "exec \"$0\" \"$1\" --exact >report 2>&1"]);
    program.arg(std::env::current_exe().unwrap());
    program.arg("swap::tests::rows_below::a_question_never_stands_in_a_report");
    program.env(FOLDER, dir.as_os_str());
    program.cwd(dir.as_os_str());
    let ended = terminal.slave.spawn_command(program).unwrap().wait();
    let report = fs::read_to_string(dir.join("report")).unwrap();
    assert!(ended.unwrap().success(), "{report}");
    assert!(report.contains("All done."), "{report}");
    assert!(!report.contains("Which folder may I remove?"), "{report}");
}

#[test]
fn a_client_draws_again_when_the_terminal_has_moved_its_picture() {
    // The question gets longer in the moment in which the terminal gets more rows, so the
    // client keeps its size.
    let (short, long) = (height(&SHORT), height(&LONG));
    assert!(short < long);
    let dir = unique_temp_dir("moved-picture");
    let body = "trap 'echo >draws' WINCH\nawaits '[ \"$(stty size)\" = \"18 80\" ]'\n\
                sleep 0.05\nrm -f draws\necho >ready\n\
                awaits '[ -f draws ]'\n[ -f draws ] && printf 'It drew again.'\n";
    let (runner, rows) = session(&dir, body);
    let ready = dir.join("ready");
    let grown = AtomicBool::new(false);
    let out = BufWriter::default();
    let outcome = runner
        .with_size_source(move || {
            let more = ready.exists();
            if more && !grown.swap(true, Ordering::Relaxed) {
                rows.set(asks(&LONG));
            }
            let rows = 18 + if more { long } else { short };
            Some(TermSize { rows, ..WHOLE })
        })
        .run_with_writer(out.clone(), None)
        .expect("session runs");
    assert_eq!(outcome.exit_code, 0, "{}", out.text());
    assert!(out.text().contains("It drew again."), "{}", out.text());
}

#[test]
#[ignore = "waits for a real PTY handoff and the first client to exit (scripts/long-tests.sh)"]
fn the_next_logins_client_never_has_the_rows_of_a_question() {
    let dir = unique_temp_dir("question-handoff");
    let store = LocalPoolStore::in_memory();
    for id in ["codex:a", "codex:b"] {
        let home = dir.join(id.replace(':', "-"));
        fs::create_dir_all(&home).unwrap();
        store
            .upsert_account(codex_account(id, id, &home, false))
            .unwrap();
    }
    let start = format!(
        "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n{AWAITS}cd '{}'\n",
        dir.display()
    );
    let limited = dir.join("limited.sh");
    let limit = handoff_limit_file(&dir);
    write_script(
        &limited,
        &format!("{start}cat '{limit}'\nwhile IFS= read -r line; do :; done\n"),
    );
    let next = dir.join("next.sh");
    let idle = frame_file(&dir, "idle", vapor_vt::samples::CODEX_IDLE);
    write_script(
        &next,
        &format!(
            "{start}tty >tty\nstty -echo\n\
             printf '\\033[?1049h\\033[?1000h\\033[?1006h\\033[>7u'\ncat '{idle}'\n\
             IFS= read -r line || exit 1\n\
             printf '\\033[2J\\033[HIt goes on.'\nawaits '[ -f looked ]'\n"
        ),
    );
    let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy());
    config.handoff_dir = dir.join("handoffs");
    config.pace.enter_delay = Duration::from_millis(10);
    let programs = [&limited, &next].map(|path| path.to_string_lossy().into_owned());
    let runner =
        PtySessionRunner::new(config, store).with_spawn_customizer(move |login, mut spec| {
            spec.program = programs[usize::from(login.id.0 == "codex:b")].clone();
            spec.argv.clear();
            spec
        });
    runner.approval_control.below.set(asks(&SHORT));
    let size: Arc<Mutex<String>> = Arc::default();
    let (seen, folder) = (Arc::clone(&size), dir.to_path_buf());
    let out = BufWriter::default();
    let outcome = runner
        .with_size_source(|| Some(WHOLE))
        .with_event_callback(move |event| {
            if let PoolEvent::HandoffCommitted(_) = event {
                // The session stands still here, so the client has the size it was given.
                let size = std::process::Command::new("/bin/sh")
                    .args(["-c", "stty size <\"$(cat tty)\""])
                    .current_dir(&folder)
                    .output()
                    .unwrap();
                *seen.lock().unwrap() = String::from_utf8(size.stdout).unwrap();
                fs::write(folder.join("looked"), "").unwrap();
            }
        })
        .run_with_writer(out.clone(), None)
        .expect("session runs");
    assert_eq!(outcome.exit_code, 0, "{}", out.text());
    assert_eq!(outcome.active_account_id, AccountId("codex:b".into()));
    let size = size.lock().unwrap();
    let rows: u16 = size.split(' ').next().unwrap().parse().unwrap();
    // It has one row less for a moment when it should draw everything again.
    let above = WHOLE.rows - height(&SHORT);
    assert!((above - 1..=above).contains(&rows), "{size}");
    left_on_the_terminal(out.text().as_bytes());
}

/// The new release takes the place of this program, so the session runs in one of its own.
// [queue.person-answers]
#[test]
#[ignore = "waits until an idle session has looked for a new release (scripts/long-tests.sh)"]
fn a_session_stays_where_it_is_while_somebody_answers() {
    const FOLDER: &str = "VAPOR_TEST_ANSWERS_BEFORE_A_MOVE";
    let Some(dir) = std::env::var_os(FOLDER).map(PathBuf::from) else {
        let dir = unique_temp_dir("question-move");
        let program = dir.join("next-release");
        write_script(
            &program,
            &format!(
                "#!/bin/sh\n{AWAITS}cd '{}'\n\
                 if [ \"$1\" = __handover-check ]; then echo >asked; awaits '[ -s begun ]'; exit 0; fi\n\
                 cp begun moved\n",
                dir.display()
            ),
        );
        let test = "swap::tests::rows_below::a_session_stays_where_it_is_while_somebody_answers";
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--ignored"])
            .env(FOLDER, dir.as_os_str())
            .env("VAPOR_HANDOVER_PROGRAM", &program)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(ended.success());
        let moved = fs::read_to_string(dir.join("moved")).unwrap_or_default();
        assert_eq!(moved, "and is done");
        left_on_the_terminal(&fs::read(dir.join("terminal")).unwrap());
        return;
    };
    let idle = frame_file(&dir, "idle", vapor_vt::samples::CLAUDE_IDLE);
    let (runner, rows) = session(&dir, &format!("cat '{idle}'\ncat >/dev/null\n"));
    let folder = dir.clone();
    std::thread::spawn(move || {
        let begun = folder.join("begun");
        while !folder.join("asked").exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Somebody turns to the question while the new release says whether it takes the session.
        assert_eq!(rows.sort(b"\x11", false), b"");
        assert!(rows.here());
        fs::write(&begun, "has begun").unwrap();
        std::thread::sleep(Duration::from_millis(400));
        fs::write(&begun, "and is done").unwrap();
        assert_eq!(rows.sort(b"\x11", false), b"");
    });
    let terminal = fs::File::create(dir.join("terminal")).unwrap();
    let outcome = runner
        .with_size_source(|| Some(WHOLE))
        .with_release_handover(Box::new(Default::default))
        .run_with_writer(terminal, None);
    panic!("the session ended without a move: {outcome:?}");
}
