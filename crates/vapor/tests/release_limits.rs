// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep the programs shipped together available for the lifetime of a session.

#[cfg(unix)]
#[test]
fn a_wrapper_keeps_its_release_until_the_session_ends() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::{Command, Stdio};

    let source = Path::new(env!("CARGO_BIN_EXE_vapor"));
    let home = tempfile::tempdir_in(source.parent().unwrap()).unwrap();
    let data = home.path().join(".local/share/vapor");
    let release = data.join("versions").join(env!("CARGO_PKG_VERSION"));
    let next = data.join("versions/next");
    for dir in [&release, &next] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::hard_link(source, dir.join("vapor")).unwrap();
    }
    let current = data.join("current");
    symlink(&release, &current).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let child = Command::new(current.join("vapor"))
        .args(["codex", "--session", "example"])
        .env_clear()
        .env("HOME", home.path())
        .env("DO_NOT_TRACK", "1")
        .env("VAPOR_DAEMON_URL", url)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let marker = release.join(format!(".running.{}", child.id()));
    let held = marker.clone();
    let (heard, requests) = std::sync::mpsc::channel();
    // This daemon runs, but it doesn't know the session, so the start fails. An update
    // comes in between.
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = BufReader::new(stream.unwrap());
            let (mut request, mut header) = (String::new(), String::new());
            stream.read_line(&mut request).unwrap();
            while stream.read_line(&mut header).unwrap() > "\r\n".len() {
                header.clear();
            }
            let status = if request.starts_with("GET /v1/health ") {
                "200 OK"
            } else {
                "404 Not Found"
            };
            heard.send((request, held.exists())).unwrap();
            std::fs::remove_file(&current).unwrap();
            symlink(&next, &current).unwrap();
            let body = r#"{"status":"ok","version":"1"}"#;
            let length = body.len();
            let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n{body}");
            stream.get_mut().write_all(reply.as_bytes()).unwrap();
        }
    });
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let requests = requests.try_iter().collect::<Vec<_>>();
    let told = |(request, _): &(String, bool)| request.contains("/example/launch-failed ");
    assert!(requests.iter().any(told), "{requests:?} {output:?}");
    assert!(requests.iter().all(|(_, held)| *held), "{requests:?}");
    assert!(!marker.exists());
}
