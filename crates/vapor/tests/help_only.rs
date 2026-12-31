// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Somebody who asks for help or for a version gets a text. Vapor asks no daemon for it, takes
//! no login, starts no other program, and writes no file. A word that a command doesn't know is
//! an error.

use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use vapor::completions::{COMMANDS, Shell, generate};
use vapor_test_support::write_executable;

const CLIENTS: [&str; 3] = ["claude", "codex", "agy"];

struct Ran {
    typed: String,
    output: Output,
    /// Somebody connected to the daemon's address.
    asked: bool,
    /// What is in the home folder afterwards. It was empty.
    left: Vec<String>,
}

impl Ran {
    fn said(&self) -> String {
        String::from_utf8_lossy(&self.output.stdout).into_owned()
    }

    fn complained(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    fn exit(&self) -> Option<i32> {
        self.output.status.code()
    }

    fn touched_nothing(&self) -> bool {
        !self.asked && self.left.is_empty()
    }
}

/// `vapor` beside stand-ins for each program that it could start. A client and Vapor Trail print
/// how they were started. Each other one leaves a file in the home folder.
fn programs() -> TempDir {
    let vapor = Path::new(env!("CARGO_BIN_EXE_vapor"));
    let dir = tempfile::tempdir_in(vapor.parent().unwrap()).unwrap();
    std::fs::hard_link(vapor, dir.path().join("vapor")).unwrap();
    let speaks = "#!/bin/sh\necho \"${0##*/} $*\"\n";
    for name in CLIENTS.iter().chain([&vapor_providers::trail::EXECUTABLE]) {
        write_executable(dir.path().join(name), speaks, 0o755);
    }
    let leaves = "#!/bin/sh\necho \"$0 $*\" >> \"$HOME/started\"\n";
    for name in [
        "launchctl",
        "systemctl",
        "rex",
        "opencode",
        "ollama",
        "vapord",
    ] {
        write_executable(dir.path().join(name), leaves, 0o755);
    }
    dir
}

async fn run(programs: &Path, typed: String) -> Ran {
    let home = tempfile::tempdir().unwrap();
    let daemon = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", daemon.local_addr().unwrap());
    let mut vapor = Command::new(programs.join("vapor"));
    vapor
        .args(typed.split(' '))
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", programs)
        .env("VAPOR_DAEMON_URL", url)
        .current_dir(home.path())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(20), vapor.output());
    tokio::pin!(output);
    let mut asked = false;
    let output = loop {
        tokio::select! {
            biased;
            // The connection closes at once, so the command doesn't wait for an answer.
            _ = daemon.accept() => asked = true,
            output = &mut output => break output,
        }
    };
    let output = output.unwrap_or_else(|_| panic!("`vapor {typed}` didn't end"));
    let left = std::fs::read_dir(home.path()).unwrap();
    Ran {
        typed,
        output: output.unwrap(),
        asked,
        left: left
            .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
    }
}

/// Runs each command with a home folder and a daemon's address of its own.
async fn run_all(typed: impl IntoIterator<Item = String>) -> Vec<Ran> {
    let programs = Arc::new(programs());
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let turns = Arc::new(Semaphore::new(cpus));
    let mut runs = JoinSet::new();
    for typed in typed {
        let (programs, turns) = (Arc::clone(&programs), Arc::clone(&turns));
        runs.spawn(async move {
            let _turn = turns.acquire().await.unwrap();
            run(programs.path(), typed).await
        });
    }
    runs.join_all().await
}

