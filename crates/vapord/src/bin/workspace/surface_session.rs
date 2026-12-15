// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private pipe protocol for the packaged CLI. Bearers never enter argv or the environment.
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use vapor_app_core::network_session::session_views::SessionsViewReader;
use vapor_app_core::{SurfaceSession, surface_request};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    endpoint: String,
    relay: bool,
    bearer: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewTarget {
    endpoint: String,
    reader: vapor_proto::session_views::SessionViewProfile,
    mount: String,
}

#[tokio::main(flavor = "current_thread")]
pub async fn sessions_view() -> Result<(), String> {
    let mut input = BufReader::new(tokio::io::stdin());
    let mut config = vapor_os::secrets::Zeroizing::new(Vec::new());
    (&mut input)
        .take(8193)
        .read_until(b'\n', &mut config)
        .await
        .map_err(|_| "cannot read Sessions profile")?;
    if config.len() > 8192 || config.last() != Some(&b'\n') {
        return Err("invalid Sessions profile".into());
    }
    let target: ViewTarget =
        serde_json::from_slice(&config).map_err(|_| "invalid Sessions profile")?;
    drop(config);
    let profile = serde_json::to_vec(&target.reader).map_err(|_| "invalid Sessions profile")?;
    let reader = SessionsViewReader::open(target.endpoint, profile, target.mount)
        .map_err(|_| "invalid Sessions profile")?;
    let mut output = tokio::io::stdout();
    let mut command = Vec::new();
    let mut generation = 0u64;
    loop {
        let mut bounded = (&mut input).take(80 - command.len() as u64);
        tokio::select! {
            read = bounded.read_until(b'\n', &mut command) => {
                let count = read.map_err(|_| "cannot read Sessions controls")?;
                if count == 0 || command == b"stop\n" {break}
                if command.last() != Some(&b'\n') {return Err("invalid Sessions control".into())}
                let line = std::str::from_utf8(&command).map_err(|_| "invalid Sessions control")?.trim_end();
                let accepted = if let Some(offset) = line.strip_prefix("page ") {
                    reader.page(offset.parse::<u16>().map_err(|_| "invalid Sessions offset")?)
                } else if let Some((id, revision)) = line.strip_prefix("locate ").and_then(|v| v.split_once(' ')) {
                    reader.locate(id.into(), revision.into())
                } else {
                    return Err("invalid Sessions control".into());
                };
                if !accepted {
                    break;
                }
                generation = generation.checked_add(1).ok_or("Sessions reader expired")?;
                command.clear();
            }
            frame = reader.next_message() => {
                let Some(frame) = frame else {break};
                output.write_all(format!("{generation}\t").as_bytes()).await.map_err(|_| "Sessions output disconnected")?;
                output.write_all(frame.as_bytes()).await.map_err(|_| "Sessions output disconnected")?;
                output.write_all(b"\n").await.map_err(|_| "Sessions output disconnected")?;
                output.flush().await.map_err(|_| "Sessions output disconnected")?;
            }
        }
    }
    reader.stop();
    Ok(())
}

