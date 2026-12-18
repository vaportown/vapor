// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the local Files transport, the player's actual handoff path
//! and private output files. Nothing launches a system application.
use super::*;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(6);
const SCORE: &str = "v19.Spring/tempo=96/keys:epiano/A=chords:Am;keys:1-3-5-3-";

struct Stored {
    meta: FileMeta,
    bytes: Vec<u8>,
}

impl Stored {
    fn new(name: &str, mime: &str, bytes: Vec<u8>) -> Self {
        let hash = Sha256::digest(&bytes);
        let meta = serde_json::from_value(serde_json::json!({
            "id": vapor_files::FileId::from_digest(&[7; 32], &hash.into()),
            "kind": "other", "way": "imported", "placement": "all",
            "mime":mime, "bytes":bytes.len(), "sha256":format!("{hash:x}"),
            "blocks":[], "block_size":4096, "name":name, "made_by":"fixture",
            "origin":"local", "made_at":1
        }))
        .unwrap();
        Self { meta, bytes }
    }
}

struct Take {
    song: Stored,
    audio: Stored,
}

impl Take {
    fn first() -> Self {
        let song = serde_json::json!({"version":1, "score":SCORE, "credits":[
            {"section":0, "part":"keys", "model":"Private Composer", "source":"self-reported"}
        ]});
        let mut wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
        wav.extend(44100_u32.to_le_bytes());
        wav.extend(176400_u32.to_le_bytes());
        wav.extend(b"\x04\0\x10\0data\x04\0\0\0\x01\x02\x03\x04");
        assert_eq!(wav.len(), 48);
        Self {
            song: Stored::new(
                "Spring.vmusic",
                "application/vnd.vapor.music+json",
                song.to_string().into_bytes(),
            ),
            audio: Stored::new("Spring.wav", "audio/wav", wav),
        }
    }

    fn request(&self, action: Action) -> Request {
        Request {
            project: self.song.meta.id.to_string(),
            project_hash: Some(self.song.meta.sha256.clone()),
            audio: self.audio.meta.id.to_string(),
            action,
        }
    }

    async fn serve(&self, listener: &TcpListener) {
        loop {
            let (stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
            let mut input = BufReader::new(stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(headers.len() < 4096);
                assert!(input.read_line(&mut headers).await.unwrap() > 0);
            }
            assert!(
                headers
                    .to_lowercase()
                    .contains("authorization: bearer fixture\r\n")
            );
            let path = headers
                .strip_prefix("GET /v2/files/")
                .unwrap()
                .split(' ')
                .next()
                .unwrap();
            let id = path.strip_suffix("/meta").unwrap_or(path);
            let stored = [&self.song, &self.audio]
                .into_iter()
                .find(|s| s.meta.id.as_str() == id)
                .unwrap();
            let bytes = if id == path {
                stored.bytes.clone()
            } else {
                serde_json::to_vec(&stored.meta).unwrap()
            };
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
            .into_bytes();
            response.extend(bytes);
            input.get_mut().write_all(&response).await.unwrap();
        }
    }

    async fn read(&self, req: Request, dir: &Path) -> Option<Track> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let client = Client::fixture(listener.local_addr().unwrap());
        let mut opened = false;
        let result = timeout(WAIT, async {
            tokio::select! {
                _ = self.serve(&listener) => unreachable!(),
                track = read_in(&client, &req, dir, |path| {
                    assert_eq!(req.action,Action::Play);
                    assert_eq!(fs::read(path).unwrap(),self.audio.bytes);
                    opened=true;
                    true
                }) => track,
            }
        })
        .await
        .expect("private Files replay timed out");
        let Some(Answer::Music(track)) = result else {
            return None;
        };
        assert_eq!(
            opened,
            track
                .notice
                .as_ref()
                .is_some_and(|n| n.starts_with("Opened "))
        );
        assert_eq!(track.request, req);
        Some(track)
    }
}

// spec[verify app.music.project]
#[tokio::test]
async fn the_selected_score_and_verified_wav_survive_a_failed_export() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = Take::first();
    let preview = first
        .read(first.request(Action::Preview), root)
        .await
        .unwrap();
    assert_eq!(preview.credits, "Private Composer · self-reported");
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let blocked = root.join("existing");
    fs::write(&blocked, b"keep").unwrap();
    for (action, expected) in [
        (Action::ExportProject, first.song.bytes.clone()),
        (
            Action::ExportLink,
            format!("https://vapor.town/music/{SCORE}").into_bytes(),
        ),
        (Action::ExportAudio, first.audio.bytes.clone()),
        (Action::Play, first.audio.bytes.clone()),
    ] {
        let failure = first.read(first.request(action), &blocked).await.unwrap();
        assert_eq!(failure.title, preview.title);
        assert!(failure.notice.unwrap().starts_with("Could not"));
        let track = first.read(first.request(action), root).await.unwrap();
        let receipt = track.notice.unwrap();
        assert_eq!(receipt.starts_with("Opened "), action == Action::Play);
        let path = root.join(receipt.split_once("./").unwrap().1);
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert_ne!(
            vapor_os::private_file::is_private(&fs::metadata(path).unwrap()),
            Some(false)
        );
    }
    assert_eq!(fs::read(&blocked).unwrap(), b"keep");
    assert_eq!(fs::read_dir(root).unwrap().count(), 5);
}

// spec[verify app.music.project]
#[tokio::test]
async fn withdrawn_or_mismatched_sources_cannot_open_or_export_a_different_take() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = Take::first();
    let mut req = first.request(Action::ExportLink);
    req.project_hash = Some("0".repeat(64));
    assert!(first.read(req, dir.path()).await.is_none());
    first.audio.bytes[44] ^= 1;
    let unavailable = first
        .read(first.request(Action::Play), dir.path())
        .await
        .unwrap();
    assert_eq!(unavailable.audio_bytes, None);
    assert!(unavailable.notice.unwrap().starts_with("Could not verify"));
    first.song.bytes[9] ^= 1;
    assert!(
        first
            .read(first.request(Action::ExportProject), dir.path())
            .await
            .is_none()
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

// spec[verify app.music.project]
#[test]
fn encoded_path_length_selects_the_same_player_as_the_music_command() {
    let score = "v19.Café/keys:epiano/A=chords:F;keys:1-3-";
    let player = player_address(score).unwrap();
    assert_eq!(
        player,
        "https://vapor.town/music/v19.Caf%C3%A9/keys:epiano/A=chords:F;keys:1-3-"
    );
    let edge = format!(
        "{score}{}",
        "-".repeat(6144 - player.strip_prefix("https://vapor.town").unwrap().len())
    );
    let short = player_address(&edge).unwrap();
    assert_eq!(
        short.strip_prefix("https://vapor.town").unwrap().len(),
        6144
    );
    let long = player_address(&format!("{edge}海")).unwrap();
    assert_eq!(
        long,
        short.replace("/music/", "/music/play/#/") + "%E6%B5%B7"
    );
    for invalid in [
        "v19/A=chords:F#",
        "v19/A=x\u{feff}x",
        "v19/A=1/../x",
        "v19/A=1/./x",
        "v19/A=1/%2e%2e/x",
        r"v19/A=1\..\x",
    ] {
        assert!(player_address(invalid).is_none());
    }
}
