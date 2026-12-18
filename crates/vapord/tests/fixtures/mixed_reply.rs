// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the extracted terminal through the native reader or a recorded
//! history response. Both require the same synthetic session and save action.

#[path = "native_reply.rs"]
mod native_reply;

use axum::{
    Json, Router,
    extract::{Path as Route, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use portable_pty::{MasterPty, PtySize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot};
use vapor_core::RoutingPolicy;
use vapor_proto::{AccountId, AdoptSessionRequest, HostId, ProviderKind, SessionId};
use vapor_vt::VtScreen;
use vapord::state::DaemonState;

const HOST: &str = "fixture-host";
const LISTEN: &str = "127.0.0.1:7845";
const TOKEN: &str = concat!(
    "0102030405060708090a0b0c0d0e0f10",
    "1112131415161718191a1b1c1d1e1f20"
);

#[derive(Clone)]
struct Fixture {
    reply: Arc<Value>,
    downloads: Arc<AtomicUsize>,
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("host").is_some_and(|h| h == LISTEN)
        && headers
            .get("authorization")
            .is_some_and(|v| v == &format!("Bearer {TOKEN}"))
}

async fn compact(
    State(fixture): State<Fixture>,
    headers: HeaderMap,
    Json(selection): Json<vapor_proto::chapters::SessionSummaryQuery>,
) -> Result<Json<Value>, StatusCode> {
    let source = &fixture.reply["turn"];
    let [task] = selection.tasks.as_slice() else {
        return Err(StatusCode::FORBIDDEN);
    };
    if !authorized(&headers)
        || !selection.valid()
        || selection.host_id != HOST
        || task.task_id != source["task_id"]
        || task.session_id.as_deref() != source["session_id"].as_str()
        || task.trail_session_id.as_deref() != source["trail_session_id"].as_str()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut batch = fixture.reply["compact"].clone();
    if !task.reply_excerpt {
        batch["sessions"][0]
            .as_object_mut()
            .unwrap()
            .remove("reply_excerpt");
    }
    Ok(Json(batch))
}

async fn history(
    State(fixture): State<Fixture>,
    Route(mode): Route<String>,
    Query(fields): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    let denied = StatusCode::FORBIDDEN;
    if !authorized(&headers) {
        return Err(denied);
    }
    if mode == "attachment" {
        // Count all attempts, including wrong selections, while the caption is open.
        fixture.downloads.fetch_add(1, Ordering::SeqCst);
    }
    let data = &fixture.reply;
    let source = &data["turn"];
    let matches = |key: &str| fields.get(key).map(String::as_str) == source[key].as_str();
    if !["host_id", "session_id", "task_id"]
        .into_iter()
        .all(matches)
    {
        return Err(denied);
    }
    if mode == "chapters" {
        if fields
            .get("timeline")
            .is_some_and(|id| Some(id.as_str()) != source["trail_session_id"].as_str())
        {
            return Err(denied);
        }
        return Ok(Json(data["overview"].clone()));
    }
    if !matches("trail_session_id")
        || !matches("exchange_id")
        || fields.get("turn").is_none_or(|n| n != "1")
    {
        return Err(denied);
    }
    match mode.as_str() {
        "turn" => Ok(Json(source.clone())),
        "attachment"
            if fields.get("expected_revision").map(String::as_str)
                == source["source_revision"].as_str()
                && fields.get("attachment_id").map(String::as_str)
                    == data["media"]["id"].as_str() =>
        {
            Ok(Json(data["media"].clone()))
        }
        _ => Err(denied),
    }
}

async fn reject_mismatches(reply: &Arc<Value>) {
    let source = &reply["turn"];
    let mut fields = HashMap::new();
    for key in [
        "host_id",
        "task_id",
        "session_id",
        "trail_session_id",
        "exchange_id",
    ] {
        fields.insert(key.to_string(), source[key].as_str().unwrap().to_string());
    }
    fields.insert("turn".into(), "1".into());
    fields.insert(
        "expected_revision".into(),
        source["source_revision"].as_str().unwrap().to_string(),
    );
    fields.insert(
        "attachment_id".into(),
        reply["media"]["id"].as_str().unwrap().to_string(),
    );
    let mut headers = HeaderMap::new();
    headers.insert("host", LISTEN.parse().unwrap());
    headers.insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    for key in fields.keys() {
        let mut wrong = fields.clone();
        wrong.insert(key.clone(), "stale".into());
        let isolated = Fixture {
            reply: reply.clone(),
            downloads: Arc::default(),
        };
        let response = history(
            State(isolated),
            Route("attachment".into()),
            Query(wrong),
            headers.clone(),
        )
        .await;
        assert_eq!(response.unwrap_err(), StatusCode::FORBIDDEN, "{key}");
    }
}

// A fresh personal profile is necessary for originals. Never reuse an existing
// daemon or credential, even if another reader is already using this port.
pub(super) async fn exercise(binary: &Path, native: bool) {
    let listener =
        std::net::TcpListener::bind(LISTEN).expect("mixed reply needs a free loopback listener");
    listener.set_nonblocking(true).unwrap();
    let listener = TcpListener::from_std(listener).unwrap();
    for (file, text) in [
        (".config/vapor/host-id", HOST),
        (".local/share/vapor/local-token", TOKEN),
    ] {
        let path = Path::new(file);
        vapor_os::private_file::create_dir(path.parent().unwrap(), true).unwrap();
        vapor_os::private_file::open(path, vapor_os::private_file::Create::New)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    // History must resolve the persisted wrapper on both the initial read
    // and withdrawal. The parent process installed a fresh private home.
    let state_path = native.then(|| {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        // Examples link the test-template feature. Reserve a new, empty file
        // so adoption exercises the daemon's normal durable migrations instead
        // of installing a prebuilt database with a Unix-only private hard link.
        fs::File::create_new(vapor_store::default_vapor_db_path(&home)).unwrap();
        home.join(".config/vapor/state.json")
    });
    let state = DaemonState::new(RoutingPolicy::default(), state_path, None)
        .with_host_id(HostId(HOST.into()));
    if native {
        native_reply::prepare(binary).await;
        state.set_local_token(TOKEN.into());
    }
    let row = state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("wrapped".into()),
            account_id: AccountId("fixture".into()),
            provider: ProviderKind::Claude,
            cwd: std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            rex_session: None,
            rex_block: None,
            native_session_id: Some("12345678-4321-4000-8000-123456789abc".into()),
        })
        .await
        .unwrap();
    if native {
        assert!(fs::metadata(".local/share/vapor/vapor.db").unwrap().len() > 0);
    }
    let reply: Value = serde_json::from_str(include_str!("mixed-reply.json")).unwrap();
    assert_eq!(row.id, reply["turn"]["task_id"]);
    let reply = Arc::new(reply);
    reject_mismatches(&reply).await;
    let downloads = Arc::new(AtomicUsize::new(0));
    let host = vapord::http::router(state);
    let app = if native {
        native_reply::verify(&host, &reply).await;
        host.clone()
    } else {
        Router::new()
            .route("/v1/history/session-summaries", post(compact))
            .route("/v1/history/{mode}", get(history))
            .with_state(Fixture {
                reply: reply.clone(),
                downloads: downloads.clone(),
            })
            .fallback_service(host.clone())
    };
    let counter = downloads.clone();
    let app = app.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let counter = counter.clone();
            async move {
                let path = req.uri().path();
                if native && path == "/v1/history/attachment" {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                if !(req.method() == "GET"
                    && (matches!(
                        path,
                        "/v1/tasks"
                            | "/v2/meta"
                            | "/v1/accounts"
                            | "/v1/missions"
                            | "/v1/snapshot"
                            | "/v1/projects"
                            | "/v1/hosts"
                            | "/v1/health"
                            | "/v1/events"
                            | "/v1/ws"
                    ) || path.starts_with("/v1/history/"))
                    || req.method() == "POST" && path == "/v1/history/session-summaries")
                {
                    return Err(StatusCode::NOT_FOUND);
                }
                Ok(next.run(req).await)
            }
        },
    ));
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    let cli = binary.to_owned();
    let trial = tokio::time::timeout(
        Duration::from_secs(35),
        tokio::task::spawn_blocking(move || {
            super::exercise_terminal(&cli, "http://127.0.0.1:7845", super::Terminal::Mixed)
        }),
    )
    .await;
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(6), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    trial.unwrap().unwrap();
    if native {
        native_reply::withdraw(binary, &host, &reply).await;
    }
    assert_eq!(
        downloads.load(Ordering::SeqCst),
        1,
        "only the explicit PDF save may request bytes"
    );
    println!(
        "The terminal read the full audio caption, restored the original and saved only the selected PDF."
    );
}

