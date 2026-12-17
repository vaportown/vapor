// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fs;
use vapor_files::preview::BLOCK_BYTES;
use wire::exchange;

pub(super) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4zyAIAAMSARFS3YtOAAAAAElFTkSuQmCC";
const MARKDOWN: &str = "# Sample\n\nKeep the blue cover.\n";
const PORT: &str = "VAPOR_DIRECTORY_TEST_PORT";

pub(super) fn endpoint() -> Option<String> {
    let port: u16 = std::env::var(PORT).ok()?.parse().ok()?;
    Some(format!("http://127.0.0.1:{port}"))
}

fn folder() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp
        .path()
        .canonicalize()
        .unwrap()
        .join("private-parent")
        .join("private-selection");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.with_file_name("sibling.txt"), b"private").unwrap();
    (tmp, root)
}

fn open(path: &std::path::Path) -> Visit {
    Visit::open(Entry::select(path).unwrap()).unwrap()
}

fn call(v: &mut Visit, request: Value) -> Option<Value> {
    exchange(v, &format!("{request}\n"))
}

#[test]
// spec[verify files.preview.directory]
fn one_visit_matches_the_picker_contract_and_retires_replaced_content() {
    if !SUPPORTED {
        return;
    }
    let (_tmp, path) = folder();
    fs::create_dir(path.join("Drafts")).unwrap();
    fs::write(path.join("Drafts/note.md"), MARKDOWN).unwrap();
    fs::write(path.join("sample.png"), STANDARD.decode(PNG).unwrap()).unwrap();
    for (name, data) in [
        ("password.txt", "API_KEY=secret"),
        ("hidden.txt", "<script>run()</script>"),
        ("image.png", "invalid signature"),
        ("invalid.txt", "a\0b"),
        ("unknown.dat", "private"),
        ("unsafe\u{202e}.txt", "bidi"),
        ("invisible\u{200b}.txt", "separator"),
        ("invisible\u{1160}.txt", "filler"),
        ("lookalike／name.txt", "slash"),
        (".secret.txt", "hidden"),
        ("trailing.txt ", "ambiguous"),
    ] {
        fs::write(path.join(name), data).unwrap();
    }
    let mut v = open(&path);
    let page = call(&mut v, json!({"op":"open"})).unwrap();
    let root = page["handle"].as_str().unwrap();
    let sub = page["entries"][0]["handle"].as_str().unwrap();
    let image = page["entries"][1]["handle"].as_str().unwrap();
    for id in [root, sub, image] {
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }
    assert_eq!(
        page,
        json!({"kind":"page","handle":root,"name":"Selected folder","parent":null,
        "entries":[{"kind":"folder","handle":sub,"name":"Drafts"},
            {"kind":"file","handle":image,"name":"sample.png","mime":"image/png","bytes":69,"sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93"}],
        "next":null,"limited":false})
    );
    assert!(v.check("../sibling.txt").is_none());
    assert!(v.list(image, None).is_none());
    assert!(v.read(sub).is_none());
    let mut other = open(&path);
    assert_ne!(other.root, root);
    assert!(other.list(sub, None).is_none() && other.read(image).is_none());
    let folder = call(&mut v, json!({"op":"list","handle":sub})).unwrap();
    let note = folder["entries"][0]["handle"].as_str().unwrap();
    assert_eq!(
        folder,
        json!({"kind":"page","handle":sub,"name":"Drafts","parent":root,
        "entries":[{"kind":"file","handle":note,"name":"note.md","mime":"text/markdown","bytes":31,"sha256":"8ec3f2073c2551dddde334598d853a14ac4712b5285ea9eef114e2470964a231"}],
        "next":null,"limited":false})
    );
    for (id, data) in [(note, STANDARD.encode(MARKDOWN)), (image, PNG.to_string())] {
        assert_eq!(
            call(&mut v, json!({"op":"read","handle":id,"index":0})).unwrap(),
            json!({"kind":"block","handle":id,"index":0,"data":data})
        );
        assert!(call(&mut v, json!({"op":"read","handle":id,"index":1})).is_none());
        assert_eq!(
            call(&mut v, json!({"op":"check","handle":id})).unwrap(),
            json!({"kind":"current","handle":id})
        );
        assert!(
            matches!(render(&mut v,Request::Preview(id.into())),Some(Response::Preview{handle,..}) if handle==id)
        );
    }
    assert_eq!(
        call(&mut v, json!({"op":"list","handle":root})).unwrap(),
        page
    );
    fs::write(path.join("Drafts/note.md"), b"replaced").unwrap();
    assert!(v.check(note).is_none() && v.check(sub).is_none());
    assert!(v.list(sub, None).is_none() && v.read(note).is_none());
}

