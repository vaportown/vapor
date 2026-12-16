// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read the saved project and its rendered audio through the local Files
//! service. Only the person can request a copy or open the system player.

use super::{Answer, Client, FileMeta, metadata, viewer};
use serde::Deserialize;
use std::io::{Read, Seek, Write};
use vapor_tui::app::panel::music::{Action, Request, Track};

const PROJECT_LIMIT: u64 = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    version: u8,
    score: String,
    credits: Vec<Credit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credit {
    section: u8,
    part: String,
    source: String,
    model: String,
    start: Option<u32>,
    end: Option<u32>,
    lane: Option<String>,
}

fn acceptable(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c|!c.is_control()&&!matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{206f}'))
}

// Vapor Music checks the musical interpretation before rendering a take.
// The panel accepts only its compact v19 project format and displays text.
fn project(bytes: &[u8]) -> Option<(String, String)> {
    if bytes.len() > PROJECT_LIMIT as usize {
        return None;
    }
    let Project {
        version,
        score,
        credits,
    } = serde_json::from_slice(bytes).ok()?;
    if version != 1
        || !(score.starts_with("v19.") || score.starts_with("v19/"))
        || score.encode_utf16().count() > 65536
        || !acceptable(&score)
        || score.contains(['%', '?', '#'])
        || score.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (head, body) = score.split_once('/')?;
    if !body.split('/').any(|piece| {
        piece.split_once('=').is_some_and(|(name, parts)| {
            name.starts_with(|c: char| c.is_ascii_uppercase()) && !parts.is_empty()
        })
    }) {
        return None;
    }
    let title = head
        .strip_prefix("v19.")
        .filter(|s| !s.is_empty())
        .unwrap_or("Saved take")
        .replace(['-', '_'], " ");
    let mut models = std::collections::BTreeSet::new();
    for c in &credits {
        if c.source != "self-reported"
            || c.section >= 128
            || !acceptable(&c.part)
            || !c.part.bytes().all(|b| b.is_ascii_alphanumeric())
            || c.model.len() > 96
            || !c.model.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !c
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._ /:+@-".contains(&b))
            || !matches!((c.start, c.end), (None, None) | (Some(_), Some(_)))
            || c.start.zip(c.end).is_some_and(|(a, b)| a >= b)
            || c.lane
                .as_deref()
                .is_some_and(|lane| c.start.is_none() || !acceptable(lane))
        {
            return None;
        }
        models.insert(c.model.as_str());
    }
    let credits = if models.is_empty() {
        "No clip credits".to_string()
    } else {
        format!(
            "{} · self-reported",
            models.into_iter().collect::<Vec<_>>().join(", ")
        )
    };
    Some((title, credits))
}

fn project_mime(mime: &str, name: &str) -> bool {
    mime == "application/vnd.vapor.music+json"
        || (mime == "application/octet-stream" && name.to_ascii_lowercase().ends_with(".vmusic"))
}

// The paired render uses Vapor Music's 16-bit stereo PCM WAV encoder.
fn wav(h: &[u8; 44], size: u64) -> bool {
    let word = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let rate = word(24);
    &h[..4] == b"RIFF"
        && u64::from(word(4)) + 8 == size
        && &h[8..16] == b"WAVEfmt "
        && word(16) == 16
        && h[20..24] == [1, 0, 2, 0]
        && (8000..=192000).contains(&rate)
        && word(28) == 4 * rate
        && h[32..36] == [4, 0, 16, 0]
        && &h[36..40] == b"data"
        && u64::from(word(40)) + 44 == size
        && word(40) > 0
        && word(40).is_multiple_of(4)
}

async fn export_audio(client: &Client, meta: &FileMeta) -> Option<tempfile::NamedTempFile> {
    let mut dst = tempfile::Builder::new()
        .prefix("vapor-")
        .suffix(".wav")
        .tempfile_in(".")
        .ok()?;
    let (size, hash) = client.copy(&meta.id, &mut dst).await.ok()?;
    if size != meta.bytes || hash != meta.sha256 {
        return None;
    }
    let mut header = [0; 44];
    dst.rewind().ok()?;
    dst.read_exact(&mut header).ok()?;
    wav(&header, size).then_some(dst)
}

