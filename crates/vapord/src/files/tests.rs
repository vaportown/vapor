// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use http_body_util::BodyExt;
use tower::ServiceExt;

mod nearby;
#[cfg(feature = "paired-file-preview")]
mod paired_files;
mod visit;

// Each file fixture holds its own database, directory handles, and
// sockets. Leave space for the other tests in a 256-descriptor process.
// A case with two daemons must be able to acquire both without waiting
// for itself. Each Tokio test runs on its own libtest thread.
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;

static ACTIVE: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());
static AVAILABLE: Condvar = Condvar::new();

struct FileCase(ThreadId);

impl FileCase {
    fn full(ids: &[ThreadId], id: ThreadId) -> bool {
        ids.len() >= 6 && !ids.contains(&id)
    }

    fn enter() -> Self {
        let id = std::thread::current().id();
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let (mut active, wait) = AVAILABLE
            .wait_timeout_while(active, std::time::Duration::from_secs(30), |ids| {
                Self::full(ids, id)
            })
            .unwrap_or_else(|e| e.into_inner());
        assert!(!wait.timed_out(), "waiting for a file fixture");
        active.push(id);
        Self(id)
    }
}

impl Drop for FileCase {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let index = active.iter().position(|id| *id == self.0).unwrap();
        active.swap_remove(index);
        AVAILABLE.notify_one();
    }
}

#[test]
fn a_full_set_of_file_fixtures_allows_a_second_daemon_in_the_same_case() {
    let owner = std::thread::current().id();
    let other = std::thread::spawn(|| std::thread::current().id())
        .join()
        .unwrap();
    assert!(!FileCase::full(&[owner; 5], other));
    assert!(FileCase::full(&[owner; 6], other));
    assert!(!FileCase::full(&[owner; 6], owner));
}

static SEEDED_BINDING: std::sync::OnceLock<(Vec<u8>, Vec<u8>)> = std::sync::OnceLock::new();

fn seeded_binding() -> &'static (Vec<u8>, Vec<u8>) {
    SEEDED_BINDING.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(dir.path().join("state.json")),
            None,
        );
        let opened = Service::open(&state).unwrap();
        let key: Vec<u8> = opened
            .db
            .query_row(
                "SELECT key FROM file_standalone_key WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let db_path = state.database_path().unwrap();
        let binding = std::fs::read(db_path.with_file_name("files").join("library-id")).unwrap();
        (key, binding)
    })
}

struct Fixture {
    _dir: tempfile::TempDir,
    app: Router,
    state: DaemonState,
    _case: FileCase,
}
impl Fixture {
    fn unopened() -> Self {
        let case = FileCase::enter();
        // File previews refuse symlinked ancestors. macOS may spell the
        // temporary root through /var, a symlink to /private/var.
        let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(dir.path().join("state.json")),
            None,
        );
        state.set_local_token("test-person".into());
        let app = crate::http::router(state.clone());
        Self {
            _dir: dir,
            app,
            state,
            _case: case,
        }
    }

    fn new() -> Self {
        let f = Self::unopened();
        let _ = f.state.vapor_store().unwrap();
        let db_path = f.state.database_path().unwrap();
        let data_dir = db_path.parent().unwrap();
        let files_dir = data_dir.join("files");
        for sub in ["", "objects", "incoming", "unknown", "delivery"] {
            let p = if sub.is_empty() {
                files_dir.clone()
            } else {
                files_dir.join(sub)
            };
            vapor_os::private_file::create_dir(&p, true).unwrap();
        }
        let (key, binding) = seeded_binding();
        {
            use std::io::Write;
            let mut lib_id = vapor_os::private_file::open(
                &files_dir.join("library-id"),
                vapor_os::private_file::Create::New,
            )
            .unwrap();
            lib_id.write_all(binding).unwrap();
            vapor_os::object_dir::read_only(&lib_id).unwrap();
        }
        {
            let mut raw = vapor_store::sqlite_ffi::open_raw_for_tests(&db_path).unwrap();
            raw.execute_batch("PRAGMA synchronous = OFF;").unwrap();
            let tx = raw.transaction().unwrap();
            tx.execute_batch(
                "CREATE TABLE file_standalone_key (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    key BLOB NOT NULL CHECK(length(key)=32)
                );
                CREATE TABLE file_library_binding (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    binding BLOB NOT NULL CHECK(length(binding)=64)
                );",
            )
            .unwrap();
            manifest::initialize(&tx).unwrap();
            tx.execute_batch(include_str!("journal.sql")).unwrap();
            tx.execute(
                "INSERT INTO file_standalone_key VALUES(1,?1)",
                [key.as_slice()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO file_library_binding(singleton,binding) VALUES(1,?1)",
                [binding.as_slice()],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        f
    }
    async fn adopt(&self, wrapper: &str) -> vapor_proto::TaskRecord {
        self.state
            .adopt_session(vapor_proto::AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(self.state.host_id().clone()),
                session_id: vapor_proto::SessionId(wrapper.into()),
                account_id: vapor_proto::AccountId("codex:fixture".into()),
                provider: vapor_proto::ProviderKind::Codex,
                cwd: self._dir.path().to_string_lossy().into_owned(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
    }
}
async fn fetch(
    app: &Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Body,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    for (k, v) in headers {
        request = request.header(*k, *v);
    }
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    (
        head.status,
        head.headers,
        body.collect().await.unwrap().to_bytes().to_vec(),
    )
}
const INGEST: &str = "/v2/files?kind=markdown&way=imported&name=note.md&mime=text%2Fmarkdown";
const OCTET: (&str, &str) = ("content-type", "application/octet-stream");
const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn every_file_route_checks_local_transport_actor_and_browser_before_opening_storage() {
    let f = Fixture::unopened();
    let root = f.state.database_path().unwrap().with_file_name("files");
    for path in [
        "/v2/files",
        "/v2/files/status",
        "/v2/files/f_00000000000000000000000000",
        "/v2/files/f_00000000000000000000000000/meta",
    ] {
        assert_eq!(
            fetch(&f.app, Method::GET, path, None, &[], Body::empty())
                .await
                .0,
            401
        );
        assert_eq!(
            fetch(&f.app, Method::GET, path, Some("wrong"), &[], Body::empty())
                .await
                .0,
            401
        );
        assert_eq!(
            fetch(
                &f.app,
                Method::GET,
                path,
                Some("test-person"),
                &[("origin", "https://example.invalid")],
                Body::empty()
            )
            .await
            .0,
            403
        );
        assert_eq!(
            fetch(
                &crate::http::relay_router(f.state.clone()),
                Method::GET,
                path,
                Some("test-person"),
                &[],
                Body::empty()
            )
            .await
            .0,
            404
        );
    }
    for (headers, want) in [
        (vec![JSON], 415),
        (vec![OCTET, OCTET], 415),
        (vec![OCTET, ("sec-fetch-site", "cross-site")], 403),
        (vec![OCTET, ("host", "example.invalid")], 403),
        (vec![OCTET, ("vapor-acting-session", "made-up")], 401),
    ] {
        assert_eq!(
            fetch(
                &f.app,
                Method::POST,
                INGEST,
                Some("test-person"),
                &headers,
                Body::from("abc")
            )
            .await
            .0,
            want
        );
    }
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET, ("content-length", "1073741825")],
            Body::empty()
        )
        .await
        .0,
        413
    );
    assert!(!root.exists());
}

