// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The panel uses the same local file authority and streaming integrity checks as export.
//! Never resolve a path provided by a tab, or auto-open a file on receipt.

mod music;

use super::{Client, FileId, FileMeta, page};
use std::path::Path;
use vapor_tui::app::{
    original::file_png,
    panel::files::{Action, Answer, Request},
};

const TEXT_LIMIT: u64 = 256 * 1024;
const IMAGE_LIMIT: u64 = 12 * 1024 * 1024;

fn extension(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/pdf" => ".pdf",
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        "image/gif" => ".gif",
        "image/avif" => ".avif",
        "video/mp4" => ".mp4",
        "video/quicktime" => ".mov",
        "video/webm" => ".webm",
        "audio/wav" => ".wav",
        "audio/mpeg" => ".mp3",
        "audio/mp4" => ".m4a",
        "audio/ogg" => ".ogg",
        "text/plain" | "text/markdown" | "application/json" | "application/x-ndjson" => ".txt",
        _ => return None,
    })
}

fn viewer(path: &Path) -> bool {
    let Ok(viewer) = vapor_os::process::file_viewer(path) else {
        return false;
    };
    let mut launch = tokio::process::Command::from(viewer);
    launch
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match launch.spawn() {
        Ok(mut child) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            true
        }
        Err(_) => false,
    }
}

async fn copy(client: &Client, meta: &FileMeta, open: bool) -> Option<Answer> {
    let ext = extension(&meta.mime);
    if open && ext.is_none() {
        return None;
    }
    let mut file = tempfile::Builder::new()
        .prefix("vapor-")
        .suffix(ext.unwrap_or(".bin"))
        .tempfile_in(".")
        .ok()?;
    let (size, hash) = client.copy(&meta.id, &mut file).await.ok()?;
    if size != meta.bytes || hash != meta.sha256 {
        return None;
    }
    let (file, path) = file.keep().ok()?;
    drop(file);
    let opened = open && viewer(&path);
    let action = if opened { "Opened" } else { "Saved" };
    Some(Answer::Copied {
        id: meta.id.to_string(),
        notice: format!("{action} ./{}", path.file_name()?.to_str()?),
    })
}

async fn preview(client: &Client, meta: FileMeta) -> Option<Answer> {
    let image = matches!(
        meta.mime.as_str(),
        "image/png" | "image/gif" | "image/jpeg" | "image/webp"
    ) || meta.name.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "gif" | "jpg" | "jpeg" | "webp"
        )
    });
    let limit = if image { IMAGE_LIMIT } else { TEXT_LIMIT };
    let (text, png) = if meta.bytes <= limit {
        // A fixed slice bounds writes even when the response disagrees with metadata.
        let mut bytes = vec![0; meta.bytes as usize];
        let (size, hash) = client
            .copy(&meta.id, &mut bytes.as_mut_slice())
            .await
            .ok()?;
        if size != meta.bytes || hash != meta.sha256 {
            return None;
        }
        if image {
            (
                None,
                tokio::task::spawn_blocking(move || file_png(&bytes))
                    .await
                    .ok()
                    .flatten(),
            )
        } else {
            (
                String::from_utf8(bytes).ok().filter(|s| !s.contains('\0')),
                None,
            )
        }
    } else {
        (None, None)
    };
    Some(Answer::File {
        id: meta.id.to_string(),
        name: meta.name,
        bytes: meta.bytes,
        text,
        png,
        can_open: extension(&meta.mime).is_some(),
    })
}

async fn metadata(client: &Client, id: &str) -> Option<FileMeta> {
    let id = FileId::try_from(id.to_owned()).ok()?;
    super::metadata(client, &id).await.ok()
}

pub(crate) async fn read(request: &Request) -> Option<Answer> {
    crate::client::local_person_home("Files panel").ok()?;
    let client = Client::from_env().await.ok()?;
    match request {
        Request::Music(q) => music::read(&client, q).await,
        Request::List { after } => {
            let cursor = after.clone().map(FileId::try_from).transpose().ok()?;
            let batch = page(&client, "", cursor.as_ref()).await.ok()?;
            Some(Answer::List {
                rows: batch
                    .files
                    .into_iter()
                    .filter(|r| r.trash.is_none())
                    .map(|r| (r.id.to_string(), r.name))
                    .collect(),
                next: batch.next_cursor.map(String::from),
            })
        }
        Request::Read { id, action } => {
            let meta = metadata(&client, id).await?;
            match action {
                Action::Preview => preview(&client, meta).await,
                Action::Open | Action::Save => copy(&client, &meta, *action == Action::Open).await,
            }
        }
    }
}

#[test]
fn only_passive_file_types_get_a_viewer_extension() {
    assert_eq!(extension("application/pdf"), Some(".pdf"));
    assert_eq!(extension("image/png"), Some(".png"));
    for mime in [
        "text/html",
        "image/svg+xml",
        "text/javascript",
        "application/octet-stream",
    ] {
        assert!(extension(mime).is_none());
    }
}
