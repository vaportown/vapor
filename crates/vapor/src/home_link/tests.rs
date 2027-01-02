//! A stand-in daemon on a loopback port of its own.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use vapor_proto::home::{Home, HomeChange};

/// Only here so that a broken link fails the test instead of hanging it.
const PATIENCE: Duration = Duration::from_secs(20);

fn link(at: SocketAddr) -> Daemon {
    Daemon {
        at: DaemonEndpoint::parse(&format!("http://{at}")).unwrap(),
        token: Arc::new(|| Ok("person-token".into())),
        start: None,
        installation: None,
        restarted: false,
        reply_within: PATIENCE,
        line_limit: 4096,
        tries: u8::MAX,
        feed_limit: FeedLimit::default(),
        looks: Mutex::default(),
    }
}

fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    (listener, at)
}

/// Accepts one request. Returns its socket, head, and body.
fn accept(listener: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    loop {
        let (socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).unwrap() > 0 {}
        // A link without a token connects only to see whether the daemon runs.
        if head.is_empty() {
            continue;
        }
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        return (reader.into_inner(), head, body);
    }
}

/// Every request has the person's token, and names this process.
fn is_from_this_screen(head: &str) {
    let process = format!("\r\n{}: {}\r\n", wire::PROCESS, std::process::id());
    for line in ["\r\nAuthorization: Bearer person-token\r\n", &process] {
        assert!(head.contains(line), "{head}");
    }
}

fn all() -> String {
    let event = HomeEvent::All(Box::new(Home::empty()));
    format!("{}\n", serde_json::to_string(&event).unwrap())
}

fn change() -> String {
    let event = HomeEvent::Change(Box::new(HomeChange {
        version: 1,
        ..Default::default()
    }));
    format!("{}\n", serde_json::to_string(&event).unwrap())
}

fn answer(socket: &mut TcpStream, status: u16, body: &str) {
    write!(socket, "HTTP/1.0 {status} Status\r\n\r\n{body}").unwrap();
}

fn next(from: &Receiver<FromDaemon>) -> FromDaemon {
    from.recv_timeout(PATIENCE).expect("the link went quiet")
}

/// Why the daemon doesn't answer, and whether only the person can change that.
fn offline(from: &Receiver<FromDaemon>) -> (String, bool) {
    match next(from) {
        FromDaemon::Offline { words, stuck } => (words, stuck),
        other => panic!("expected Offline, got {other:?}"),
    }
}

#[test]
fn vapor_in_a_pane_asks_for_the_screen_there_and_names_its_folder() {
    let (listener, at) = listener();
    let asked = std::thread::spawn(move || {
        let (pane, folder) = (Some("b".into()), Some("/src/site".into()));
        let shown = async { link(at).show(pane, folder).await };
        runtime().unwrap().block_on(shown)
    });
    let (mut socket, head, body) = accept(&listener);
    is_from_this_screen(&head);
    let request: HomeRequest = serde_json::from_slice(&body).unwrap();
    let asks = HomeRequest::Show {
        from: Some("b".into()),
        folder: Some("/src/site".into()),
        front: false,
    };
    assert_eq!(request, asks);
    answer(
        &mut socket,
        200,
        r#"{"result":"shown","group":"g","say":"Look there."}"#,
    );
    drop(socket);
    let shown = ("g".to_owned(), Some("Look there.".to_owned()));
    assert_eq!(asked.join().unwrap(), Ok(shown));
}

fn typed(args: &[&str]) -> HomeRequest {
    HomeRequest::Run {
        client: Client::Claude,
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        folder: "/src/site".into(),
    }
}

/// What another terminal says after these answers of the daemon, and how often it started Rex.
/// `app` tells whether Rex's app came to the front.
fn elsewhere(
    answers: &[(u16, &str)],
    rex: Result<(), String>,
    app: bool,
) -> (Result<String, String>, u8) {
    let (listener, at) = listener();
    let asked = std::thread::spawn(move || {
        let mut started = 0;
        let start = async || {
            started += 1;
            rex
        };
        let said = async {
            let request = typed(&["-c", "a b"]);
            link(at).open_in(&request, start, async || app).await
        };
        let said = runtime().unwrap().block_on(said);
        (said, started)
    });
    for (status, body) in answers {
        let (mut socket, head, request) = accept(&listener);
        is_from_this_screen(&head);
        let request: HomeRequest = serde_json::from_slice(&request).unwrap();
        assert_eq!(request, typed(&["-c", "a b"]));
        answer(&mut socket, *status, body);
    }
    asked.join().unwrap()
}