/// Maps a surface request error to a private pipe status below 100, distinct
/// from every HTTP reply: 0 = unavailable, 1 = invalid request or target,
/// 2 = connection denied (for example by an OS sandbox).
fn surface_error_pipe_status(error: &vapor_app_core::bindings::SurfaceError) -> u16 {
    match error {
        vapor_app_core::bindings::SurfaceError::Unavailable { .. } => 0,
        vapor_app_core::bindings::SurfaceError::Invalid { message }
            if message.contains("connection denied") =>
        {
            2
        }
        vapor_app_core::bindings::SurfaceError::Invalid { .. } => 1,
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn run(resource: Option<&str>) -> Result<(), String> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut config = Vec::new();
    (&mut stdin)
        .take(32 * 1024 + 1)
        .read_until(b'\n', &mut config)
        .await
        .map_err(|e| e.to_string())?;
    if config.len() > 32 * 1024 || config.last() != Some(&b'\n') {
        return Err("invalid surface target".into());
    }
    let Target {
        endpoint,
        relay,
        bearer,
    } = serde_json::from_slice(&config).map_err(|_| "invalid surface target")?;
    drop(config);
    let mut out = tokio::io::stdout();
    if let Some(resource) = resource {
        let path = match resource {
            "tasks" => "/v1/tasks",
            "snapshot" => "/v1/snapshot",
            _ => return Err("unsupported surface resource".into()),
        };
        let response = match surface_request(
            endpoint,
            relay,
            bearer,
            "GET".into(),
            path.into(),
            Vec::new(),
            8 * 1024 * 1024,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                return out
                    .write_u16(surface_error_pipe_status(&error))
                    .await
                    .map_err(|e| e.to_string());
            }
        };
        out.write_u16(response.status)
            .await
            .map_err(|e| e.to_string())?;
        return out
            .write_all(&response.body)
            .await
            .map_err(|e| e.to_string());
    }
    let session = SurfaceSession::open(endpoint, relay, bearer).map_err(|e| e.to_string())?;
    let mut command = Vec::new();
    let result = loop {
        if command.len() >= 32 {
            break Err("invalid surface control".into());
        }
        let mut bounded = (&mut stdin).take(32 - command.len() as u64);
        tokio::select! {
            read = bounded.read_until(b'\n', &mut command) => {
                match (read, command.as_slice()) {
                    (Ok(0), _) | (Ok(_), b"stop\n") => break Ok(()),
                    (Ok(_), bytes) => {
                        let request = bytes.strip_prefix(b"refresh ").and_then(|s| s.strip_suffix(b"\n"))
                            .and_then(|s| std::str::from_utf8(s).ok()).and_then(|s| s.parse::<u64>().ok())
                            .ok_or("invalid surface control")?;
                        let generation = session.refresh();
                        let ack = format!("{{\"kind\":\"refresh_ack\",\"request\":{request},\"refresh_generation\":{generation}}}\n");
                        out.write_all(ack.as_bytes()).await.map_err(|e| e.to_string())?;
                        out.flush().await.map_err(|e| e.to_string())?;
                    },
                    _ => break Err("invalid surface control".into()),
                }
                command.clear();
            }
            frame = session.next_message() => {
                let Some(frame) = frame else { break Ok(()); };
                if out.write_all(frame.as_bytes()).await.is_err()
                    || out.write_all(b"\n").await.is_err()
                    || out.flush().await.is_err()
                {
                    break Err("surface output disconnected".into());
                }
            }
        }
    };
    session.stop();
    result
}

#[tokio::main(flavor = "current_thread")]
pub async fn fuel_view() -> Result<(), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        endpoint: String,
        reader: vapor_proto::fuel_views::FuelViewProfile,
    }
    let mut config = vapor_os::secrets::Zeroizing::new(Vec::new());
    BufReader::new(tokio::io::stdin())
        .take(8193)
        .read_until(b'\n', &mut config)
        .await
        .map_err(|_| "Invalid Fuel profile")?;
    if config.len() > 8192 || config.last() != Some(&b'\n') {
        return Err("Invalid Fuel profile".into());
    }
    let cfg: Config = serde_json::from_slice(&config).map_err(|_| "Invalid Fuel profile")?;
    let bytes = serde_json::to_vec(&cfg.reader).map_err(|_| "Invalid Fuel profile")?;
    let result =
        vapor_app_core::network_session::fuel_views::read_reviewed_fuel(cfg.endpoint, bytes)
            .await
            .map_err(|_| "Fuel view unavailable")?;
    let mut output = tokio::io::stdout();
    output
        .write_all(&result)
        .await
        .map_err(|_| "Fuel view closed")?;
    output
        .write_all(b"\n")
        .await
        .map_err(|_| "Fuel view closed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::surface_error_pipe_status;
    use vapor_app_core::bindings::SurfaceError;

    #[test]
    fn surface_error_pipe_status_distinguishes_denied_from_invalid() {
        assert_eq!(
            surface_error_pipe_status(&SurfaceError::Unavailable {
                message: "could not connect to configured host".into(),
            }),
            0
        );
        assert_eq!(
            surface_error_pipe_status(&SurfaceError::Invalid {
                message: "invalid API path".into(),
            }),
            1
        );
        assert_eq!(
            surface_error_pipe_status(&SurfaceError::Invalid {
                message: "configured host connection denied".into(),
            }),
            2
        );
        assert_eq!(
            surface_error_pipe_status(&SurfaceError::Invalid {
                message: "local daemon connection denied".into(),
            }),
            2
        );
    }
}