pub(super) fn read(
    terminal: &dyn MasterPty,
    input: &mut dyn Write,
    output: &Receiver<Vec<u8>>,
    deadline: Instant,
) -> Result<(), &'static str> {
    let mut screen = VtScreen::new(30, 120, 0);
    let mut cursor = Vec::new();
    let small = PtySize {
        rows: 14,
        cols: 30,
        pixel_width: 0,
        pixel_height: 0,
    };
    for (keys, expected) in [
        ("", "Session detail"),
        (".", "Read chapters"),
        ("\x1b[B\r", "Latest turn 1"),
        ("x", "Published."),
        ("", "c More"),
        ("\x1b[F", "Finish here."),
        ("c", "c Back"),
        ("]s\x1b[F", "Final bar."),
        ("\x1b", "Finish here."),
        ("]", "Page 4"),
        ("]", "Rehearsal"),
        ("[", "Page 4"),
        ("s", "Saved ./"),
        ("x", "Latest turn 1"),
    ] {
        if expected == "c More" {
            terminal
                .resize(small)
                .map_err(|_| "resize the mixed reply")?;
            screen.resize(small.rows.into(), small.cols.into());
        }
        input
            .write_all(keys.as_bytes())
            .map_err(|_| "send a reply shortcut")?;
        loop {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or("mixed reply deadline")?;
            let Ok(bytes) = output.recv_timeout(left) else {
                eprintln!("Waiting for {expected}: {:?}", screen.visible_lines());
                return Err("mixed reply did not update");
            };
            cursor.extend_from_slice(&bytes);
            if !super::answer_cursor(&mut cursor, input) {
                return Err("cursor request");
            }
            cursor.drain(..cursor.len().saturating_sub(3));
            screen.feed(&bytes);
            let lines = screen.visible_lines().join("\n");
            if lines.contains("HiddenPrivateJasmine618") {
                return Err("private content in a reply");
            }
            if lines.contains(expected) {
                break;
            }
        }
    }
    let mut files = fs::read_dir(".")
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("vapor-"));
    let saved = files.next().ok_or("missing PDF")?.path();
    if files.next().is_some()
        || saved.extension().is_none_or(|s| s != "pdf")
        || fs::read(saved).map_err(|_| "read PDF")? != b"%PDF-1.7\n%%EOF\n"
    {
        return Err("incorrect copy");
    }
    Ok(())
}