#[test]
fn a_command_in_another_terminal_starts_rex_once_and_waits_for_it() {
    const SHOWN: &str = r#"{"result":"shown","group":"g"}"#;
    const NO_REX: &str = r#"{"result":"refused","why":"rex","say":"Rex isn't running."}"#;
    let opened = |say: &str| Ok(say.to_owned());
    for app in [true, false] {
        let said = elsewhere(&[(200, SHOWN)], Ok(()), app);
        assert_eq!(said, (opened("Opened in Rex."), 0));
    }
    let look = r#"{"result":"shown","group":"g","say":"It's there."}"#;
    let said = elsewhere(&[(200, NO_REX), (200, NO_REX), (200, look)], Ok(()), true);
    assert_eq!(said, (opened("It's there."), 1));
    // Vapor can't open an app on this computer.
    let said = elsewhere(&[(200, look)], Ok(()), false);
    assert_eq!(said, (opened("It's there. Open Rex to see it."), 0));
}

#[test]
fn a_command_that_cant_open_in_rex_says_what_to_do() {
    const NO_REX: &str = r#"{"result":"refused","why":"rex","say":"No."}"#;
    let stops = |answer, rex| {
        let (said, _) = elsewhere(&[answer], rex, true);
        said.unwrap_err()
    };
    // Rex can't run here, so nothing waits for it.
    let missing = stops((200, NO_REX), Err("Get Rex.".into()));
    assert_eq!(missing, "Get Rex.");
    let failed = r#"{"result":"refused","why":"failed","say":"There is no folder x."}"#;
    assert_eq!(stops((200, failed), Ok(())), "There is no folder x.");
    // A daemon from before this command.
    assert_eq!(stops((422, "unknown variant `run`"), Ok(())), OTHER_VERSION);
}

#[test]
fn a_command_in_another_terminal_starts_the_daemon() {
    let (first, at) = listener();
    drop(first);
    let mut daemon = link(at);
    let wake = |daemon: &Daemon| runtime().unwrap().block_on(daemon.wake());
    assert!(wake(&daemon).unwrap_err().contains("vapor daemon start"));
    daemon.start = Some(Arc::new(|| Err("No service.".into())));
    assert!(wake(&daemon).unwrap_err().ends_with("No service."));
    daemon.start = Some(Arc::new(move || {
        let listener = TcpListener::bind(at).map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            // The first one is asked whether it runs, the second one whether it is old.
            for _ in 0..2 {
                let (mut socket, head, _) = accept(&listener);
                assert!(head.starts_with("GET /v1/health "), "{head}");
                let version = env!("CARGO_PKG_VERSION");
                let health = serde_json::json!({"status": "ok", "version": version});
                answer(&mut socket, 200, &health.to_string());
            }
        });
        Ok(())
    }));
    assert_eq!(wake(&daemon), Ok(()));
}

#[tokio::test]
async fn a_daemon_that_hangs_keeps_no_other_terminal_waiting() {
    let (listener, at) = listener();
    let mut daemon = link(at);
    daemon.start = Some(Arc::new(|| panic!("it runs already")));
    let (received, asked) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || received.send(accept(&listener)));
    let expire = async {
        let silent = asked.await.unwrap();
        tokio::time::pause();
        tokio::time::advance(ANSWERS_WITHIN).await;
        silent
    };
    let (said, _silent) = tokio::join!(daemon.wake(), expire);
    assert!(said.unwrap_err().contains("vapor daemon restart"));
}

#[test]
fn the_whole_home_folder_is_no_folder_for_a_prompt() {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("home");
    let (work, alias) = (home.join("work"), folder.path().join("alias"));
    std::fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    let typed_in = |shell: &PathBuf| work_folder(shell.clone(), Some(alias.clone()));
    assert_eq!([&home, &alias].map(typed_in), [None, None]);
    assert_eq!(typed_in(&work), work.to_str().map(str::to_owned));
}

fn is_all(message: FromDaemon) -> bool {
    matches!(message, FromDaemon::Event(HomeEvent::All(_)))
}

#[test]
fn the_feed_carries_the_person_token_and_each_event() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let daemon = link(at);
    daemon.listen(into);
    let (mut socket, head, _) = accept(&listener);
    assert!(
        head.starts_with(&format!("{} HTTP/1.0\r\n", feed_request())),
        "{head}"
    );
    is_from_this_screen(&head);
    answer(&mut socket, 200, &(all() + &change()));
    assert!(is_all(next(&from)));
    assert!(matches!(
        next(&from),
        FromDaemon::Event(HomeEvent::Change(_))
    ));
}

#[test]
fn a_terminal_that_stops_reading_closes_the_busy_feed() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let daemon = link(at);
    daemon.listen(into);
    let (mut socket, ..) = accept(&listener);
    let body = all() + &change().repeat(100);
    answer(&mut socket, 200, &body);
    // Leave both ends open. Only a reader that has stopped will drop its sender.
    let mut count = 0;
    while let Ok(message) = from.recv_timeout(PATIENCE) {
        assert!(matches!(message, FromDaemon::Event(_)));
        count += 1;
    }
    assert!((1..101).contains(&count));
    assert_eq!(
        from.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    );
}