pub(super) async fn read(client: &Client, req: &Request) -> Option<Answer> {
    if req.project == req.audio {
        return None;
    }
    let meta = metadata(client, &req.project).await?;
    if meta.bytes > PROJECT_LIMIT || !project_mime(&meta.mime, &meta.name) {
        return None;
    }
    let mut bytes = vec![0; meta.bytes as usize];
    let (size, hash) = client
        .copy(&meta.id, &mut bytes.as_mut_slice())
        .await
        .ok()?;
    if size != meta.bytes || hash != meta.sha256 {
        return None;
    }
    let (title, credits) = project(&bytes)?;
    let audio = metadata(client, &req.audio)
        .await
        .filter(|m| m.mime == "audio/wav" && m.bytes > 44);
    let mut track = Track {
        request: req.clone(),
        title,
        credits,
        audio_bytes: audio.as_ref().map(|m| m.bytes),
        notice: None,
    };
    let copy = match req.action {
        Action::Preview => return Some(Answer::Music(track)),
        Action::ExportProject => {
            let mut dst = tempfile::Builder::new()
                .prefix("vapor-")
                .suffix(".vmusic")
                .tempfile_in(".")
                .ok()?;
            dst.write_all(&bytes).ok()?;
            dst
        }
        Action::ExportAudio | Action::Play => {
            let copy = match audio.as_ref() {
                Some(meta) => export_audio(client, meta).await,
                None => None,
            };
            let Some(copy) = copy else {
                track.audio_bytes = None;
                track.notice = Some("Could not verify or copy this WAV".into());
                return Some(Answer::Music(track));
            };
            copy
        }
    };
    let (file, path) = copy.keep().ok()?;
    drop(file);
    let action = if req.action == Action::Play && viewer(&path) {
        "Opened"
    } else {
        "Saved"
    };
    track.notice = Some(format!("{action} ./{}", path.file_name()?.to_str()?));
    Some(Answer::Music(track))
}

#[test]
fn old_projects_require_the_extension_and_the_same_project_shape() {
    assert_eq!(
        super::super::file_type(std::path::Path::new("Take.vmusic")).1,
        "application/vnd.vapor.music+json"
    );
    assert!(project_mime("application/vnd.vapor.music+json", "saved"));
    assert!(project_mime("application/octet-stream", "Take.vmusic"));
    assert!(!project_mime("application/octet-stream", "Take.vmusic.txt"));
    assert!(!project_mime("text/html", "Take.vmusic"));
    let mut p = serde_json::json!({"version":1,"score":"v19.Night-Bus/tempo=92/bass:sub/A=bass:1--1-.5-/form=A","credits":[{"section":0,"part":"bass","source":"self-reported","model":"Music model"}]});
    let read = |p: &serde_json::Value| project(&serde_json::to_vec(p).unwrap());
    assert_eq!(
        read(&p),
        Some(("Night Bus".into(), "Music model · self-reported".into()))
    );
    p["credits"][0]["source"] = "unknown".into();
    assert!(read(&p).is_none());
    p["credits"] = serde_json::json!([]);
    for score in [
        "https://example.org",
        "v19.",
        "v19.Name/tempo=120",
        "v19.X/A=\u{1b}[2J",
        "v19.X/A=x?url",
    ] {
        p["score"] = score.into();
        assert!(read(&p).is_none())
    }
}

#[test]
fn a_wave_header_must_match_the_verified_file_size_and_render_format() {
    let mut h = [0; 44];
    h[..4].copy_from_slice(b"RIFF");
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[36..40].copy_from_slice(b"data");
    for (i, n) in [
        (4, 40u32),
        (16, 16),
        (20, 0x20001),
        (24, 48000),
        (28, 192000),
        (32, 0x100004),
        (40, 4),
    ] {
        h[i..i + 4].copy_from_slice(&n.to_le_bytes())
    }
    assert!(wav(&h, 48));
    assert!(!wav(&h, 52));
    h[22] = 1;
    assert!(!wav(&h, 48));
}
