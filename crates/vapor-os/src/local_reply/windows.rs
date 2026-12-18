// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The existing session-link ciphertext travels in one local named pipe.
//! A receiver acknowledges the bounded frame before the server disconnects
//! so an early disconnect cannot discard unread bytes or block a later client.

use super::owner_pid;
use crate::peer::{descends_from, process_birth};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep, timeout};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};

const MAX_PACKET: usize = 256;
const ACK: u8 = 1;

fn pipe_name(path: &Path) -> io::Result<(String, u32)> {
    let name = path.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let owner = owner_pid(name).ok_or(io::ErrorKind::InvalidData)?;
    Ok((format!(r"\\.\pipe\vapor-session-{name}"), owner))
}

fn disconnected(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
    };
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
    )
}

fn reset(server: &NamedPipeServer) -> io::Result<()> {
    match server.disconnect() {
        Err(error) if disconnected(&error) => Ok(()),
        result => result,
    }
}

pub(super) struct Pipe(Mutex<NamedPipeServer>);

impl Pipe {
    pub(super) fn bind(path: &Path) -> io::Result<Self> {
        let (name, owner) = pipe_name(path)?;
        if owner != std::process::id() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let pipe = crate::private_file::windows::security::reply_pipe(&name)?;
        Ok(Self(Mutex::new(pipe)))
    }

    pub(super) async fn reply(
        &self,
        child: u32,
        birth: &str,
        make: impl FnOnce() -> Option<Vec<u8>>,
    ) -> io::Result<()> {
        let mut server = self.0.lock().await;
        // The PTY owns the listening future. Cancelling the PTY drops the pipe.
        let connect = server.connect();
        #[cfg(test)]
        let connected = timeout(Duration::from_secs(5), connect)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?;
        #[cfg(not(test))]
        let connected = connect.await;
        // The client may open and close the already-created pipe before
        // ConnectNamedPipe runs. Re-arm only for specific peer failures.
        if let Err(error) = connected {
            return if disconnected(&error) {
                reset(&server)
            } else {
                Err(error)
            };
        }
        let mut client = 0;
        // SAFETY: The connected server is held until disconnect. The PID is
        // read only on success and is never supplied by the client.
        let verified = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut client) }
            != 0
            && descends_from(client, &[child]) == Some(true)
            && process_birth(child).as_deref() == Some(birth);
        let packet = verified
            .then(make)
            .flatten()
            .filter(|p| p.len() <= MAX_PACKET)
            .unwrap_or_default();
        let _ = timeout(Duration::from_millis(200), send(&mut server, &packet)).await;
        reset(&server)
    }
}

async fn send(server: &mut NamedPipeServer, packet: &[u8]) -> io::Result<()> {
    server.write_u16(packet.len() as u16).await?;
    server.write_all(packet).await?;
    server.flush().await?;
    if server.read_u8().await? != ACK {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

async fn read_frame(mut client: NamedPipeClient, limit: u64) -> io::Result<Vec<u8>> {
    let len = usize::from(client.read_u16().await?);
    if len > MAX_PACKET || len as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut frame = vec![0; len];
    client.read_exact(&mut frame).await?;
    client.write_u8(ACK).await?;
    client.flush().await?;
    // A second frame or a trailing byte invalidates the entire reply. The server
    // disconnects after the acknowledgement, which a client reads as an unconnected pipe.
    match client.read(&mut [0]).await {
        Ok(0) => Ok(frame),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe || disconnected(&e) => Ok(frame),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

pub(super) async fn receive(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let (name, owner) = pipe_name(path)?;
    // The one instance serves one client at a time and does not listen between
    // replies. Wait briefly for the server to accept again.
    let deadline = Instant::now() + Duration::from_millis(400);
    let client = loop {
        let opened = ClientOptions::new()
            .security_qos_flags(SECURITY_ANONYMOUS)
            .open(&name);
        match opened {
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                sleep(Duration::from_millis(10)).await;
            }
            result => break result?,
        }
    };
    let mut pid = 0;
    // SAFETY: The live client handle is retained through this PID query.
    // A connected but mismatched or broken pipe must never trigger fallback.
    if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } == 0
        || pid != owner
        || process_birth(pid).is_none()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    timeout(Duration::from_millis(400), read_frame(client, limit))
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests;