#[test]
#[ignore = "waits through four reconnect delays (scripts/long-tests.sh)"]
fn a_dropped_cut_bad_or_long_line_says_offline_once_and_reads_again() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let daemon = link(at);
    daemon.listen(into);
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 200, &all());
    assert!(is_all(next(&from)));
    // The daemon restarts in the middle of a line.
    socket.write_all(b"{\"type\":\"cha").unwrap();
    drop(socket);
    let (words, stuck) = offline(&from);
    assert!(words.contains("Lost the daemon") && !stuck, "{words}");
    for broken in [
        "not json\n".to_owned(),
        "x".repeat(5000) + "\n",
        String::new(),
    ] {
        let (mut socket, ..) = accept(&listener);
        // The link may hang up before all of a long line is written.
        let _ = write!(socket, "HTTP/1.0 200 OK\r\n\r\n{broken}");
    }
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 200, &all());
    // Nothing between: the outage was already reported.
    assert!(is_all(next(&from)));
}

#[test]
fn a_daemon_that_is_not_running_is_started_once_and_then_read() {
    let (first, at) = listener();
    drop(first);
    let (started, starts) = channel();
    let mut daemon = link(at);
    daemon.start = Some(Arc::new(move || {
        started.send(()).map_err(|e| e.to_string())
    }));
    // A daemon that never ran has not written the token yet.
    let token = Arc::new(std::sync::Mutex::new(None::<String>));
    let read = token.clone();
    daemon.token = Arc::new(move || read.lock().unwrap().clone().ok_or("no token yet".into()));
    let (into, from) = channel();
    daemon.listen(into);
    assert_eq!(offline(&from), (WAITING.into(), false));
    starts.recv_timeout(PATIENCE).unwrap();
    // It comes up late, and writes its token.
    let listener = TcpListener::bind(at).unwrap();
    *token.lock().unwrap() = Some("person-token".into());
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 200, &all());
    assert!(is_all(next(&from)));
    drop((socket, listener));
    offline(&from);
    assert!(starts.try_recv().is_err(), "started twice");
}

#[test]
fn a_daemon_that_stays_away_needs_the_person() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.tries = 1;
    daemon.listen(into);
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 200, &all());
    assert!(is_all(next(&from)));
    drop((socket, listener));
    // It may only restart, so the person has nothing to do for a while.
    assert!(!offline(&from).1);
    assert_eq!(offline(&from), (WAITING.into(), false));
    let (words, stuck) = offline(&from);
    assert!(
        words.contains("Run `vapor daemon start`") && stuck,
        "{words}"
    );
}

#[test]
fn only_an_older_daemon_that_cannot_serve_this_screen_makes_way() {
    let this = env!("CARGO_PKG_VERSION");
    for (version, feed, makes_way) in [
        ("0.7.85", 404, true),
        ("0.7.85", 426, true),
        // A later release may change nothing for this screen, or the daemon is only busy.
        ("0.7.85", 200, false),
        ("0.7.85", 503, false),
        // The program has to change here, or nothing does.
        ("99.0.0", 426, false),
        ("99.0.0", 404, false),
        (this, 404, false),
    ] {
        let (listener, at) = listener();
        std::thread::spawn(move || {
            loop {
                let (mut socket, head, _) = accept(&listener);
                is_from_this_screen(&head);
                if head.starts_with("GET /v1/health ") {
                    let health = format!(r#"{{"status":"ok","version":"{version}"}}"#);
                    answer(&mut socket, 200, &health);
                } else {
                    assert!(head.starts_with("GET /v1/home/feed?"), "{head}");
                    answer(&mut socket, feed, "");
                }
            }
        });
        let older = runtime().unwrap().block_on(link(at).older());
        let old = Version::parse(version).filter(|_| makes_way);
        assert_eq!(older, old, "{version} answers {feed}");
    }
    // Nothing runs there.
    let (gone, at) = listener();
    drop(gone);
    assert_eq!(runtime().unwrap().block_on(link(at).older()), None);
}

#[tokio::test]
async fn a_silent_health_request_leaves_time_for_the_restarted_screen_to_try_again() {
    let (listener, at) = listener();
    let mut daemon = link(at);
    daemon.restarted = true;
    let (received, first) = tokio::sync::oneshot::channel();
    let server = std::thread::spawn(move || {
        let (_silent, head, _) = accept(&listener);
        assert!(head.starts_with("GET /v1/health "));
        received.send(()).unwrap();
        let (mut health, head, _) = accept(&listener);
        assert!(head.starts_with("GET /v1/health "));
        answer(&mut health, 200, r#"{"status":"ok","version":"0.7.85"}"#);
        drop(health);
        let (mut feed, head, _) = accept(&listener);
        assert!(head.starts_with("GET /v1/home/feed?"));
        answer(&mut feed, 404, "");
    });
    let expire = async {
        first.await.unwrap();
        // Keep the connection open while the first probe times out.
        tokio::time::pause();
        tokio::time::advance(SOON + FIRST_WAIT).await;
        tokio::time::resume();
    };
    let (old, ()) = tokio::time::timeout(PATIENCE, async { tokio::join!(daemon.older(), expire) })
        .await
        .unwrap();
    assert_eq!(old, Version::parse("0.7.85"));
    server.join().unwrap();
}

#[test]
fn a_daemon_without_a_feed_for_it_restarts_the_screen_but_not_forever() {
    let (listener, at) = listener();
    for status in [404, 426] {
        let (into, from) = channel();
        let daemon = link(at);
        daemon.listen(into);
        let (mut socket, ..) = accept(&listener);
        answer(&mut socket, status, "");
        assert_eq!(next(&from), FromDaemon::Restart, "{status}");
    }

    // The copy that restarted meets the same daemon.
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.restarted = true;
    daemon.listen(into);
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 426, "");
    let (words, stuck) = offline(&from);
    assert!(words.contains("vapor daemon restart") && stuck, "{words}");
    // Once it has read a feed, a later update restarts it again.
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 200, &all());
    assert!(is_all(next(&from)));
    drop(socket);
    offline(&from);
    let (mut socket, ..) = accept(&listener);
    answer(&mut socket, 426, "");
    assert_eq!(next(&from), FromDaemon::Restart);
}

