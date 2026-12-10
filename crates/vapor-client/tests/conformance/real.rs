// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify the real event routes on a Unix socket, using a new daemon home and database.

use serde_json::json;
use std::error::Error;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_client::{Client, Cursor, Delivery, Endpoint};
use vapor_events::{Append, Draft, Origin, Refs, Retention, Subject, Timestamp};
use vapor_store::VaporStore;

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &self.0.id().to_string()])
                .status();
            let _ = self.0.wait();
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(30), conformance()).await?
}

async fn conformance() -> Result<(), Box<dyn Error>> {
    let binary = std::env::args_os()
        .nth(1)
        .ok_or("pass the built vapord executable")?;
    let binary = std::fs::canonicalize(binary)?;
    // A short socket name also fits Darwin's sockaddr_un.
    let home = tempfile::Builder::new()
        .prefix("vapor-event-test-")
        .tempdir_in("/tmp")?;
    let socket = home.path().join("events.sock");
    let state = home.path().join("pool.json");
    let log = std::fs::File::create(home.path().join("daemon.log"))?;
    let mut daemon = Daemon(
        Command::new(binary)
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("VAPOR_HOST_ID", "example")
            .arg("--socket")
            .arg(&socket)
            .arg("--state")
            .arg(&state)
            .arg("--plugins-dir")
            .arg(home.path().join("plugins"))
            .args(["--probe-interval-secs", "0"])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?,
    );
    let endpoint = format!("unix://{}", socket.display()).parse::<Endpoint>()?;
    let until = Instant::now() + Duration::from_secs(10);
    let client = loop {
        match Client::connect(endpoint.clone()).await {
            Ok(client) => break client,
            Err(vapor_client::Error::Io(_))
                if Instant::now() < until && daemon.0.try_wait()?.is_none() =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error.into()),
        }
    };
    let meta = client.metadata().clone();
    let db_path = state.with_file_name("vapor.db");
    if !db_path.is_file() {
        return Err("the isolated daemon did not create its database".into());
    }
    let store = VaporStore::open(&db_path, &meta.host)?;
    if store.event_log_id()? != meta.log.id {
        return Err("fixture database does not belong to the test daemon".into());
    }
    // The fixture writer appends through the store. The client itself only reads.
    let now = Timestamp::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
    );
    let append = Append::built_in(
        Draft {
            event_type: "session.started",
            subject: Subject::parse("session/conformance")?,
            refs: Refs::default(),
            time: None,
            data: json!({"fixture":true}),
        },
        &meta.host,
        Origin::INTERNAL,
        now,
    )?;
    let recorded = store
        .append_event(&append)?
        .ok_or("fixture event was not recorded")?;
    let mut follower = client.follow(Some(Cursor {
        host: meta.host,
        log: meta.log.id,
        seq: recorded.seq - 1,
    }));
    let Some(Delivery::Event(event)) = follower.next(0).await? else {
        return Err("daemon did not return the event".into());
    };
    assert_eq!(event.seq, recorded.seq);
    assert_eq!(event.r#type.as_str(), "session.started");
    assert_eq!(event.subject, "session/conformance");
    assert_eq!(event.data.get("fixture"), Some(&json!(true)));
    let saved = follower.cursor().clone();
    drop(follower);
    // The socket wins over an unused numeric-loopback fallback.
    let mut resumed = Client::connect_local(&socket, "127.0.0.1:9".parse()?)
        .await?
        .follow(Some(saved.clone()));
    assert_eq!(resumed.next(0).await?, Some(Delivery::Idle));
    assert_eq!(resumed.cursor(), &saved);
    // Removing only this test database's prefix exposes the native gap before
    // the next event. Starting with a cursor for a different log stops once.
    let next = store
        .append_event(&append)?
        .ok_or("second fixture event was not recorded")?;
    store.prune_events(
        Retention {
            max_age_ms: u64::MAX,
            max_rows: 1,
        },
        now.millis(),
    )?;
    let mut behind = Client::connect(endpoint.clone())
        .await?
        .follow(Some(Cursor {
            seq: recorded.seq - 1,
            ..saved.clone()
        }));
    let Some(Delivery::Gap(gap)) = behind.next(0).await? else {
        return Err("daemon omitted the fixture retention gap".into());
    };
    assert_eq!((gap.from, gap.to), (recorded.seq, next.seq - 1));
    let Some(Delivery::Event(last)) = behind.next(0).await? else {
        return Err("missing event after retention gap".into());
    };
    assert_eq!(last.seq, next.seq);
    let mut changed_log = Client::connect(endpoint).await?.follow(Some(Cursor {
        log: "previous-test-log".into(),
        ..saved.clone()
    }));
    assert_eq!(
        changed_log.next(0).await?,
        Some(Delivery::LogReset {
            host: saved.host,
            log: saved.log
        })
    );
    assert_eq!(changed_log.next(0).await?, None);
    println!(
        "Read the real local event, resumed at its saved cursor, observed a retention gap, and stopped on a changed log."
    );
    Ok(())
}