#[test]
// spec[verify files.preview.directory]
fn pages_and_blocks_are_bounded_and_cursors_stay_with_their_directory() {
    if !SUPPORTED {
        return;
    }
    let (_tmp, path) = folder();
    for i in 1..=23 {
        fs::write(path.join(format!("Doc {i:02}.md")), MARKDOWN).unwrap();
    }
    let mut data = "ordinary text for sample pages\n".repeat(9000);
    data.truncate(BLOCK_BYTES + 3);
    fs::write(path.join("A.txt"), data.as_bytes()).unwrap();
    fs::File::create(path.join("oversized.txt"))
        .unwrap()
        .set_len(vapor_files::preview::MAX_BYTES + 1)
        .unwrap();
    let mut v = open(&path);
    let root = v.root.clone();
    let first = v.list(&root, None).unwrap();
    assert_eq!(first.entries.len(), 16);
    assert!(first.limited);
    let id = &first.entries[0].handle;
    assert!(v.list(&root, Some(id)).is_none());
    let next = first.next.as_deref().unwrap();
    assert_eq!(first.entries.last().unwrap().handle, next);
    let second = v.list(&root, Some(next)).unwrap();
    assert_eq!(second.entries.len(), 8);
    assert!(second.next.is_none());
    assert_eq!(v.list(&root, None).unwrap().entries[0].handle, *id);
    for (i, block) in data.as_bytes().chunks(BLOCK_BYTES).enumerate() {
        let reply = call(&mut v, json!({"op":"read","handle":id,"index":i})).unwrap();
        assert_eq!(reply["data"], STANDARD.encode(block));
    }
    assert!(call(&mut v, json!({"op":"read","handle":id,"index":usize::MAX})).is_none());
}

#[test]
fn old_and_foreign_hosts_and_ambiguous_receipts_are_refused() {
    let ok = br#"{"host":"selected","feature":"files-directory-person-v1"}"#;
    assert!(receipt("selected", 200, ok));
    assert!(!receipt("other", 200, ok));
    assert!(!receipt("selected", 404, ok));
    for raw in [
        r#"{"host":"selected"}"#,
        r#"{"host":"selected","feature":"files-preview-person-v1"}"#,
        r#"{"host":"other","host":"selected","feature":"files-directory-person-v1"}"#,
        r#"["selected","files-directory-person-v1"]"#,
        r#"{"host":"selected","feature":"files-directory-person-v1","path":"hidden"}"#,
    ] {
        assert!(!receipt("selected", 200, raw.as_bytes()));
    }
}