#[test]
fn an_installed_screen_follows_a_new_service_even_when_the_feed_format_matches() {
    follows_installed_screen("9.9.9", "9.9.9");
}

// [screen.restart]
#[test]
fn an_open_screen_follows_another_build_of_the_same_version() {
    let version = env!("CARGO_PKG_VERSION");
    follows_installed_screen(&format!("{version}+r2"), version);
}

// [screen.restart] The copy in the app has no installer marker. Sparkle
// replaces its directory while the old screen is connected to the daemon.
#[test]
fn an_app_update_reloads_the_bundled_screen_on_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let helpers = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("Vapor.app/Contents/Helpers");
    std::fs::create_dir_all(&helpers).unwrap();
    let program = helpers.join("vapor");
    let replacement = helpers.join("next");
    for file in [&program, &replacement] {
        vapor_test_support::write_executable(file, "#!/bin/sh\nexit 0\n", 0o755);
    }
    let app = AppScreen::at(&program).unwrap();
    assert!(AppScreen::at(&replacement).is_none());
    assert!(!app.replaced());
    let (listener, at) = listener();
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.installation = Some(ScreenInstall::App(app.clone()));
    daemon.listen(into);
    let (mut first, ..) = accept(&listener);
    answer(&mut first, 200, &all());
    assert!(is_all(next(&from)));
    std::fs::rename(replacement, &program).unwrap();
    drop(first);
    offline(&from);
    let (mut second, ..) = accept(&listener);
    answer(&mut second, 200, &all());
    assert_eq!(next(&from), FromDaemon::Restart);
    assert!(app.replaced());
    assert!(!AppScreen::at(&program).unwrap().replaced());

    let unrelated = activate(&test_installation(dir.path()).layout, "99.0.0");
    vapor_os::update::replace_with_symlink(&unrelated, &program).unwrap();
    assert!(!app.replaced());
}

fn test_installation(dir: &Path) -> Installation {
    let version = env!("CARGO_PKG_VERSION");
    Installation {
        layout: Layout {
            data_dir: dir.into(),
            bin_dir: dir.join("bin"),
        },
        running: Version::parse(version).unwrap(),
        folder: Some(version.into()),
    }
}

fn activate(layout: &Layout, folder: &str) -> PathBuf {
    let release = layout.versions_dir().join(folder);
    std::fs::create_dir_all(&release).unwrap();
    let program = release.join("vapor");
    vapor_test_support::write_executable(&program, "#!/bin/sh\nexit 0\n", 0o755);
    vapor_os::update::replace_with_symlink(&release, &layout.current_link()).unwrap();
    program.canonicalize().unwrap()
}

