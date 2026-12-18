// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! UTF-8 JSON lines between a local picker and its child process. No paths,
//! device credentials, external open requests or filesystem errors cross it.

use super::{Instant, LIFETIME, MAX_REQUESTS, WAIT, bounded, perform, visit::Visit};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use vapor_files::preview::BLOCK_BYTES;
use vapor_tui::directory::Page;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Query {
    Open {},
    List {
        handle: String,
        after: Option<String>,
    },
    Read {
        handle: String,
        index: usize,
    },
    Check {
        handle: String,
    },
    Close {},
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Answer {
    Page(Page),
    Block {
        handle: String,
        index: usize,
        data: String,
    },
    Current {
        handle: String,
    },
    Unavailable,
    Closed,
}

fn query(input: &mut impl BufRead) -> Option<Query> {
    let mut bytes = Vec::new();
    let n = input.take(514).read_until(b'\n', &mut bytes).ok()?;
    // Serde can decode a tagged enum from a positional array. The protocol
    // requires an explicit object. Decode the original bytes to catch duplicates.
    if n > 513 || bytes.pop()? != b'\n' || !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

impl Query {
    fn answer(self, visit: &mut Visit) -> Option<Answer> {
        match self {
            Self::Open {} => visit.list(&visit.root.clone(), None).map(Answer::Page),
            Self::List { handle, after } => visit.list(&handle, after.as_deref()).map(Answer::Page),
            Self::Read { handle, index } => {
                let (_, bytes) = visit.read(&handle)?;
                let block = bytes.chunks(BLOCK_BYTES).nth(index)?;
                Some(Answer::Block {
                    handle,
                    index,
                    data: STANDARD.encode(block),
                })
            }
            Self::Check { handle } => visit.check(&handle).map(|_| Answer::Current { handle }),
            Self::Close {} => None,
        }
    }
}

fn encode(answer: Answer) -> Option<Vec<u8>> {
    let limit = if matches!(answer, Answer::Block { .. }) {
        352 << 10
    } else {
        32 << 10
    };
    let mut bytes = serde_json::to_vec(&answer).ok()?;
    bytes.push(b'\n');
    (bytes.len() <= limit).then_some(bytes)
}

pub(super) async fn serve() -> io::Result<i32> {
    let (input, mut output) = vapor_os::import_file::directory::viewer_pipes()?;
    let mut reader = BufReader::new(input);
    let mut session = None;
    let expires = Instant::now() + LIFETIME;
    for _ in 0..MAX_REQUESTS {
        // No first byte denotes an idle visit. A partial line cannot extend
        // the operation deadline and EOF closes all handles.
        let Some(mut input) = bounded(expires, move || {
            (!reader.fill_buf().ok()?.is_empty()).then_some(reader)
        })
        .await
        else {
            return Ok(0);
        };
        let until = (Instant::now() + WAIT).min(expires);
        let parsed = bounded(until, move || Some((query(&mut input)?, input))).await;
        let mut next = None;
        let response = match parsed {
            Some((Query::Close {}, _)) => encode(Answer::Closed),
            Some((request, input)) => {
                next = Some(input);
                let target = match &request {
                    Query::Open {} | Query::Close {} => None,
                    Query::List { handle, .. }
                    | Query::Check { handle }
                    | Query::Read { handle, .. } => Some(handle.clone()),
                };
                perform(&mut session, target, until, move |visit| {
                    encode(request.answer(visit)?)
                })
                .await
            }
            None => None,
        };
        let failed = response.is_none();
        let bytes = response
            .or_else(|| encode(Answer::Unavailable))
            .ok_or(io::ErrorKind::InvalidData)?;
        // On a timed-out request permit only the fixed failure line to leave.
        let finish = if failed {
            Instant::now() + std::time::Duration::from_millis(100)
        } else {
            until
        };
        output = bounded(finish, move || {
            if Instant::now() >= finish {
                return None;
            }
            output.write_all(&bytes).ok()?;
            Some(output)
        })
        .await
        .ok_or(io::ErrorKind::TimedOut)?;
        if failed {
            return Ok(1);
        }
        let Some(input) = next else { return Ok(0) };
        reader = input;
    }
    Ok(0)
}

#[cfg(test)]
pub(super) fn exchange(visit: &mut Visit, line: &str) -> Option<serde_json::Value> {
    let request = query(&mut line.as_bytes())?;
    let bytes = encode(request.answer(visit)?)?;
    serde_json::from_slice(&bytes).ok()
}

#[test]
fn requests_are_bounded_explicit_objects_with_no_path_or_writer_fields() {
    for request in [
        r#"{"op":"open","root":"../"}"#,
        r#"{"op":"open","op":"close"}"#,
        r#"{"op":"close","path":"a"}"#,
        r#"{"op":"read","index":-1,"handle":"id"}"#,
        r#"{"op":"read","index":1,"handle":"a","handle":"b"}"#,
        r#"{"op":"list","handle":"id","writer":"person"}"#,
        r#"{"op":"save","handle":"id"}"#,
        r#"["open"]"#,
    ] {
        assert!(
            query(&mut format!("{request}\n").as_bytes()).is_none(),
            "{request}"
        );
    }
    let open = r#"{"op":"open"}"#;
    assert!(query(&mut open.as_bytes()).is_none());
    assert!(query(&mut format!("{open:512}\n").as_bytes()).is_some());
    assert!(query(&mut format!("{open:513}\n").as_bytes()).is_none());
}