#[tokio::test]
async fn streamed_local_uploads_are_attributed_and_retry_with_one_complete_event_and_screen_notice()
{
    let f = Fixture::new();
    let (wrapper, agent) = f
        .state
        .tokens()
        .issue("test-wrapper", "first")
        .unwrap()
        .unwrap();
    let task = f.adopt("test-wrapper").await;
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some(&wrapper),
            &[OCTET],
            Body::from("data")
        )
        .await
        .0,
        403
    );
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            &format!("{INGEST}&actor=person"),
            Some(&agent),
            &[OCTET],
            Body::empty()
        )
        .await
        .0,
        400
    );
    let mut id = String::new();
    let data = "API_KEY=synthetic";
    for _ in 0..2 {
        let chunks = [Ok::<_, io::Error>("API_"), Ok("KEY=synthetic")];
        let body = Body::from_stream(futures_util::stream::iter(chunks));
        let (code, _, bytes) =
            fetch(&f.app, Method::POST, INGEST, Some(&agent), &[OCTET], body).await;
        assert_eq!(code, 201, "{}", String::from_utf8_lossy(&bytes));
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["made_by"], format!("session/{}", task.id));
        assert_eq!(result["bytes"], data.len());
        assert_eq!(result["placement"], "origin-only");
        id = result["id"].as_str().unwrap().into();
    }
    let s = Service::open(&f.state).unwrap();
    for (table, expected) in [
        ("SELECT COUNT(*) FROM events WHERE type='file.added'", 1),
        ("SELECT COUNT(*) FROM events WHERE type='file.available'", 1),
        (
            "SELECT COUNT(*) FROM notifications WHERE signal='files.screen'",
            1,
        ),
        ("SELECT COUNT(*) FROM file_admission", 1),
    ] {
        assert_eq!(
            s.db.query_row(table, [], |r| r.get::<_, i64>(0)).unwrap(),
            expected
        );
    }
    assert_eq!(
        fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{id}/meta?path=true"),
            Some(&agent),
            &[],
            Body::empty(),
        )
        .await
        .0,
        403
    );
    assert_eq!(
        fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{id}"),
            Some(&agent),
            &[],
            Body::empty(),
        )
        .await
        .0,
        403
    );
    let (code, _, bytes) = fetch(
        &f.app,
        Method::GET,
        &format!("/v2/files/{id}/meta?path=true"),
        Some("test-person"),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 200);
    let meta: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        std::fs::read(meta["path"].as_str().unwrap()).unwrap(),
        data.as_bytes()
    );
    let (code, headers, bytes) = fetch(
        &f.app,
        Method::GET,
        &format!("/v2/files/{id}"),
        Some("test-person"),
        &[("range", "bytes=4-6")],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 206);
    assert_eq!(bytes, b"KEY");
    assert_eq!(headers["x-vapor-source"], "local");
    let (code, headers, _) = fetch(
        &f.app,
        Method::GET,
        &format!("/v2/files/{id}"),
        Some("test-person"),
        &[("range", "bytes=10-2")],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 416);
    assert_eq!(headers["content-range"], format!("bytes */{}", data.len()));
    let path = format!("/v2/files/{id}");
    let (code, _, _) = fetch(
        &f.app,
        Method::DELETE,
        &path,
        Some(&agent),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 200);
    for _ in 0..2 {
        assert_eq!(
            fetch(
                &f.app,
                Method::DELETE,
                &path,
                Some("test-person"),
                &[],
                Body::empty()
            )
            .await
            .0,
            200
        );
    }
    let (code, _, trashed) = fetch(
        &f.app,
        Method::GET,
        "/v2/files?trash=true",
        Some("test-person"),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 200);
    let rows: Value = serde_json::from_slice(&trashed).unwrap();
    assert_eq!(rows["files"][0]["id"], id);
    assert!(rows["files"][0]["trash"]["noticed_at"].is_i64());
    assert_eq!(
        rows["files"][0]["trash"]["actor"],
        format!("session/{}", task.id)
    );
    assert_eq!(rows["files"][0]["trash"]["host"], f.state.host_id().0);
    assert_eq!(
        s.db.query_row(
            "SELECT session FROM events WHERE type='file.trashed'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        task.id
    );
    for _ in 0..2 {
        assert_eq!(
            fetch(
                &f.app,
                Method::POST,
                &format!("{path}/restore"),
                Some("test-person"),
                &[JSON],
                Body::empty()
            )
            .await
            .0,
            200
        );
    }
    assert_eq!(
        s.db.query_row(
            "SELECT COUNT(*) FROM events WHERE type IN ('file.trashed','file.restored')",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[tokio::test]
async fn disconnected_stream_is_not_registered_and_lost_key_never_rebinds_existing_files() {
    let f = Fixture::new();
    let interrupted = [
        Ok("some bytes"),
        Err(io::Error::new(io::ErrorKind::UnexpectedEof, "stopped")),
    ];
    let body = Body::from_stream(futures_util::stream::iter(interrupted));
    assert_ne!(
        fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET],
            body
        )
        .await
        .0,
        201
    );
    let s = Service::open(&f.state).unwrap();
    assert_eq!(manifest::status(&s.db).unwrap().files, 0);
    let (code, _, v) = fetch(
        &f.app,
        Method::POST,
        INGEST,
        Some("test-person"),
        &[OCTET],
        Body::from("kept"),
    )
    .await;
    assert_eq!(code, 201, "{}", String::from_utf8_lossy(&v));
    let id: FileId =
        serde_json::from_value(serde_json::from_slice::<Value>(&v).unwrap()["id"].clone()).unwrap();
    let old = manifest::get(&s.db, &id).unwrap().unwrap();
    let (_, path) = s.library.read(&old).unwrap();
    s.db.execute("DELETE FROM file_standalone_key", []).unwrap();
    assert!(Service::open(&f.state).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"kept");
    assert_eq!(
        s.db.query_row("SELECT COUNT(*) FROM file_standalone_key", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn range_is_bounded_to_the_whole_verified_object() {
    for (raw, size, expected) in [
        (None, 0, Some((0, 0))),
        (Some("bytes=-3"), 0, None),
        (Some("bytes=-3"), 2, Some((0, 2))),
        (Some("bytes=0-"), 4, Some((0, 4))),
        (Some("bytes=1-100"), 4, Some((1, 3))),
        (Some("bytes=+1-3"), 4, None),
        (Some("bytes=1-2,3-4"), 5, None),
        (Some("bytes=-0"), 5, None),
        (Some("bytes=5-"), 5, None),
    ] {
        assert_eq!(stream::slice(raw, size), expected);
    }
}

#[tokio::test]
async fn file_delivery_reconciles_an_uncertain_commit_after_a_restart_and_preserves_quotas() {
    let f = Fixture::new();
    let s = Service::open(&f.state).unwrap();
    // The file library opens its own writer on the same WAL as the primary store.
    let synchronous: i64 =
        s.db.query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
    assert_eq!(synchronous, 2);
    s.db.execute_batch("CREATE TRIGGER synthetic_lost_ack BEFORE UPDATE OF delivered ON local_file_intent BEGIN SELECT RAISE(ABORT,'synthetic lost acknowledgement'); END;").unwrap();
    let raw = "API_KEY=only-a-fixture";
    let (code, _, _) = fetch(
        &f.app,
        Method::POST,
        INGEST,
        Some("test-person"),
        &[OCTET],
        Body::from(raw),
    )
    .await;
    assert_eq!(code, 503);
    assert_eq!(manifest::status(&s.db).unwrap().files, 1);
    assert_eq!(
        s.db.query_row(
            "SELECT COUNT(*) FROM events WHERE type='file.added'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    s.db.execute_batch("DROP TRIGGER synthetic_lost_ack")
        .unwrap();
    let restarted = DaemonState::new(
        Default::default(),
        f.state.state_path().map(std::path::Path::to_owned),
        None,
    );
    maintenance(&restarted).unwrap();
    maintenance(&restarted).unwrap();
    for predicate in [
        "SELECT COUNT(*) FROM events WHERE type='file.added'",
        "SELECT COUNT(*) FROM events WHERE type='file.available'",
        "SELECT COUNT(*) FROM notifications WHERE signal='files.screen'",
    ] {
        assert_eq!(
            s.db.query_row(predicate, [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    let first = manifest::list(&s.db, &Default::default())
        .unwrap()
        .remove(0);
    let now = DaemonState::now_secs() as i64;
    s.db.execute("INSERT INTO file_admission(day,host,actor,file_id,bytes) VALUES(?1,?2,'synthetic-other',?3,?4)",vapor_os::rusqlite::params![now/86400,f.state.host_id().0,first.id.as_str(),(2i64<<30)-raw.len() as i64]).unwrap();
    for _ in 0..2 {
        assert_eq!(
            fetch(
                &f.app,
                Method::POST,
                INGEST,
                Some("test-person"),
                &[OCTET],
                Body::from("another file")
            )
            .await
            .0,
            429
        );
    }
    assert_eq!(manifest::status(&s.db).unwrap().files, 1);
    for predicate in [
        "SELECT COUNT(*) FROM events WHERE type='files.quota.changed'",
        "SELECT COUNT(*) FROM notifications WHERE signal='files.quota.changed'",
    ] {
        assert_eq!(
            s.db.query_row(predicate, [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    let (code, _, bytes) = fetch(
        &f.app,
        Method::GET,
        "/v2/files/status",
        Some("test-person"),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(code, 200);
    let status: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status["quota"]["device_bytes"], 2u64 << 30);
    assert_eq!(status["last_audit"]["unknown_entries"], 0);
    // The next UTC day both publishes available capacity and clears the old actionable item.
    s.db.execute("UPDATE local_file_quota_notice SET day=day-1", [])
        .unwrap();
    maintenance(&f.state).unwrap();
    assert_eq!(s.db.query_row(
        "SELECT COUNT(*) FROM events WHERE type='files.quota.changed' AND json_extract(data,'$.state')='available'",
        [], |r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(s.db.query_row(
        "SELECT COUNT(*) FROM notifications WHERE signal='files.quota.changed' AND state!='resolved'",
        [], |r|r.get::<_,i64>(0)).unwrap(),0);
}

#[tokio::test]
async fn mismatched_body_lengths_do_not_register_partial_or_extra_content() {
    let f = Fixture::new();
    for length in ["2", "9"] {
        let (status, _, _) = fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET, ("content-length", length)],
            Body::from("four"),
        )
        .await;
        assert_eq!(status, 400);
    }
    let store = Service::open(&f.state).unwrap();
    assert_eq!(manifest::status(&store.db).unwrap().files, 0);
    let too_large = crate::blocking::run(|| {
        let mut r = stream::Upload::new(Body::from("five!"), None, 4);
        std::io::Read::read(&mut r, &mut [0; 10])
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(too_large.kind(), io::ErrorKind::FileTooLarge);
}

#[tokio::test]
async fn a_known_wrapper_process_cannot_spend_the_persons_allowance() {
    let f = Fixture::unopened();
    f.adopt("file-wrapper").await;
    for peer in [Peer::Process(std::process::id()), Peer::Unknown] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(INGEST)
            .header("authorization", "Bearer test-person")
            .header("content-type", OCTET.1)
            .extension(ConnectInfo(peer))
            .body(Body::from("data"))
            .unwrap();
        assert_eq!(f.app.clone().oneshot(req).await.unwrap().status(), 403);
    }
    assert!(
        !f.state
            .database_path()
            .unwrap()
            .with_file_name("files")
            .exists()
    );
}

#[test]
fn failed_file_intents_defer_one_subject_without_hiding_an_independent_file() {
    let f = Fixture::new();
    let mut service = Service::open(&f.state).unwrap();
    service.db.execute_batch(
        "INSERT INTO local_file_intent(kind,file_id,data) VALUES('file.added','first','invalid');
         INSERT INTO local_file_intent(kind,file_id,data) VALUES('file.available','first','{}');
         INSERT INTO local_file_intent(kind,file_id,data) VALUES('file.available','second','{}');"
    ).unwrap();
    assert!(service.deliver(&f.state).is_err());
    assert_eq!(
        service
            .db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE subject='file/first'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        service
            .db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE subject='file/second'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    service
        .db
        .execute(
            "UPDATE local_file_intent SET data='{}',retry_at=0 WHERE kind='file.added'",
            [],
        )
        .unwrap();
    service.deliver(&f.state).unwrap();
    assert_eq!(
        service
            .db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE subject='file/first'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(
        service
            .db
            .query_row("SELECT COUNT(*) FROM local_file_intent", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn manifest_fixture(
    db: &mut vapor_os::rusqlite::Connection,
    byte: u8,
    size: u64,
    at: i64,
) -> FileId {
    manifest_fixture_by(db, byte, size, at, "person")
}

fn manifest_fixture_by(
    db: &mut vapor_os::rusqlite::Connection,
    byte: u8,
    size: u64,
    at: i64,
    made_by: &str,
) -> FileId {
    let id = FileId::from_digest(&[9; 32], &[byte; 32]);
    let blocks = vec!["b_00000000000000000000000000000000".into(); size.div_ceil(1 << 20) as usize];
    manifest::insert(
        db,
        manifest::NewFile {
            id: &id,
            bytes: size,
            kind: FileKind::Other,
            way: Way::Made,
            placement: vapor_files::Placement::OnOpen,
            mime: "application/octet-stream",
            name: "synthetic",
            sha256: &format!("{byte:02x}").repeat(32),
            blocks: &blocks,
            made_by,
            origin: "test",
            made_at: at,
            holder: None,
        },
    )
    .unwrap();
    id
}

#[test]
fn pause_events_capture_the_exact_gibibyte_and_include_later_days_until_restore() {
    let f = Fixture::new();
    let mut s = Service::open(&f.state).unwrap();
    let day = 86_400;
    let at = DaemonState::now_secs() as i64 - 3 * day;
    let big = manifest_fixture(&mut s.db, 1, 1 << 30, at);
    let small = manifest_fixture(&mut s.db, 2, 1, at);
    let by = || manifest::TrashBy::Person {
        actor: "person",
        host: "test",
    };
    manifest::trash(&mut s.db, &big, by(), at).unwrap();
    manifest::trash(&mut s.db, &small, by(), at + 2 * day).unwrap();
    s.deliver(&f.state).unwrap();
    let values = {
        let mut stmt =
            s.db.prepare("SELECT data FROM events WHERE type='files.purge.paused' ORDER BY seq")
                .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| serde_json::from_str::<Value>(&r.unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        values,
        [
            json!({"files":1,"bytes":1u64<<30}),
            json!({"files":2,"bytes":(1u64<<30)+1})
        ]
    );
    assert_eq!(s.db.query_row("SELECT COUNT(*) FROM notifications WHERE signal='files.purge.paused' AND state!='resolved'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    let pause = s
        .store
        .unresolved_notification("files.purge.paused")
        .unwrap()
        .unwrap();
    let body = pause.content.body.unwrap();
    for expected in ["2 files", "1073741825 bytes", "person", "test"] {
        assert!(body.contains(expected), "{body}");
    }
    manifest::set_pin(&mut s.db, &big, "test", true).unwrap();
    manifest::restore(&mut s.db, &small).unwrap();
    s.deliver(&f.state).unwrap();
    assert!(
        s.store
            .unresolved_notification("files.purge.paused")
            .unwrap()
            .is_none()
    );
}

fn set_global_policy(state: &DaemonState, settings: Value) {
    use vapor_store::definitions::{GLOBAL_OWNER, NewDefinitionVersion};
    let db = state.vapor_store().unwrap();
    let head = db.definition_head(GLOBAL_OWNER).unwrap();
    let body=vapor_core::settings::canonical_bytes(&json!({"vapor":vapor_core::settings::DEFINITION_FORMAT,"vocabulary":1,"settings":settings})).unwrap();
    db.definition_append(&NewDefinitionVersion {
        owner: GLOBAL_OWNER,
        expected_revision: head.map(|h| h.revision),
        body: &body,
        author: "person",
        author_session: None,
        cause: "person",
        reason: "synthetic setting",
        diff: None,
        decision: None,
        created: 1,
    })
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn configured_file_size_bounds_both_stream_modes_and_a_stale_policy_cannot_register() {
    let f = Fixture::new();
    set_global_policy(&f.state, json!({"files":{"max_file_bytes":3}}));
    for (headers, lower) in [
        (vec![OCTET, ("content-length", "5")], false),
        (vec![OCTET], true),
    ] {
        let (code, _, body) = fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &headers,
            Body::from("abcde"),
        )
        .await;
        assert_eq!(code, 413);
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["size_bytes"], 5);
        assert_eq!(refusal["cap_bytes"], 3);
        assert_eq!(refusal["size_is_lower_bound"], lower);
    }
    let (code, _, _) = fetch(
        &f.app,
        Method::POST,
        INGEST,
        Some("test-person"),
        &[OCTET],
        Body::from("abc"),
    )
    .await;
    assert_eq!(code, 201);
    let mut s = Service::open(&f.state).unwrap();
    let previous = size::Policy::load(&s.store).unwrap();
    let staged = s.library.stage("xyz".as_bytes(), 3).unwrap();
    set_global_policy(&f.state, json!({"files":{"max_file_bytes":2}}));
    let meta = Admission {
        kind: FileKind::Markdown,
        way: Way::Imported,
        mime: "text/plain",
        name: "another.txt",
        actor: "person",
        host: "test-host",
        now: 1,
        holder: None,
        signed_in_page: false,
    };
    let raced = s
        .library
        .admit_with(&mut s.db, staged, meta, |db, row, change, hold| {
            previous.confirm(db)?;
            journal::admitted(db, row, change, hold)
        });
    assert_eq!(raced.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(manifest::status(&s.db).unwrap().files, 1);
    set_global_policy(&f.state, json!({"files":{"max_file_bytes":"wrong"}}));
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET],
            Body::from("a")
        )
        .await
        .0,
        503
    );
}

#[tokio::test]
async fn paginated_export_sees_live_and_trashed_together_and_rejects_change_since_its_revision() {
    let f = Fixture::new();
    let mut names = Vec::new();
    for data in ["one", "two", "three"] {
        let (code, _, body) = fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET],
            Body::from(data),
        )
        .await;
        assert_eq!(code, 201);
        names.push(
            serde_json::from_slice::<Value>(&body).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    names.sort();
    let target = format!("/v2/files/{}", names[2]);
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &target,
            Some("test-person"),
            &[],
            Body::empty()
        )
        .await
        .0,
        200
    );
    let page = |url: String| {
        let app = f.app.clone();
        async move {
            let (code, _, body) = fetch(
                &app,
                Method::GET,
                &url,
                Some("test-person"),
                &[],
                Body::empty(),
            )
            .await;
            (code, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    let (code, first) = page("/v2/files?all=true&limit=1".into()).await;
    assert_eq!(code, 200);
    assert_eq!(first["files"][0]["id"], names[0]);
    let version = first["revision"].as_u64().unwrap();
    let after = first["next_cursor"].as_str().unwrap();
    let next = format!("/v2/files?all=true&limit=2&revision={version}&after={after}");
    let (code, second) = page(next.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(second["revision"], version);
    assert_eq!(second["files"][0]["id"], names[1]);
    assert_eq!(second["files"][1]["id"], names[2]);
    assert!(second["files"][1]["trash"].is_object());
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            &format!("{target}/restore"),
            Some("test-person"),
            &[JSON],
            Body::empty()
        )
        .await
        .0,
        200
    );
    assert_eq!(page(next).await.0, 409);
    let (_, fresh) = page("/v2/files?all=true".into()).await;
    assert!(fresh["revision"].as_u64().unwrap() > version);
    assert!(
        fresh["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["trash"].is_null())
    );
}

#[tokio::test]
async fn independent_daemons_have_independent_upload_slots() {
    let busy = Fixture::new();
    let available = Fixture::new();
    let full = busy
        .state
        .file_upload_slots()
        .try_acquire_many_owned(4)
        .unwrap();
    let upload = |app| {
        fetch(
            app,
            Method::POST,
            INGEST,
            Some("test-person"),
            &[OCTET],
            Body::from("fixture"),
        )
    };
    assert_eq!(upload(&busy.app).await.0, 429);
    assert_eq!(upload(&available.app).await.0, 201);
    drop(full);
    assert_eq!(upload(&busy.app).await.0, 201);
}

#[tokio::test]
async fn file_session_bearer_requires_a_current_local_wrapper_binding() {
    let f = Fixture::unopened();
    let task = f.adopt("current-wrapper").await;
    let (_, token) = f
        .state
        .tokens()
        .issue("current-wrapper", "first")
        .unwrap()
        .unwrap();
    let (_, old_token) = f
        .state
        .tokens()
        .issue("old-wrapper", "first")
        .unwrap()
        .unwrap();
    let foreign_state = f
        .state
        .clone()
        .with_host_id(vapor_proto::HostId("other-device".into()));
    let foreign_app = crate::http::router(foreign_state);
    assert_eq!(
        fetch(
            &foreign_app,
            Method::GET,
            "/v2/files/status",
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        403
    );
    f.state
        .event_log()
        .note_session(&task.id, Some("old-wrapper"));
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            INGEST,
            Some(&old_token),
            &[OCTET],
            Body::from("stale")
        )
        .await
        .0,
        403
    );
    assert!(
        !f.state
            .database_path()
            .unwrap()
            .with_file_name("files")
            .exists()
    );
    f.state
        .event_log()
        .note_session(&task.id, Some("current-wrapper"));
    // The owner changes after authorization, while the producer streams its only frame.
    let s = Service::open(&f.state).unwrap();
    let body = Body::from_stream(futures_util::stream::once(async move {
        s.db.execute("UPDATE core_tasks SET record_json=json_set(record_json,'$.host_id','other-device') WHERE id=?1",[task.id]).unwrap();
        Ok::<_, io::Error>("rebound")
    }));
    assert_eq!(
        fetch(&f.app, Method::POST, INGEST, Some(&token), &[OCTET], body)
            .await
            .0,
        403
    );
    let s = Service::open(&f.state).unwrap();
    assert_eq!(manifest::status(&s.db).unwrap().files, 0);
}

#[tokio::test]
async fn current_trash_reissues_a_mismatched_notice_and_skips_a_superseded_cycle() {
    let f = Fixture::new();
    let (code, _, body) = fetch(
        &f.app,
        Method::POST,
        INGEST,
        Some("test-person"),
        &[OCTET],
        Body::from("receipt"),
    )
    .await;
    assert_eq!(code, 201);
    let file: manifest::FileMeta = serde_json::from_slice(&body).unwrap();
    let mut s = Service::open(&f.state).unwrap();
    let at = DaemonState::now_secs() as i64 - 86_400 * 31;
    let by = || manifest::TrashBy::Person {
        actor: "person",
        host: "test",
    };
    let cycle = manifest::trash(&mut s.db, &file.id, by(), at)
        .unwrap()
        .cycle;
    s.db.execute_batch("CREATE TRIGGER interrupted_notice BEFORE UPDATE OF noticed_at ON file_trash BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    assert!(s.deliver(&f.state).is_err());
    s.db.execute_batch("DROP TRIGGER interrupted_notice;
      UPDATE notifications SET origin='declared',title='Restored independent report' WHERE signal='files.purge.notice';
      UPDATE local_file_intent SET retry_at=0;").unwrap();
    let _ = s.deliver(&f.state);
    s.db.execute("UPDATE local_file_intent SET retry_at=0", [])
        .unwrap();
    s.deliver(&f.state).unwrap();
    let noticed = manifest::get(&s.db, &file.id)
        .unwrap()
        .unwrap()
        .trash
        .unwrap()
        .noticed_at
        .expect("current cycle needs an authentic new report");
    assert_eq!(s.db.query_row("SELECT COUNT(*) FROM notifications WHERE signal='files.purge.notice' AND origin='detected'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(s.db.query_row("SELECT COUNT(*) FROM notifications WHERE origin='declared' AND title='Restored independent report'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert!(!manifest::purge_due(&mut s.db, &file.id, cycle, noticed + 7 * 86400 - 1).unwrap());
    manifest::restore(&mut s.db, &file.id).unwrap();
    manifest::trash(&mut s.db, &file.id, by(), at + 1).unwrap();
    manifest::restore(&mut s.db, &file.id).unwrap();
    s.deliver(&f.state).unwrap();
    assert_eq!(
        s.db.query_row(
            "SELECT COUNT(*) FROM notifications WHERE signal='files.purge.notice'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[tokio::test]
async fn a_body_crossing_utc_midnight_spends_the_day_of_admission() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let f = Fixture::new();
    let clock = Arc::new(AtomicI64::new(86_399));
    let producer = Arc::clone(&clock);
    let body = Body::from_stream(futures_util::stream::once(async move {
        producer.store(86_400, Ordering::SeqCst);
        Ok::<_, io::Error>("midnight")
    }));
    let state = f.state.clone();
    let (made_at, day) = crate::blocking::run(move || {
        let mut service = Service::open(&state).unwrap();
        let policy = size::Policy::load(&service.store).unwrap();
        let entry = Create {
            kind: FileKind::Markdown,
            way: Way::Imported,
            name: "note.md".into(),
            mime: Some("text/markdown".into()),
            holder: None,
        };
        let reader = stream::Upload::new(body, None, policy.cap);
        let value = entry
            .admit(
                &mut service,
                &state,
                &Caller::Person,
                reader,
                &policy,
                || clock.load(Ordering::SeqCst),
            )
            .unwrap();
        let day: i64 = service
            .db
            .query_row("SELECT day FROM file_admission", [], |r| r.get(0))
            .unwrap();
        // Delaying publication past midnight cannot commit a second file to the old day.
        let before_midnight = std::cell::Cell::new(172_799);
        let refused = entry
            .admit(
                &mut service,
                &state,
                &Caller::Person,
                &b"late"[..],
                &policy,
                || {
                    let at = before_midnight.get();
                    before_midnight.set(172_800);
                    at
                },
            )
            .unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            service
                .db
                .query_row("SELECT COUNT(*) FROM file_admission", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        entry
            .admit(
                &mut service,
                &state,
                &Caller::Person,
                &b"late"[..],
                &policy,
                || 172_800,
            )
            .unwrap();
        assert_eq!(
            service
                .db
                .query_row("SELECT COUNT(*) FROM file_admission WHERE day=2", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        (value["made_at"].as_i64().unwrap(), day)
    })
    .await
    .unwrap();
    assert_eq!((made_at, day), (86_400, 1));
}

#[tokio::test]
async fn issued_trash_preserves_live_references_requires_current_ownership_and_cannot_confirm_a_pause()
 {
    let f = Fixture::new();
    let task = f.adopt("retention-wrapper").await;
    let (_, token) = f
        .state
        .tokens()
        .issue("retention-wrapper", "first")
        .unwrap()
        .unwrap();
    let mut s = Service::open(&f.state).unwrap();
    let at = DaemonState::now_secs() as i64;
    let session_actor = format!("session/{}", task.id);
    // A session cannot delete a file it did not create.
    let person_id = manifest_fixture(&mut s.db, 16, 1024, at);
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &format!("/v2/files/{person_id}"),
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        403
    );
    // Only manifests are needed to exercise the 1 GiB pause across daily 500 MiB session caps.
    let earlier_a = manifest_fixture_by(&mut s.db, 18, 400 << 20, at - 2 * 86_400, &session_actor);
    let earlier_b = manifest_fixture_by(&mut s.db, 19, 400 << 20, at - 86_400, &session_actor);
    for prior in [&earlier_a, &earlier_b] {
        assert_eq!(
            fetch(
                &f.app,
                Method::DELETE,
                &format!("/v2/files/{prior}"),
                Some(&token),
                &[],
                Body::empty()
            )
            .await
            .0,
            200
        );
    }
    let id = manifest_fixture_by(&mut s.db, 17, 224 << 20, at, &session_actor);
    let path = format!("/v2/files/{id}");
    manifest::set_holder(&mut s.db, &id, "writing/test", true).unwrap();
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &path,
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        409
    );
    manifest::set_holder(&mut s.db, &id, "writing/test", false).unwrap();
    manifest::set_pin(&mut s.db, &id, &f.state.host_id().0, true).unwrap();
    for verb in ["pin", "unpin", "restore"] {
        assert_eq!(
            fetch(
                &f.app,
                Method::POST,
                &format!("{path}/{verb}"),
                Some(&token),
                &[JSON],
                Body::empty()
            )
            .await
            .0,
            403
        );
    }
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &path,
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        409
    );
    manifest::set_pin(&mut s.db, &id, &f.state.host_id().0, false).unwrap();
    s.db.execute("UPDATE core_tasks SET record_json=json_set(record_json,'$.session_id','new-wrapper') WHERE id=?1",[&task.id]).unwrap();
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &path,
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        403
    );
    assert!(manifest::get(&s.db, &id).unwrap().unwrap().trash.is_none());
    s.db.execute("UPDATE core_tasks SET record_json=json_set(record_json,'$.session_id','retention-wrapper') WHERE id=?1",[&task.id]).unwrap();
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &path,
            Some(&token),
            &[],
            Body::empty()
        )
        .await
        .0,
        200
    );
    let pause = manifest::status(&s.db).unwrap().purge_pause.unwrap();
    assert_eq!((pause.files, pause.bytes), (3, 1 << 30));
    assert_eq!(pause.actor, format!("session/{}", task.id));
    assert!(
        s.store
            .unresolved_notification("files.purge.paused")
            .unwrap()
            .unwrap()
            .content
            .body
            .unwrap()
            .contains(&pause.actor)
    );
    let cycle = manifest::get(&s.db, &id).unwrap().unwrap().trash.unwrap();
    assert!(cycle.noticed_at.is_some());
    assert_eq!(
        fetch(
            &f.app,
            Method::POST,
            "/v2/files/purge/confirm",
            Some(&token),
            &[JSON],
            Body::from(json!({"through_cycle":pause.through_cycle}).to_string())
        )
        .await
        .0,
        403
    );
    assert!(!manifest::purge_due(&mut s.db, &id, cycle.cycle, at + 40 * 86400).unwrap());
}

// spec[verify files.ingest.bytes-not-paths]
#[tokio::test]
async fn dispatch_capture_imports_reviewed_bytes_without_a_device_path() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let f = Fixture::new();
    let input = b"Review this idea";
    let capture = |data: &[u8]| {
        serde_json::from_value::<capture::Capture>(
            json!({"kind":"text","data": STANDARD.encode(data)}),
        )
        .unwrap()
    };
    let id = capture(input).import(f.state.clone()).await.unwrap();
    assert_eq!(capture(input).import(f.state.clone()).await.unwrap(), id);
    let (status, _, bytes) = fetch(
        &f.app,
        Method::GET,
        &format!("/v2/files/{id}"),
        Some("test-person"),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, input);
}

#[tokio::test]
async fn dispatch_capture_requires_a_paired_host_and_a_closed_request() {
    let f = Fixture::new();
    let paired = crate::http::relay_router(f.state.clone());
    let (_, _, bytes) = fetch(&paired, Method::GET, "/v2/meta", None, &[], Body::empty()).await;
    assert!(String::from_utf8(bytes).unwrap().contains(capture::FEATURE));
    let mut input = json!({"host_id": f.state.host_id(), "prompt":"Read this", "route":{"choice":"auto","ultra":false},
        "capture":{"kind":"text","data":"aGk="}});
    let send = async |app: &Router, body: &Value, token: Option<&str>| {
        fetch(
            app,
            Method::POST,
            "/v2/dispatch",
            token,
            &[JSON],
            Body::from(body.to_string()),
        )
        .await
        .0
    };
    assert_eq!(
        send(&f.app, &input, Some("test-person")).await,
        StatusCode::FORBIDDEN
    );
    input["host_id"] = json!("other");
    assert_eq!(send(&paired, &input, None).await, StatusCode::CONFLICT);
    input["host_id"] = json!(f.state.host_id());
    for prompt in ["@vapor", " @vapor:  ", "  "] {
        input["prompt"] = json!(prompt);
        assert_eq!(
            send(&paired, &input, None).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let service = Service::open(&f.state).unwrap();
    assert!(
        manifest::list(&service.db, &Default::default())
            .unwrap()
            .is_empty()
    );
    input["prompt"] = json!("Read this");
    input["unexpected"] = json!(true);
    assert_eq!(
        send(&paired, &input, None).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    input.as_object_mut().unwrap().remove("unexpected");
    for capture in [
        Value::Null,
        json!({"kind":"text","data":"aGk=","path":"surprise"}),
        json!({"kind":"pdf","data":"aGk="}),
        json!({"kind":"jpeg","data":"aGk="}),
        json!({"kind":"text","data":"aGk"}),
    ] {
        input["capture"] = capture;
        assert_eq!(
            send(&paired, &input, None).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert!(f.state.list_tasks().is_empty());
}

#[tokio::test]
async fn session_file_access_is_scoped_blocks_uncleared_holds_hides_object_paths_and_restricts_trash()
 {
    let f = Fixture::new();
    let task_a = f.adopt("wrapper-a").await;
    let (_, token_a) = f
        .state
        .tokens()
        .issue("wrapper-a", "first")
        .unwrap()
        .unwrap();
    let task_b = f.adopt("wrapper-b").await;

    let upload_as = |token: String, name: &'static str, body: &'static str| {
        let app = f.app.clone();
        async move {
            let uri =
                format!("/v2/files?kind=markdown&way=imported&name={name}&mime=text%2Fmarkdown");
            let (code, _, bytes) = fetch(
                &app,
                Method::POST,
                &uri,
                Some(&token),
                &[OCTET],
                Body::from(body),
            )
            .await;
            assert_eq!(
                code,
                StatusCode::CREATED,
                "{}",
                String::from_utf8_lossy(&bytes)
            );
            FileId::try_from(
                serde_json::from_slice::<Value>(&bytes).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
            .unwrap()
        }
    };

    let person_granted = upload_as("test-person".into(), "granted.md", "granted reference").await;
    let person_delivered =
        upload_as("test-person".into(), "delivered.md", "delivered attachment").await;
    let person_held = upload_as(
        "test-person".into(),
        "secret.md",
        "API_KEY=person_held_secret",
    )
    .await;
    let a_clean = upload_as(token_a.clone(), "own.md", "own session note").await;

    let (person_clean, b_clean, a_held) = {
        let mut s = Service::open(&f.state).unwrap();
        let at = DaemonState::now_secs() as i64;
        let holder_a = format!("session/{}", task_a.id);
        let holder_b = format!("session/{}", task_b.id);
        let person_clean = manifest_fixture(&mut s.db, 31, 64, at);
        let b_clean = manifest_fixture_by(&mut s.db, 32, 64, at, &holder_b);
        let a_held = manifest_fixture_by(&mut s.db, 33, 64, at, &holder_a);
        s.db.execute(
            "INSERT INTO local_file_intent(once_key,kind,file_id,data)
             VALUES(?1,'screen-notice',?2,'{\"reason\":\"credential\"}')",
            vapor_os::rusqlite::params![format!("hold/{a_held}/credential"), a_held.as_str()],
        )
        .unwrap();
        manifest::set_holder(&mut s.db, &person_granted, &holder_a, true).unwrap();
        manifest::set_holder(&mut s.db, &person_held, &holder_a, true).unwrap();
        (person_clean, b_clean, a_held)
    };
    capture::grant_to_session(f.state.clone(), person_delivered.clone(), task_a.id.clone())
        .await
        .unwrap();

    // 1. Listing as session_a never leaks ungranted person or other-session files.
    for list_uri in ["/v2/files", "/v2/files?all=true", "/v2/files?limit=1"] {
        let (code, _, bytes) = fetch(
            &f.app,
            Method::GET,
            list_uri,
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        let ids: Vec<&str> = payload["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(!ids.contains(&person_clean.as_str()), "{list_uri}: {ids:?}");
        assert!(!ids.contains(&b_clean.as_str()), "{list_uri}: {ids:?}");
        if list_uri == "/v2/files" {
            let mut expected = vec![
                a_clean.as_str(),
                a_held.as_str(),
                person_delivered.as_str(),
                person_granted.as_str(),
                person_held.as_str(),
            ];
            expected.sort_unstable();
            assert_eq!(ids, expected);
        }
    }

    // 2. Ungranted files cannot be read or inspected by session_a.
    for ungranted in [&person_clean, &b_clean] {
        for suffix in ["", "/meta", "/meta?path=true"] {
            let (code, _, _) = fetch(
                &f.app,
                Method::GET,
                &format!("/v2/files/{ungranted}{suffix}"),
                Some(&token_a),
                &[],
                Body::empty(),
            )
            .await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{ungranted}{suffix}");
        }
    }

    // 3. Clean owned or granted files allow byte reads and metadata, never ?path=true.
    for (allowed, expected_bytes) in [
        (&a_clean, &b"own session note"[..]),
        (&person_granted, &b"granted reference"[..]),
        (&person_delivered, &b"delivered attachment"[..]),
    ] {
        let (code, _, bytes) = fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{allowed}"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(bytes, expected_bytes);

        let (code, _, meta_bytes) = fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{allowed}/meta"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let meta: Value = serde_json::from_slice(&meta_bytes).unwrap();
        assert!(meta.get("path").is_none());

        let (code, _, path_bytes) = fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{allowed}/meta?path=true"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert!(
            !String::from_utf8_lossy(&path_bytes).contains("files/objects"),
            "must never leak global object path"
        );
    }

    // 4. Files carrying an uncleared secret Hold never serve bytes to Caller::Session.
    for held in [&a_held, &person_held] {
        let (code, _, _) = fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{held}"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "uncleared hold on {held}");
    }

    // Once the person resolves the screen hold notification, granted byte reads succeed,
    // while ?path=true remains forbidden for Caller::Session.
    {
        let s = Service::open(&f.state).unwrap();
        let row = s
            .store
            .unresolved_notification(&format!("files.screen/{person_held}"))
            .unwrap()
            .unwrap();
        let write = vapor_store::notifications::Write {
            host: &f.state.host_id().0,
            request_id: Some("clear-hold-test"),
            writer: "person",
            trust: vapor_events::Trust::Internal,
            now: crate::notifications_v2::now(),
        };
        s.store
            .notification_step(
                write,
                &row.id,
                &vapor_store::notifications::Step::Resolve(vapor_notify::Reason::Cleared),
            )
            .unwrap()
            .unwrap();
    }
    let (code, _, bytes) = fetch(
        &f.app,
        Method::GET,
        &format!("/v2/files/{person_held}"),
        Some(&token_a),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(bytes, b"API_KEY=person_held_secret");
    assert_eq!(
        fetch(
            &f.app,
            Method::GET,
            &format!("/v2/files/{person_held}/meta?path=true"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // 5. Caller::Session cannot DELETE files it did not create, even if granted and unheld.
    {
        let mut s = Service::open(&f.state).unwrap();
        let holder_a = format!("session/{}", task_a.id);
        manifest::set_holder(&mut s.db, &person_granted, &holder_a, false).unwrap();
    }
    for not_mine in [&person_clean, &b_clean, &person_granted, &person_delivered] {
        let (code, _, _) = fetch(
            &f.app,
            Method::DELETE,
            &format!("/v2/files/{not_mine}"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "must not trash {not_mine}");
    }
    assert_eq!(
        fetch(
            &f.app,
            Method::DELETE,
            &format!("/v2/files/{a_clean}"),
            Some(&token_a),
            &[],
            Body::empty(),
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn dispatch_attachment_grant_is_written_before_rex_spawn_and_fails_closed_on_error() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct GrantCheckingRex {
        state: DaemonState,
        spawns: Arc<AtomicUsize>,
        saw_grant_before_spawn: Arc<AtomicBool>,
    }

    impl crate::rex_client::RexClient for GrantCheckingRex {
        fn for_selected_model(&self) -> Result<Arc<dyn crate::rex_client::RexClient>, String> {
            Ok(Arc::new(Self {
                state: self.state.clone(),
                spawns: Arc::clone(&self.spawns),
                saw_grant_before_spawn: Arc::clone(&self.saw_grant_before_spawn),
            }))
        }

        fn list_sessions(&self) -> Result<Vec<vapor_core::RexSessionInfo>, String> {
            Ok(vec![])
        }

        fn create_session(
            &self,
            _label: &str,
            _cwd: &str,
            _window_label: &str,
            _pane_label: &str,
            task_id: &str,
            _provider: vapor_proto::ProviderKind,
        ) -> Result<crate::rex_client::RexSpawnResult, String> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            let s = Service::open(&self.state).map_err(|e| e.to_string())?;
            let count: i64 =
                s.db.query_row(
                    "SELECT COUNT(*) FROM local_file_grant WHERE session=?1",
                    [task_id],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if count == 1 {
                self.saw_grant_before_spawn.store(true, Ordering::SeqCst);
            }
            Ok(crate::rex_client::RexSpawnResult {
                session_id: "rex-s".into(),
                window_id: Some("rex-w".into()),
                block_id: Some("rex-b".into()),
            })
        }

        fn create_window(
            &self,
            _session_id: &str,
            _cwd: &str,
            _window_label: &str,
            _pane_label: &str,
            _task_id: &str,
            _provider: vapor_proto::ProviderKind,
        ) -> Result<crate::rex_client::RexSpawnResult, String> {
            Err("unexpected create_window".into())
        }

        fn split_block(
            &self,
            _session_id: &str,
            _window_id: &str,
            _anchor_block_id: &str,
            _direction: vapor_core::SplitDirection,
            _cwd: &str,
            _pane_label: &str,
            _task_id: &str,
            _provider: vapor_proto::ProviderKind,
        ) -> Result<crate::rex_client::RexSpawnResult, String> {
            Err("unexpected split_block".into())
        }

        fn focus_block(
            &self,
            _rex_session: &str,
            _rex_window: Option<&str>,
            _rex_block: Option<&str>,
        ) -> Result<vapor_proto::FocusTaskResponse, String> {
            Err("unexpected focus_block".into())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let spawns = Arc::new(AtomicUsize::new(0));
    let saw_grant = Arc::new(AtomicBool::new(false));
    let base_state = DaemonState::new(
        Default::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_path_buf());
    let rex = GrantCheckingRex {
        state: base_state.clone(),
        spawns: Arc::clone(&spawns),
        saw_grant_before_spawn: Arc::clone(&saw_grant),
    };
    let state = base_state.with_rex_client(Arc::new(rex));
    let attached_id = FileId::from_digest(&[5; 32], &[7; 32]);

    {
        let s = Service::open(&state).unwrap();
        s.db.execute_batch(
            "CREATE TRIGGER fail_file_grant BEFORE INSERT ON local_file_grant
             BEGIN SELECT RAISE(ABORT, 'synthetic grant failure'); END;",
        )
        .unwrap();
    }

    let make_req = || vapor_proto::dispatch::RoutedDispatchRequest {
        prompt: "Read the attachment".into(),
        project: None,
        cwd: Some(dir.path().to_string_lossy().into_owned()),
        host_id: Some(state.host_id().clone()),
        route: vapor_proto::dispatch::DispatchRoute {
            choice: vapor_proto::dispatch::ModelChoice::Auto,
            ultra: false,
        },
        receipt: None,
        provider: None,
    };

    assert!(
        state
            .dispatch_routed(make_req(), Some(attached_id.clone()))
            .await
            .is_err()
    );
    assert_eq!(spawns.load(Ordering::SeqCst), 0);
    assert!(state.list_tasks().is_empty());

    {
        let s = Service::open(&state).unwrap();
        s.db.execute_batch("DROP TRIGGER fail_file_grant;").unwrap();
    }

    state
        .dispatch_routed(make_req(), Some(attached_id))
        .await
        .expect("dispatch succeeds once grant write succeeds");
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
    assert!(
        saw_grant.load(Ordering::SeqCst),
        "local_file_grant must exist in SQLite before Rex spawns the session pane"
    );
}

#[tokio::test]
async fn service_open_fast_path_matches_journal_schema_and_preserves_tamper_checks() {
    {
        let probe = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
        probe
            .execute_batch(
                "CREATE TABLE file_standalone_key (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    key BLOB NOT NULL CHECK(length(key)=32)
                );",
            )
            .unwrap();
        manifest::initialize(&probe).unwrap();
        probe.execute_batch(include_str!("journal.sql")).unwrap();
        let mut stmt = probe
            .prepare(
                "SELECT type, name FROM sqlite_master
                 WHERE name='file_standalone_key' OR name LIKE 'local_%'
                 ORDER BY name",
            )
            .unwrap();
        let actual: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let expected: Vec<(String, String)> = service::REQUIRED_JOURNAL_OBJECTS
            .iter()
            .map(|(t, n)| ((*t).into(), (*n).into()))
            .collect();
        assert_eq!(actual, expected);
    }

    let f = Fixture::unopened();
    let (code, _, body) = fetch(
        &f.app,
        Method::POST,
        INGEST,
        Some("test-person"),
        &[OCTET],
        Body::from("fast-path-fixture"),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED);
    let created: Value = serde_json::from_slice(&body).unwrap();
    let id = created["id"].as_str().unwrap();

    let db_path = f.state.database_path().unwrap();
    let data_dir = db_path.parent().unwrap();
    let library_id_path = data_dir.join("files/library-id");

    // Initialized Service::open takes neither files.lock() nor a SQLite write lock.
    {
        let files_dir = vapor_os::object_dir::ObjectDir::open(data_dir, "files").unwrap();
        let _held_flock = files_dir.lock().unwrap();
        let mut writer = vapor_store::sqlite_ffi::open_raw_for_tests(&db_path).unwrap();
        let _held_write_tx = writer
            .transaction_with_behavior(vapor_os::rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let opened = Service::open(&f.state).expect("fast path avoids flock and write lock");
        let file_id = FileId::try_from(id.to_owned()).unwrap();
        assert_eq!(
            manifest::get(&opened.db, &file_id).unwrap().unwrap().bytes,
            17
        );
    }

    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(&db_path).unwrap();
    let orig_key: Vec<u8> = raw
        .query_row(
            "SELECT key FROM file_standalone_key WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let orig_binding: Vec<u8> = raw
        .query_row(
            "SELECT binding FROM file_library_binding WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let orig_disk_binding = std::fs::read(&library_id_path).unwrap();

    // 1. Wrong standalone key fails HMAC verification on fast path.
    let mut wrong_key = orig_key.clone();
    wrong_key[0] ^= 0xff;
    raw.execute(
        "UPDATE file_standalone_key SET key=?1 WHERE singleton=1",
        [wrong_key.as_slice()],
    )
    .unwrap();
    assert!(Service::open(&f.state).is_err());
    raw.execute(
        "UPDATE file_standalone_key SET key=?1 WHERE singleton=1",
        [orig_key.as_slice()],
    )
    .unwrap();
    assert!(Service::open(&f.state).is_ok());

    // 2. Tampered file_library_binding row fails closed on fast path.
    let mut wrong_binding = orig_binding.clone();
    wrong_binding[0] ^= 0xff;
    raw.execute(
        "UPDATE file_library_binding SET binding=?1 WHERE singleton=1",
        [wrong_binding.as_slice()],
    )
    .unwrap();
    assert!(Service::open(&f.state).is_err());
    raw.execute(
        "UPDATE file_library_binding SET binding=?1 WHERE singleton=1",
        [orig_binding.as_slice()],
    )
    .unwrap();

    // 3. Tampered or missing files/library-id fails closed when files exist.
    let swapped = data_dir.join("files/library-id.swap");
    let mut wrong_disk = orig_disk_binding.clone();
    wrong_disk[0] ^= 0xff;
    std::fs::write(&swapped, &wrong_disk).unwrap();
    std::fs::rename(&swapped, &library_id_path).unwrap();
    assert!(Service::open(&f.state).is_err());

    std::fs::remove_file(&library_id_path).unwrap();
    assert!(Service::open(&f.state).is_err());

    std::fs::write(&library_id_path, &orig_disk_binding).unwrap();
    assert!(Service::open(&f.state).is_ok());

    // 4. Missing journal table falls back to slow path and restores the schema.
    raw.execute_batch("DROP TABLE local_file_grant;").unwrap();
    let reopened = Service::open(&f.state).unwrap();
    let restored: bool = reopened
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='local_file_grant')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(restored);

    // 5. Deleted standalone key with existing manifest refuses to mint a replacement key.
    raw.execute("DELETE FROM file_standalone_key", []).unwrap();
    let err = Service::open(&f.state)
        .err()
        .expect("missing key must fail");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("requires its original key"));
}