fn follows_installed_screen(folder: &str, version: &str) {
    let dir = tempfile::tempdir().unwrap();
    let install = test_installation(dir.path());
    let (listener, at) = listener();
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.installation = Some(ScreenInstall::Release(install.clone()));
    daemon.restarted = true;
    daemon.listen(into);
    let (mut first, ..) = accept(&listener);
    answer(&mut first, 200, &all());
    assert!(is_all(next(&from)));
    let program = activate(&install.layout, folder);
    drop(first);
    offline(&from);
    let (mut second, ..) = accept(&listener);
    answer(&mut second, 200, &all());
    drop(second);
    let (mut service, request, _) = accept(&listener);
    assert!(
        request.starts_with("GET /v1/health "),
        "expected a version check before another feed"
    );
    let health = format!(r#"{{"status":"ok","version":"{version}"}}"#);
    answer(&mut service, 200, &health);
    drop(service);
    assert_eq!(next(&from), FromDaemon::Restart);
    let (target, path) = install.replacement().unwrap();
    assert_eq!(path, program);
    assert!(takes_over(&target, &install.running, Some(&target)));
}

// [screen.restart]
#[test]
fn a_rebuild_takes_over_once_and_only_from_an_installed_screen() {
    let dir = tempfile::tempdir().unwrap();
    let mut install = test_installation(dir.path());
    let rebuilt = format!("{}+r2", install.running);
    let program = activate(&install.layout, &rebuilt);
    assert_eq!(
        install.replacement(),
        Some((install.running.clone(), program.clone()))
    );
    install.folder = Some(rebuilt);
    assert_eq!(install.replacement(), None);
    install.folder = None;
    assert_eq!(install.replacement(), None);
    install.folder = Some(install.running.to_string());
    std::fs::remove_file(program).unwrap();
    assert_eq!(install.replacement(), None);
}

// [screen.restart]
#[test]
fn another_name_for_the_running_build_does_not_restart_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let install = test_installation(dir.path());
    let layout = &install.layout;
    let program = activate(layout, &install.running.to_string());
    let alias = layout
        .versions_dir()
        .join(format!("{}+alias", install.running));
    vapor_os::update::symlink(program.parent().unwrap(), &alias).unwrap();
    vapor_os::update::replace_with_symlink(&alias, &layout.current_link()).unwrap();
    assert_eq!(install.replacement(), None);
}