/// Every command of Vapor's own with each of its parts, as somebody types it.
fn commands() -> Vec<String> {
    let mut all = Vec::new();
    for command in COMMANDS.iter().filter(|c| !CLIENTS.contains(&c.name)) {
        all.push(command.name.to_owned());
        let parts = command.subcommands.iter();
        all.extend(parts.map(|part| format!("{} {part}", command.name)));
    }
    // The completions leave these out.
    all.extend(
        [
            "--here",
            "home",
            "tui",
            "sessions input",
            "rex recovery on",
            "rex recovery off",
            "rex restore",
            "opencode setup login",
            "history auto-summaries check",
            "history auto-summaries on",
            "mission worker start",
            "mission worker stop",
            "notification show",
            "notification answer",
            "presence set",
            "attention take",
            "approve-hook",
            "native-resume-wrapper",
        ]
        .map(String::from),
    );
    all
}

#[tokio::test]
async fn a_bug_draft_uses_only_build_facts_and_cannot_submit() {
    for ran in
        run_all(["bug", "bug --json", "bug --send", "bug --json private"].map(String::from)).await
    {
        assert!(ran.touched_nothing(), "{}", ran.typed);
        match ran.typed.as_str() {
            "bug" => {
                assert_eq!(ran.exit(), Some(0));
                assert!(
                    ran.said()
                        .contains("https://github.com/vaportown/vapor/issues/new?")
                );
                assert!(
                    ran.said()
                        .contains("https://github.com/vaportown/vapor/security/policy")
                );
            }
            "bug --json" => {
                assert_eq!(ran.exit(), Some(0));
                let draft: serde_json::Value = serde_json::from_str(&ran.said()).unwrap();
                let body = format!(
                    "<!-- Public issue. Leave out private text, paths, logs, and credentials. -->\n\
                     Vapor {} on {} ({})\n\n## Steps to reproduce\n\n1. \n\n## Expected\n\n\n## Actual\n\n",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                );
                assert_eq!(draft["body_md"], body);
                let query = draft["issue_url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("https://github.com/vaportown/vapor/issues/new?")
                    .unwrap();
                let fields: Vec<_> = form_urlencoded::parse(query.as_bytes())
                    .into_owned()
                    .collect();
                assert_eq!(fields, [("body".to_owned(), body)]);
            }
            _ => {
                assert_eq!(ran.exit(), Some(2));
                assert!(ran.said().is_empty() && !ran.complained().contains("private"));
            }
        }
    }
}

#[tokio::test]
async fn every_command_prints_its_help_and_does_nothing_else() {
    let typed = commands().into_iter().map(|command| command + " --help");
    let typed = typed.chain(
        [
            "--help",
            "-h",
            "help",
            // Nothing else in the command counts, also not a mistake or a flag without its value.
            "harness import foo --help",
            "harness add --email --help",
            "daemon install --listen -h",
            "event ls --after --help",
            "history forget --help",
            "search -h words",
            "dispatch fix the build --help",
            "ask which one -h",
        ]
        .map(String::from),
    );
    let mut wrong = Vec::new();
    for ran in run_all(typed).await {
        let words = ran.said();
        // Vapor Trail prints its own.
        let help = words.contains("vapor ") || words.contains(vapor_providers::trail::EXECUTABLE);
        if ran.exit() != Some(0) || !help || !ran.touched_nothing() {
            let (typed, asked, left, output) = (&ran.typed, ran.asked, &ran.left, &ran.output);
            let error = String::from_utf8_lossy(&output.stderr);
            wrong.push(format!(
                "vapor {typed}: {}, asked the daemon: {asked}, left {left:?}, {error}",
                output.status
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn vapor_prints_its_own_version_and_does_nothing_else() {
    let expected = format!("vapor {}\n", env!("CARGO_PKG_VERSION"));
    for ran in run_all(["--version", "-V", "version"].map(String::from)).await {
        assert_eq!(ran.exit(), Some(0), "vapor {}: {:?}", ran.typed, ran.output);
        assert_eq!(ran.said(), expected, "vapor {}", ran.typed);
        assert!(ran.complained().is_empty(), "vapor {}", ran.typed);
        assert!(
            ran.touched_nothing(),
            "vapor {}: asked={} left={:?}",
            ran.typed,
            ran.asked,
            ran.left
        );
    }
}

#[tokio::test]
async fn a_client_prints_its_own_help_and_version() {
    let expected = [
        ("claude --help", "claude --help"),
        ("claude -h", "claude -h"),
        ("claude --version", "claude --version"),
        ("claude -v", "claude -v"),
        ("claude mcp add --help", "claude mcp add --help"),
        ("claude --here --no-primer --help", "claude --help"),
        ("claude --approvals off --session s-1 -v", "claude -v"),
        ("codex --help", "codex --help"),
        ("codex exec --help", "codex exec --help"),
        ("codex -V", "codex -V"),
        ("agy --help", "agy --help"),
        ("agy --version", "agy --version"),
        ("antigravity -h", "agy -h"),
    ];
    for ran in run_all(expected.map(|(typed, _)| typed.to_owned())).await {
        let (_, client) = expected
            .iter()
            .find(|(typed, _)| *typed == ran.typed)
            .unwrap();
        assert_eq!(ran.said(), format!("{client}\n"), "{:?}", ran.output);
        assert!(ran.touched_nothing(), "vapor {}", ran.typed);
    }
    // Vapor runs one version of OpenCode, so it knows which.
    for ran in run_all(["opencode --version".to_owned()]).await {
        assert_eq!(ran.said().split('.').count(), 3, "{:?}", ran.output);
        assert!(ran.touched_nothing(), "vapor {}", ran.typed);
    }
}

#[tokio::test]
async fn a_word_that_a_command_does_not_know_is_an_error_that_says_what_it_takes() {
    let expected = [
        (
            "harness import foo",
            "error: unexpected argument `foo` for `vapor harness import`\n\
             usage: vapor harness import\n",
        ),
        (
            "harness unhold claude:work --for 2h",
            "error: unexpected argument `--for` for `vapor harness unhold`\n\
             usage: vapor harness unhold <harness-id>\n",
        ),
        (
            "daemon stop --force",
            "error: unexpected argument `--force` for `vapor daemon stop`\n\
             usage: vapor daemon start | restart [--force] | stop | uninstall | status\n",
        ),
        (
            "doctor --fix",
            "error: unknown flag `--fix` for `vapor doctor`\n\
             usage: vapor doctor [--json]\n",
        ),
        // It says so itself.
        (
            "search --all words",
            "error: usage: vapor search <query> [--project <name>]\n",
        ),
    ];
    for ran in run_all(expected.map(|(typed, _)| typed.to_owned())).await {
        let (_, error) = expected
            .iter()
            .find(|(typed, _)| *typed == ran.typed)
            .unwrap();
        assert_eq!(ran.complained(), *error, "vapor {}", ran.typed);
        assert_eq!(ran.exit(), Some(2), "vapor {}", ran.typed);
        assert!(!ran.asked && ran.said().is_empty(), "vapor {}", ran.typed);
    }
    // Whatever the command, it does nothing with a flag that nobody knows.
    let typed = commands().into_iter().filter(|command| {
        // Vapor Trail reads its own flags, and only programs type the next two. `help` answers
        // with everything.
        let first = command.split(' ').next().unwrap();
        !["trail", "approve-hook", "native-resume-wrapper", "help"].contains(&first)
            // Older versions of clients and of Vapor still start these with more words.
            && !["presence", "attention"].contains(&first)
    });
    let typed = typed.map(|command| format!("{command} --no-such-flag"));
    // Nor with a word after a command that takes none.
    let typed = typed.chain(
        [
            "harness ls foo",
            "harness switch claude:work foo",
            "daemon status foo",
            "daemon restart --force foo",
            "mission list foo",
            "notification status foo",
            "version foo",
        ]
        .map(String::from),
    );
    let ignored: Vec<_> = run_all(typed)
        .await
        .into_iter()
        .filter(|ran| ran.exit() == Some(0) || ran.asked || ran.complained().is_empty())
        .map(|ran| format!("vapor {}: {:?}", ran.typed, ran.output))
        .collect();
    assert!(ignored.is_empty(), "{}", ignored.join("\n"));
}

/// [missions.start-once] Looking at the template never starts the daemon or a worker.
#[tokio::test]
async fn shepherd_mission_previews_the_schedule_without_starting_work() {
    let programs = programs();
    let preview = run(programs.path(), "shepherd mission --json".into()).await;
    assert_eq!(preview.exit(), Some(0), "{:?}", preview.output);
    assert!(preview.touched_nothing());
    let plan: serde_json::Value = serde_json::from_str(&preview.said()).unwrap();
    assert_eq!(plan["model"], "sol");
    assert_eq!(plan["effort"], "low");
    assert_eq!(plan["every_secs"], 7200);
    assert_eq!(plan["max_workers"], 1);
    let brief = plan["brief"].as_str().unwrap();
    assert!(brief.contains("vapor doctor"));
    assert!(brief.contains("vapor mission log --result"));
    for bad in [
        "--enable --every 0h",
        "--enable --enable",
        "--enable --model local",
        "--enable extra",
    ] {
        let failed = run(programs.path(), format!("shepherd mission {bad}")).await;
        assert_ne!(failed.exit(), Some(0));
        assert!(failed.touched_nothing());
    }
}

/// [shepherd.disk] A decision is local even on first use, on a mistake, and
/// when a requested folder does not exist. Nothing creates the scratch tree.
#[tokio::test]
async fn shepherd_checks_the_requested_volume_without_starting_work() {
    let programs = programs();
    let cmd = "shepherd check --scratch 1MiB --reserve 0B --dir missing/target";
    let first = run(programs.path(), format!("{cmd} --json")).await;
    assert_eq!(first.exit(), Some(0), "{:?}", first.output);
    assert!(first.touched_nothing());
    let report: serde_json::Value = serde_json::from_str(&first.said()).unwrap();
    assert_eq!(report["status"], "fits");
    assert_eq!(report["source"], "ancestor");
    assert_eq!(report["scratch_bytes"], 1 << 20);
    assert_eq!(
        report["remaining_bytes"],
        report["available_bytes"].as_u64().unwrap() - (1 << 20)
    );
    assert!(report["age_ms"].is_u64());
    assert!(!first.said().contains("missing"));

    let cases = [
        ("shepherd check --scratch 1B --reserve 0B", 0, "Fits"),
        (
            "shepherd check --scratch 18446744073709551615B --reserve 0B",
            1,
            "Short",
        ),
        (
            "shepherd check --scratch unknown --reserve 1GiB",
            3,
            "Unknown",
        ),
        (
            "shepherd check --scratch 1GiB --reserve 0B --dir missing/../other",
            3,
            "Unknown",
        ),
        ("shepherd check --scratch -1 --reserve 0B", 2, ""),
        ("shepherd check --scratch 1GiB --reserve 0B --run", 2, ""),
    ];
    for (typed, exit, message) in cases {
        let result = run(programs.path(), typed.to_owned()).await;
        assert_eq!(result.exit(), Some(exit), "{typed}: {:?}", result.output);
        assert!(result.touched_nothing(), "{typed}: {:?}", result.left);
        assert!(
            result.said().starts_with(message),
            "{typed}: {}",
            result.said()
        );
    }
}

#[test]
fn an_unreadable_scratch_argument_is_a_usage_error_without_the_argument() {
    use std::os::unix::ffi::OsStrExt;
    let home = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_vapor"))
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .args([
            "shepherd",
            "check",
            "--scratch",
            "1B",
            "--reserve",
            "0B",
            "--dir",
        ])
        .arg(std::ffi::OsStr::from_bytes(b"private-target-\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("UTF-8"));
    assert!(!error.contains("private-target"));
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

// [screen.person-only] [screen.widths]
#[tokio::test]
async fn layout_inspection_works_offline_without_writing_a_preference() {
    let commands = [
        "layout list --json",
        "layout show --json",
        "layout preview checks --size 60x30 --size 92x30 --size 218x60 --json",
        "layout preview checks --size 60x30 --keep-model --json",
        "layout preview checks --size 60x30 --size 92x30 --size 218x60 --search --json",
        "layout preview checks --size 60x30 --size 92x30 --size 218x60 --search --keep-model --json",
        "layout preview pull --json",
        "layout preview checks --size 30000x90 --json",
        "layout apply checks --json",
    ];
    for ran in run_all(commands.map(str::to_owned)).await {
        assert!(ran.touched_nothing(), "{}", ran.typed);
        let value: serde_json::Value = serde_json::from_str(&ran.said()).unwrap();
        assert_eq!(value["version"], 1);
        let which = commands.iter().position(|arg| *arg == ran.typed).unwrap();
        if which >= 7 {
            assert_eq!(ran.exit(), Some(2));
            assert_eq!(value["ok"], false);
            assert!(value["error"].is_string());
            continue;
        }
        assert_eq!(ran.exit(), Some(0), "{}", ran.typed);
        assert_eq!(value["ok"], true);
        match which {
            0 => assert_eq!(value["styles"].as_array().unwrap().len(), 3),
            1 => assert_eq!(value["saved"], "default"),
            _ => {
                assert_eq!(value["source"], "sample");
                assert_eq!(value["applied"], false);
                let samples = value["samples"].as_array().unwrap();
                for view in samples {
                    assert_eq!(view["behavior_unchanged"], true, "{}", ran.typed);
                }
                let first = &samples[0];
                match which {
                    2 | 3 => {
                        assert_eq!(value["keep_model"], which == 3);
                        // The grid now has room without replacing a model.
                        for view in samples {
                            assert_eq!(view["hidden"], 0);
                            assert_eq!(view["shown"], 1);
                            assert_eq!(view["models_replaced"], 0);
                            assert!(view["changes"][0]["before"].is_null());
                            assert_eq!(view["changes"][0]["after"], "2/7");
                            assert_eq!(view["changes"][0]["tap_session"], "s2");
                        }
                    }
                    4 | 5 => {
                        // An expanded search can use its optional model column.
                        // Keeping the model leaves no spare space at 60 columns.
                        assert_eq!(value["search"], true);
                        assert_eq!(value["keep_model"], which == 5);
                        if which == 4 {
                            assert_eq!(first["models_replaced"], 1);
                            assert_eq!(first["changes"][0]["before"], "Opus");
                            assert_eq!(first["changes"][0]["after"], "2/7");
                            assert_eq!(first["changes"][0]["tap_session"], "s2");
                        } else {
                            assert_eq!(first["hidden"], 1);
                            assert_eq!(first["shown"], 0);
                            assert_eq!(first["models_replaced"], 0);
                        }
                        for view in &samples[1..] {
                            assert_eq!(view["shown"], 1);
                            assert_eq!(view["changes"][0]["tap_session"], "s2");
                        }
                    }
                    _ => assert_eq!(samples[1]["changes"][0]["after"], "#418"),
                }
            }
        }
    }
}

#[test]
fn view_samples_and_previews_share_the_document_format_without_a_daemon() {
    use std::io::Write;
    let programs = programs();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], data: &[u8]| {
        let mut child = std::process::Command::new(programs.path().join("vapor"))
            .arg("view")
            .args(args)
            .env_clear()
            .env("PATH", programs.path())
            .env("HOME", home.path())
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(data).unwrap();
        child.wait_with_output().unwrap()
    };
    let inspect = run(&["inspect"], &[]);
    let contract: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    for (i, kind) in ["compare", "choices"].iter().enumerate() {
        let sample = run(&["sample", kind], &[]);
        assert!(sample.status.success(), "{sample:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&sample.stdout).unwrap(),
            contract["examples"][i]
        );
        let preview = run(
            &[
                "preview", "--size", "27x12", "--size", "92x30", "--size", "144x40", "--json",
            ],
            &sample.stdout,
        );
        assert!(preview.status.success(), "{preview:?}");
        let conversation = run(
            &["preview", "--conversation", "--json", "--size", "40x24"],
            &sample.stdout,
        );
        let screen: serde_json::Value = serde_json::from_slice(&conversation.stdout).unwrap();
        assert_eq!(screen[0]["panel_width"], 37);
        assert!(screen[0]["inline_items"].as_u64().unwrap() > 0);
        let pages: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
        assert_eq!(pages[0]["inline_items"], 0);
        assert_eq!(pages[1]["panel_width"], 40);
        assert!(pages[2]["inline_items"].as_u64().unwrap() > 0);
    }
    for args in [&["preview", "--size", "0x1"][..], &["accept"], &["publish"]] {
        assert!(!run(args, &[]).status.success());
    }
    assert!(std::fs::read_dir(home.path()).unwrap().next().is_none());
}

// [shepherd.disk] Grid handles admission separately from the disk check.
#[tokio::test]
async fn grid_forwards_the_command_without_opening_vapor() {
    let dir = programs();
    let missing = run(dir.path(), "grid status".into()).await;
    assert_ne!(missing.exit(), Some(0));
    let install = "brew install vaportown/tap/vapor-grid";
    assert!(
        missing
            .complained()
            .contains("https://vapor.town/grid#install")
    );
    assert!(missing.complained().contains(install));
    assert!(missing.complained().contains("Linux"));
    assert!(
        missing
            .complained()
            .contains("vapor-grid/releases/latest/download/install.sh")
    );
    assert!(!missing.complained().contains("python"));
    let grid = COMMANDS.iter().find(|cmd| cmd.name == "grid").unwrap();
    for subcommand in ["save", "check", "setup", "allow", "connect"] {
        assert!(grid.subcommands.contains(&subcommand));
    }
    assert!(generate(Shell::Fish).contains("__fish_seen_subcommand_from grid' -l remote"));
    assert!(missing.touched_nothing());
    let help = run(dir.path(), "grid --help".into()).await;
    assert_eq!(help.exit(), Some(0));
    assert!(help.said().contains(install));
    assert!(help.said().contains("vapor grid check [NAME]"));
    let output = help.said();
    let (_, server) = output.split_once("vapor grid setup HOST").unwrap();
    let (approval, client) = server.split_once("Back on this computer").unwrap();
    assert!(approval.contains("On the server"));
    assert!(approval.contains("~/.local/bin/vapor-grid allow NAME -- COMMAND"));
    assert!(client.contains("vapor grid connect HOST NAME -- COMMAND"));
    assert!(client.contains("vapor grid check --remote NAME"));
    assert!(help.said().contains("npm test"));
    assert!(help.touched_nothing());
    write_executable(
        dir.path().join("vapor-grid"),
        "#!/bin/sh\nprintf '<%s>' \"$@\"\nexit 75\n",
        0o755,
    );
    let check = run(dir.path(), "grid check web".into()).await;
    assert_eq!(check.said(), "<check><web>");
    assert_eq!(check.exit(), Some(75));
    assert!(check.touched_nothing());
    let remote = run(dir.path(), "grid check --remote web".into()).await;
    assert_eq!(remote.said(), "<check><--remote><web>");
    assert_eq!(remote.exit(), Some(75));
    assert!(remote.touched_nothing());
    let ran = run(dir.path(), "grid run -- echo * --help".into()).await;
    assert_eq!(ran.said(), "<run><--><echo><*><--help>");
    assert_eq!(ran.exit(), Some(75));
    assert!(ran.touched_nothing());
    let help = run(dir.path(), "grid run --help".into()).await;
    assert!(help.said().contains("vapor grid"));
    assert_eq!(help.exit(), Some(0));
    assert!(help.touched_nothing());
}