#[tokio::test]
async fn local_context_rejects_wrapped_and_paired_roles_before_reading_a_folder() {
    const CASE: &str = "VAPOR_DIRECTORY_CONTEXT_FIXTURE";
    if let Ok(role) = std::env::var(CASE) {
        assert_eq!(person_home().is_some(), role == "person" && SUPPORTED);
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    for role in [
        "person",
        "VAPOR_TASK_ID",
        "VAPOR_SESSION_ID",
        "VAPOR_ACCOUNT_ID",
        "VAPOR_SESSION_TOKEN",
        "VAPOR_SESSION_CREDENTIAL",
        "VAPOR_SESSION_LINK_CREDENTIAL",
        "VAPOR_SESSION_LINES",
        "VAPOR_HOST_ID",
        "VAPOR_AUTH_TOKEN",
        "VAPOR_CLOUD_TOKEN",
        "VAPOR_DAEMON_URL",
    ] {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child.env_clear().env(CASE,role).env("HOME",tmp.path())
            .args(["--exact","file_cli::directory::tests::local_context_rejects_wrapped_and_paired_roles_before_reading_a_folder"])
            .kill_on_drop(true);
        if role != "person" {
            child.env(role, "fixture");
        }
        let result = tokio::time::timeout(Duration::from_secs(15), child.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{role}"
        );
    }
}

#[tokio::test]
// spec[verify files.preview.directory]
async fn the_live_adapter_checks_its_local_person_before_and_after_every_request() {
    use std::{io::Write, process::Stdio};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use vapor_os::private_file::{self, Create};

    if !SUPPORTED {
        return;
    }
    if std::env::var_os(PORT).is_some() {
        assert_eq!(serve().await.unwrap(), 1);
        return;
    }
    let (tmp, root) = folder();
    fs::create_dir(root.join("Drafts")).unwrap();
    fs::write(root.join("Drafts/note.md"), MARKDOWN).unwrap();
    let home = tmp.path().join("home");
    let host = vapor_providers::host_identity::host_id_path(&home);
    let token = local_token_path(&home);
    fs::create_dir_all(host.parent().unwrap()).unwrap();
    fs::create_dir_all(token.parent().unwrap()).unwrap();
    fs::write(host, "selected").unwrap();
    private_file::open(&token, Create::New)
        .unwrap()
        .write_all(b"fixture\n")
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let make_child = |assertion: &str, root_assertion: Option<&str>| {
        let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
        cmd.env_clear().env("HOME",&home).env(PORT,port.to_string()).env(HOST_ASSERTION,assertion)
            .current_dir(&root)
            .args(["--exact","file_cli::directory::tests::the_live_adapter_checks_its_local_person_before_and_after_every_request","--quiet"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        if let Some(identity) = root_assertion {
            cmd.env("VAPOR_DIRECTORY_ROOT_ID", identity);
        }
        cmd.spawn().unwrap()
    };
    let wait = Duration::from_secs(15);
    let rejected = |mut child: tokio::process::Child| async move {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"{\"op\":\"open\"}\n")
            .await
            .unwrap();
        let result = tokio::time::timeout(wait, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(
            result.status.success()
                && text.contains(r#"{"kind":"unavailable"}"#)
                && !text.contains("Drafts")
                && !text.contains("wrong-root"),
            "{text}"
        );
    };
    // A foreign host assertion must fail before connecting.
    rejected(make_child("other", None)).await;

    let server = async {
        for n in 0..9 {
            let (mut stream, _) = tokio::time::timeout(wait, listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut raw = Vec::new();
            while !raw.ends_with(b"\r\n\r\n") {
                raw.push(stream.read_u8().await.unwrap());
                assert!(raw.len() < 2048);
            }
            let request = String::from_utf8(raw).unwrap();
            assert!(request.starts_with("GET /v2/files/preview/visit HTTP/1.1\r\n"));
            assert!(request.contains("Authorization: Bearer fixture\r\n"));
            assert!(
                !request.contains("Vapor-Acting-Session")
                    && !request.contains("Drafts")
                    && !request.contains("private-selection")
            );
            let host = if n == 8 { "replaced" } else { "selected" };
            let body = json!({"host":host,"feature":DIRECTORY_FEATURE}).to_string();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    };
    let viewer = async {
        // Root checks happen after the person check, before enumeration.
        rejected(make_child("selected", Some("wrong-root"))).await;
        let mut child = make_child("selected", None);
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut req = json!({"op":"open"});
        let mut file = String::new();
        for n in 0..4 {
            input
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
            let reply: Value = loop {
                let line = lines.next_line().await.unwrap().expect("adapter reply");
                if line.starts_with('{') {
                    break serde_json::from_str(&line).unwrap();
                }
            };
            assert!(!reply.to_string().contains("private-selection"));
            match n {
                0 => {
                    assert_eq!(reply["entries"][0]["name"], "Drafts");
                    req = json!({"op":"list","handle":reply["entries"][0]["handle"]});
                }
                1 => {
                    assert_eq!(reply["entries"][0]["name"], "note.md");
                    file = reply["entries"][0]["handle"].as_str().unwrap().to_owned();
                    req = json!({"op":"read","handle":file,"index":0});
                }
                2 => {
                    assert_eq!(
                        reply,
                        json!({"kind":"block","handle":file,"index":0,"data":STANDARD.encode(MARKDOWN)})
                    );
                    // Repeat the same read. The final check now sees a replaced host.
                }
                _ => assert_eq!(reply, json!({"kind":"unavailable"})),
            }
        }
        assert!(child.wait().await.unwrap().success());
    };
    tokio::time::timeout(wait, async { tokio::join!(server, viewer) })
        .await
        .unwrap();
}