#[test]
fn a_quiet_feed_retries_a_failed_service_check_even_before_the_first_frame() {
    let dir = tempfile::tempdir().unwrap();
    let install = test_installation(dir.path());
    activate(&install.layout, "9.9.9");
    let (listener, at) = listener();
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.installation = Some(ScreenInstall::Release(install));
    daemon.restarted = true;
    daemon.listen(into);
    let (mut screen, ..) = accept(&listener);
    answer(&mut screen, 200, "");
    let (mut busy, ..) = accept(&listener);
    answer(&mut busy, 503, "");
    drop(busy);
    let (mut service, request, _) = accept(&listener);
    assert!(request.starts_with("GET /v1/health "));
    answer(&mut service, 200, r#"{"status":"ok","version":"9.9.9"}"#);
    drop(service);
    assert_eq!(next(&from), FromDaemon::Restart);
}

#[test]
fn the_installed_release_takes_the_screen_over_once_after_an_update_and_after_the_way_back() {
    let versions = ["0.8.0", "0.8.1", "0.8.2"].map(|version| Version::parse(version).unwrap());
    let [old, new, _] = &versions;
    for (installed, running, service, takes) in [
        (new, old, Some(new), true),
        // The service can still be the old one right after an update. The new screen replaces it.
        (new, old, Some(old), true),
        (new, old, None, true),
        (old, new, Some(old), true),
        // The release changed, and its service hasn't started yet or doesn't answer.
        (old, new, Some(new), false),
        (old, new, None, false),
        (new, new, Some(old), false),
    ] {
        let said = takes_over(installed, running, service);
        assert_eq!(said, takes, "{installed:?} {running:?} {service:?}");
    }
    // Whatever is installed and whatever answers, nobody hands the screen back.
    for installed in &versions {
        for running in &versions {
            for service in versions.iter().map(Some).chain([None]) {
                let after = |running| {
                    if takes_over(installed, running, service) {
                        installed
                    } else {
                        running
                    }
                };
                assert_eq!(after(after(running)), after(running), "{service:?}");
            }
        }
    }
}

fn later() -> HomeRequest {
    HomeRequest::Later { need: "n".into() }
}

fn refusal(message: FromDaemon) -> String {
    match message {
        FromDaemon::Reply(7, HomeReply::Refused { say, .. }) => say,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_look_from_before_the_first_snapshot_stays_off_the_new_feed() {
    let mut daemon = link("127.0.0.1:1".parse().unwrap());
    let (attempt, attempts) = channel();
    daemon.token = Arc::new(move || {
        attempt.send(()).unwrap();
        Err("Stop before connecting".into())
    });
    let (into, from) = channel();
    let mut updates = Updates {
        reader: daemon.feed_limit.reader(),
        into: into.clone(),
    };
    let (send, mut looks) = watch::channel(None);
    let look = |number| {
        Some(Look {
            number,
            request: HomeRequest::Look {
                drafts: Vec::new(),
                detail: false,
                sessions: vec!["a".into()],
                rows: Vec::new(),
            },
            into: into.clone(),
        })
    };
    let (mut writer, source) = tokio::io::duplex(4096);
    let body = tokio::io::BufReader::new(source);
    let mut read = false;
    let feed = daemon.stream(&mut updates, &mut read, &mut looks, body, Some(1));
    tokio::pin!(feed);

    // The headers arrived, but the screen still shows the previous connection.
    assert!(futures_util::poll!(&mut feed).is_pending());
    assert!(send.send(look(1)).is_ok());
    assert!(futures_util::poll!(&mut feed).is_pending());
    assert!(attempts.try_recv().is_err());

    writer.write_all(all().as_bytes()).await.unwrap();
    assert!(futures_util::poll!(&mut feed).is_pending());
    assert!(is_all(from.try_recv().unwrap()));
    assert!(attempts.try_recv().is_err());
    assert!(send.send(look(2)).is_ok());
    assert!(futures_util::poll!(&mut feed).is_pending());
    attempts.try_recv().unwrap();
    drop(send);
    assert!(matches!(feed.await, Ended::Closed));
}

#[test]
fn a_lost_look_is_retried_and_a_newer_one_supersedes_it() {
    let (listener, at) = listener();
    let daemon = link(at);
    let (into, from) = channel();
    daemon.listen(into.clone());
    let (mut feed, ..) = accept(&listener);
    let id = "000000000000000000000000000000ab";
    write!(
        feed,
        "HTTP/1.0 200 OK\r\nx-vapor-feed: {id}\r\n\r\n{}",
        all()
    )
    .unwrap();
    assert!(is_all(next(&from)));

    let look = HomeRequest::Look {
        drafts: Vec::new(),
        detail: false,
        sessions: vec!["a".into()],
        rows: Vec::new(),
    };
    daemon.ask(7, look.clone(), into.clone());
    let (lost, head, body) = accept(&listener);
    assert!(head.contains(&format!("\r\nx-vapor-look: {id}.7\r\n")));
    assert_eq!(serde_json::from_slice::<HomeRequest>(&body).unwrap(), look);
    drop(lost);
    let (waiting, retry, again) = accept(&listener);
    assert_eq!((retry, again), (head, body));

    let empty = HomeRequest::Look {
        drafts: Vec::new(),
        detail: false,
        sessions: Vec::new(),
        rows: Vec::new(),
    };
    daemon.ask(8, empty.clone(), into);
    let (mut reply, head, body) = accept(&listener);
    assert!(head.contains(&format!("\r\nx-vapor-look: {id}.8\r\n")));
    assert_eq!(serde_json::from_slice::<HomeRequest>(&body).unwrap(), empty);
    answer(&mut reply, 200, r#"{"result":"done"}"#);
    drop((reply, waiting));
    assert_eq!(next(&from), FromDaemon::Reply(8, HomeReply::Done));
    drop(daemon);
    feed.set_read_timeout(Some(PATIENCE)).unwrap();
    assert_eq!(feed.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_failed_look_is_retried_but_a_denied_look_stops() {
    let (listener, at) = listener();
    let daemon = link(at);
    let (into, from) = channel();
    daemon.listen(into.clone());
    let (mut feed, ..) = accept(&listener);
    answer(&mut feed, 200, &all());
    assert!(is_all(next(&from)));

    let look = HomeRequest::Look {
        drafts: Vec::new(),
        detail: false,
        sessions: Vec::new(),
        rows: Vec::new(),
    };
    daemon.ask(7, look, into);
    let server = std::thread::spawn(move || {
        let (mut first, _, body) = accept(&listener);
        answer(
            &mut first,
            200,
            r#"{"result":"refused","why":"failed","say":"Try again"}"#,
        );
        drop(first);
        let (mut retry, _, again) = accept(&listener);
        assert_eq!(again, body);
        answer(&mut retry, 403, "");
    });
    assert!(refusal(next(&from)).contains("403"));
    server.join().unwrap();
}

#[test]
fn an_earlier_daemon_gets_only_the_latest_look_after_a_failure() {
    let (listener, at) = listener();
    let daemon = link(at);
    let (into, from) = channel();
    daemon.listen(into.clone());
    let (mut feed, ..) = accept(&listener);
    answer(&mut feed, 200, &all());
    assert!(is_all(next(&from)));
    let look = |id: &str| HomeRequest::Look {
        drafts: Vec::new(),
        detail: false,
        sessions: vec![id.to_owned()],
        rows: Vec::new(),
    };
    daemon.ask(1, look("a"), into.clone());
    let (mut first, head, _) = accept(&listener);
    assert!(!head.contains("x-vapor-look"));
    daemon.ask(2, look("b"), into.clone());
    daemon.ask(3, look("c"), into);
    answer(&mut first, 503, "");
    drop(first);
    let (mut last, _, body) = accept(&listener);
    assert_eq!(
        serde_json::from_slice::<HomeRequest>(&body).unwrap(),
        look("c")
    );
    answer(&mut last, 200, r#"{"result":"done"}"#);
    drop(last);
    assert_eq!(next(&from), FromDaemon::Reply(3, HomeReply::Done));
}

#[test]
fn reopening_closes_the_previous_quiet_feed() {
    let (listener, at) = listener();
    let daemon = link(at);
    let (into, from) = channel();
    daemon.listen(into);
    let (mut first, ..) = accept(&listener);
    answer(&mut first, 200, &all());
    assert!(is_all(next(&from)));
    let (into, _from) = channel();
    daemon.listen(into);
    first.set_read_timeout(Some(PATIENCE)).unwrap();
    assert_eq!(first.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_request_travels_once_and_brings_its_reply() {
    let (listener, at) = listener();
    let (into, from) = channel();
    link(at).ask(7, later(), into);
    let (mut socket, head, body) = accept(&listener);
    assert!(head.starts_with("POST /v1/home/act HTTP/1.0\r\n"), "{head}");
    is_from_this_screen(&head);
    assert_eq!(
        serde_json::from_slice::<HomeRequest>(&body).unwrap(),
        later()
    );
    answer(&mut socket, 200, r#"{"result":"done"}"#);
    drop(socket);
    assert_eq!(next(&from), FromDaemon::Reply(7, HomeReply::Done));
}

#[test]
fn the_feed_and_a_key_read_the_new_token_before_reporting_a_restart_refusal() {
    for feed in [true, false] {
        let (listener, at) = listener();
        let mut daemon = link(at);
        let token = Arc::new(std::sync::Mutex::new("before-restart"));
        let source = token.clone();
        daemon.token = Arc::new(move || Ok(source.lock().unwrap().to_string()));
        let (into, from) = channel();
        if feed {
            daemon.listen(into);
        } else {
            daemon.ask(7, later(), into);
        }
        let (mut first, head, body) = accept(&listener);
        assert!(head.contains("\r\nAuthorization: Bearer before-restart\r\n"));
        // The new daemon already owns the socket when it replaces the token.
        *token.lock().unwrap() = "person-token";
        answer(&mut first, 401, "");
        drop(first);
        let retry = std::thread::spawn(move || {
            let (mut socket, again, bytes) = accept(&listener);
            is_from_this_screen(&again);
            assert_eq!(again.lines().next(), head.lines().next());
            assert_eq!(bytes, body);
            if feed {
                answer(&mut socket, 200, &all());
            } else {
                answer(&mut socket, 200, r#"{"result":"done"}"#);
            }
        });
        if feed {
            assert!(is_all(next(&from)));
        } else {
            assert_eq!(next(&from), FromDaemon::Reply(7, HomeReply::Done));
        }
        retry.join().unwrap();
    }
}

#[test]
fn a_second_401_or_a_first_403_ends_the_request() {
    for (status, expected) in [(401, 2), (403, 1)] {
        let (listener, at) = listener();
        let (seen, requests) = channel();
        let server = std::thread::spawn(move || {
            for _ in 0..expected {
                let (mut socket, ..) = accept(&listener);
                seen.send(()).unwrap();
                answer(&mut socket, status, "");
            }
        });
        let (into, from) = channel();
        link(at).ask(7, later(), into);
        assert!(refusal(next(&from)).contains(&status.to_string()));
        assert_eq!(requests.try_iter().count(), expected);
        server.join().unwrap();
    }
}

#[test]
fn a_daemon_restart_after_accepting_a_start_gets_the_same_key_and_words() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let start = HomeRequest::Start {
        from: None,
        key: "first".into(),
        prompt: "finish this".into(),
        choice: Home::empty().choices.default,
        instead_of: None,
    };
    link(at).ask(7, start.clone(), into);
    let (socket, _, first) = accept(&listener);
    assert_eq!(
        serde_json::from_slice::<HomeRequest>(&first).unwrap(),
        start
    );
    drop(socket);
    let restarted = std::thread::spawn(move || {
        let (mut socket, _, again) = accept(&listener);
        assert_eq!(again, first);
        answer(&mut socket, 200, r#"{"result":"started","id":"first"}"#);
    });
    let started = HomeReply::Started { id: "first".into() };
    assert_eq!(next(&from), FromDaemon::Reply(7, started));
    restarted.join().unwrap();
}

#[test]
fn a_reply_that_never_comes_becomes_a_refusal_and_nothing_is_sent_again() {
    let (listener, at) = listener();
    let (into, from) = channel();
    let mut daemon = link(at);
    daemon.reply_within = Duration::from_millis(100);
    daemon.ask(7, later(), into.clone());
    let silent = accept(&listener);
    assert!(refusal(next(&from)).contains("may still have happened"));

    // Neither a lost response nor a broken one proves the action was refused.
    for partial in ["", "HTTP/1.0 401 Unauthorized\r\n", "bad 401 reply\r\n\r\n"] {
        link(at).ask(7, later(), into.clone());
        let (mut socket, ..) = accept(&listener);
        socket.write_all(partial.as_bytes()).unwrap();
        drop(socket);
        assert!(refusal(next(&from)).contains("may still have happened"));
    }
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "a request was sent twice");
    drop(silent);
}

#[test]
fn nothing_is_sent_without_a_daemon_or_a_token() {
    let (first, at) = listener();
    drop(first);
    let (into, from) = channel();
    link(at).ask(7, later(), into.clone());
    assert!(refusal(next(&from)).contains("nothing was sent"));

    let mut daemon = link(at);
    daemon.token = Arc::new(|| Err(INSIDE.into()));
    daemon.ask(7, later(), into);
    assert_eq!(refusal(next(&from)), INSIDE);
}

#[test]
fn the_wait_doubles_up_to_two_seconds() {
    let waits: Vec<_> = std::iter::successors(Some(FIRST_WAIT), |w| Some(next_wait(*w)))
        .take(8)
        .map(|w| w.as_millis())
        .collect();
    assert_eq!(waits, [50, 100, 200, 400, 800, 1600, 2000, 2000]);
}

#[test]
fn home_observations_count_project_launches_without_checkout_details() {
    let request = HomeRequest::StartInProject {
        key: "private-key".into(),
        prompt: "private prompt".into(),
        choice: wire::Choice {
            folder: Some("/private/project".into()),
            ..Home::empty().choices.default
        },
        project: Box::new(wire::ProjectMatch {
            folder: "/private/project".into(),
            identity: "private identity".into(),
        }),
        instead_of: None,
    };
    let started = HomeReply::Started {
        id: "private".into(),
    };
    let refused = HomeReply::Refused {
        why: Refusal::Changed,
        say: "private details".into(),
    };
    for (reply, result) in [(started, ResultCode::Ok), (refused, ResultCode::Blocked)] {
        assert_eq!(
            home_observation(&request, &reply),
            Some(Event::FeatureUsed(Feature::HomeLaunch, result, None))
        );
    }
}

#[test]
fn disk_watch_changes_are_settings_but_status_is_silent() {
    let observe = |action| home_observation(&HomeRequest::DiskWatch { action }, &HomeReply::Done);
    for action in [
        wire::DiskAction::Watch {
            directory: "/private/example".into(),
            reserve_bytes: 1,
            recover_bytes: 2,
        },
        wire::DiskAction::Pause,
    ] {
        assert_eq!(
            observe(action),
            Some(Event::FeatureUsed(
                Feature::HomeSettings,
                ResultCode::Ok,
                None
            ))
        );
    }
    assert_eq!(observe(wire::DiskAction::Status), None);
}

#[test]
fn opening_a_queued_question_does_not_count_as_an_answer() {
    let observe = |seen: &str, id: &str| {
        home_observation(
            &HomeRequest::Answer {
                need: "request".into(),
                seen: seen.into(),
                given: wire::Given::One(id.into()),
            },
            &HomeReply::Done,
        )
    };
    let menu = wire::menu_version(1, 2, 1);
    assert_eq!(observe("question-1-1", "reveal"), None);
    assert_eq!(observe(&menu, "pick-2"), None);
    assert_eq!(observe(&menu, "pick-1"), observe("question-1-1", "pick-1"));
    assert_eq!(
        observe(&menu, "pick-1"),
        Some(Event::FeatureUsed(
            Feature::HomeAnswer,
            ResultCode::Ok,
            None
        ))
    );
}

#[test]
fn home_observations_hide_request_and_reply_content_and_skip_live_queries() {
    let request = HomeRequest::Open {
        session: "private".into(),
        from: Some("private".into()),
        need: None,
    };
    for (why, expected) in [
        (Refusal::Failed, ResultCode::Error),
        (Refusal::Unsaved, ResultCode::Error),
        (Refusal::Gone, ResultCode::Blocked),
    ] {
        assert_eq!(
            home_observation(
                &request,
                &HomeReply::Refused {
                    why,
                    say: "private".into()
                }
            ),
            Some(Event::FeatureUsed(Feature::HomeOpen, expected, None))
        );
    }
    let reply = HomeReply::Started {
        id: "private".into(),
    };
    assert_eq!(
        home_observation(&request, &reply),
        Some(Event::FeatureUsed(Feature::HomeOpen, ResultCode::Ok, None))
    );
    assert!(
        home_observation(
            &HomeRequest::FindClosed {
                words: "private".into()
            },
            &reply
        )
        .is_none()
    );
    assert!(
        home_observation(
            &HomeRequest::Look {
                drafts: Vec::new(),
                detail: true,
                sessions: vec!["private".into()],
                rows: vec![]
            },
            &reply
        )
        .is_none()
    );
}

// [queue.person-answers] The agent owes evidence. Neither previewing it nor asking
// for it is the person's answer. Opening a reply is a private read, too.
#[test]
fn decisions_and_replies_never_count_as_answers_or_report_their_contents() {
    for request in [
        HomeRequest::Replies {
            action: wire::replies::Action::List { after: None },
        },
        HomeRequest::Compare {
            need: "n".into(),
            seen: "v".into(),
        },
        HomeRequest::RequestInfo {
            need: "n".into(),
            seen: "v".into(),
            text: wire::AnswerDraft("private".into()),
        },
    ] {
        assert!(home_observation(&request, &HomeReply::Done).is_none());
        assert!(!format!("{request:?}").contains("private"));
    }
}
