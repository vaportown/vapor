// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::DEFAULT_DAEMON_URL;
use crate::sessions_view::{
    ProfileFile, person_view_bytes, protected_bytes, read_profile, read_protected,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{Read, Write},
    path::Path,
};
use tokio::io::AsyncReadExt;
use vapor_proto::{
    fuel_views::*,
    session_views::{SessionViewApplied, SessionViewTarget, opaque_id},
};

const HELP: &str = "Review and read a host Fuel chart.

  vapor fuel view prepare SESSIONS_PROFILE --stdin
  vapor fuel view admit SESSIONS_PROFILE FUEL_PROFILE --stdin
  vapor fuel view prepare-paired SESSIONS_PROFILE DEVICE_ID --stdin
  vapor fuel view admit-paired SESSIONS_PROFILE DEVICE_ID LOCATOR --stdin
  vapor fuel view read FUEL_PROFILE
  vapor fuel view revoke FUEL_PROFILE_OR_LOCATOR

Prepare takes JSON with rows (reviewed Sessions id and revision) and window (start_secs,
bucket_secs and buckets). Review the measured and unpriced pass counts. Pass the grant_id
and receipt to admit. The new profile permits display of that one live, fixed UTC window.
For a paired phone, review its device ID with the chart. Admit saves a public locator.
Read returns the exact chart as JSON. Revoking withdraws the permission.";

fn input<T: DeserializeOwned>() -> Result<T, String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(32769)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read Fuel request")?;
    if bytes.len() > 32768 {
        return Err("Fuel request too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid Fuel request".into())
}

async fn person<T: Serialize, R: DeserializeOwned>(op: &str, body: &T) -> Result<R, String> {
    let bytes = serde_json::to_vec(body).map_err(|_| "Invalid Fuel request")?;
    let reply = exchange(op, &bytes).await?;
    serde_json::from_slice(&reply).map_err(|_| "Invalid host response".into())
}

async fn exchange(op: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    person_view_bytes(&format!("/v2/fuel-views/{op}"), bytes)
        .await
        .map_err(|_| "Fuel review unavailable".into())
}

fn default_host(endpoint: &str) -> Result<(), String> {
    if endpoint != DEFAULT_DAEMON_URL {
        return Err("Manage the Fuel view on its issuing host".into());
    }
    Ok(())
}

async fn prepare(path: &Path, device: Option<&str>) -> Result<(), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Selection {
        rows: Vec<SessionViewTarget>,
        window: FuelWindow,
    }
    let profile = read_profile(path)?;
    default_host(&profile.endpoint)?;
    let selection: Selection = input()?;
    let request = ReviewFuelWindow {
        host_id: profile.reader.host_id,
        sessions_grant_id: profile.reader.grant_id,
        rows: selection.rows,
        window: selection.window,
    };
    if !request.valid() {
        return Err("Invalid Fuel selection".into());
    }
    let result: PreparedFuelWindow = if let Some(device) = device {
        let input = FuelRecipient {
            device_id: device.to_owned(),
            review: &request,
        };
        let output: FuelRecipient<PreparedFuelWindow> = person("prepare-paired", &input).await?;
        if output.device_id != device {
            return Err("Wrong Fuel recipient".into());
        }
        output.review
    } else {
        person("prepare", &request).await?
    };
    if result.series.window != request.window
        || !result.series.valid()
        || !opaque_id(&result.receipt, "p-")
        || !opaque_id(&result.grant_id, "f-")
    {
        return Err("Invalid Fuel review".into());
    }
    let preview = if let Some(device) = device {
        serde_json::to_string(&FuelRecipient {
            device_id: device.to_owned(),
            review: result,
        })
    } else {
        serde_json::to_string(&result)
    };
    println!("{}", preview.map_err(|_| "Invalid Fuel review")?);
    Ok(())
}

async fn admit(source: &Path, destination: &Path, device: Option<&str>) -> Result<(), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Receipt {
        grant_id: String,
        receipt: String,
    }
    let profile = read_profile(source)?;
    default_host(&profile.endpoint)?;
    let receipt: Receipt = input()?;
    if !opaque_id(&receipt.grant_id, "f-") || !opaque_id(&receipt.receipt, "p-") {
        return Err("Invalid review receipt".into());
    }
    let directory = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if destination.symlink_metadata().is_ok() {
        return Err("Choose an unused Fuel profile path".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .map_err(|_| "Could not create a private Fuel profile")?;
    if !vapor_os::private_file::owned_private_regular(file.as_file()).unwrap_or(false) {
        return Err("Cannot protect this Fuel profile".into());
    }
    let request = AdmitFuelWindow {
        host_id: profile.reader.host_id,
        sessions_grant_id: profile.reader.grant_id,
        grant_id: receipt.grant_id,
        receipt: receipt.receipt,
    };
    let data = if let Some(device) = device {
        let input = FuelRecipient {
            device_id: device.to_owned(),
            review: &request,
        };
        let locator: PairedFuelLocator = person("admit-paired", &input).await?;
        if !locator.valid()
            || locator.host_id != request.host_id
            || locator.grant_id != request.grant_id
        {
            return Err("Invalid host locator".into());
        }
        serde_json::to_vec(&locator)
    } else {
        let reader: FuelViewProfile = person("admit", &request).await?;
        if !reader.valid()
            || reader.host_id != request.host_id
            || reader.grant_id != request.grant_id
        {
            return Err("Invalid host profile".into());
        }
        serde_json::to_vec(&ProfileFile {
            endpoint: profile.endpoint,
            reader,
        })
    };
    let persist = || -> std::io::Result<()> {
        file.write_all(&data?)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist_noclobber(destination)?;
        std::fs::File::open(directory)?.sync_all()
    };
    if persist().is_err() {
        let _: Result<SessionViewApplied, _> = person(
            "revoke",
            &RevokeFuelWindow {
                host_id: request.host_id,
                grant_id: request.grant_id,
            },
        )
        .await;
        return Err("Could not save the Fuel profile".into());
    }
    println!("{}", request.grant_id);
    Ok(())
}

async fn open(profile: ProfileFile<FuelViewProfile>) -> Result<(), String> {
    // Captured command output in a wrapped session is model-visible. That path
    // needs the separately reviewed recipient operation.
    crate::client::require_person_context("Fuel display output")?;
    let config = serde_json::to_vec(&profile).map_err(|_| "Invalid Fuel profile")?;
    let mut child = crate::surface_session::launch_with_config("--fuel-view", None, config)
        .await
        .map_err(|_| "Could not open the Fuel reader")?;
    drop(child.stdin.take());
    let mut bytes = Vec::new();
    let wait = async {
        let out = child.stdout.take().ok_or("Missing Fuel reader")?;
        out.take(16 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "Fuel reader closed")?;
        if bytes.len() > 16 * 1024 || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err("Fuel view unavailable");
        }
        let result: FuelSeries =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid Fuel series")?;
        if !result.valid() {
            return Err("Invalid Fuel series");
        }
        println!("{}", serde_json::to_string(&result).unwrap());
        Ok(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(18), wait)
        .await
        .map_err(|_| "Fuel view timed out")?
        .map_err(str::to_owned)
}

pub(super) async fn run(args: &[String]) -> Result<i32, String> {
    match args {
        [] => println!("{HELP}"),
        [flag] if flag == "--help" || flag == "-h" => println!("{HELP}"),
        [op, source, flag] if op == "prepare" && flag == "--stdin" => {
            prepare(Path::new(source), None).await?
        }
        [op, source, dest, flag] if op == "admit" && flag == "--stdin" => {
            admit(Path::new(source), Path::new(dest), None).await?
        }
        [op, source, device, flag] if op == "prepare-paired" && flag == "--stdin" => {
            prepare(Path::new(source), Some(device)).await?
        }
        [op, source, device, dest, flag] if op == "admit-paired" && flag == "--stdin" => {
            admit(Path::new(source), Path::new(dest), Some(device)).await?
        }
        [op, path] if op == "read" => {
            let p: ProfileFile<FuelViewProfile> = read_protected(Path::new(path))?;
            if !p.reader.valid() {
                return Err("Invalid Fuel profile".into());
            }
            open(p).await?;
        }
        [op, path] if op == "revoke" => {
            let bytes = protected_bytes(Path::new(path))?;
            let request =
                if let Ok(p) = serde_json::from_slice::<ProfileFile<FuelViewProfile>>(&bytes) {
                    if !p.reader.valid() {
                        return Err("Invalid Fuel view".into());
                    }
                    default_host(&p.endpoint)?;
                    RevokeFuelWindow {
                        host_id: p.reader.host_id,
                        grant_id: p.reader.grant_id,
                    }
                } else {
                    let p: PairedFuelLocator =
                        serde_json::from_slice(&bytes).map_err(|_| "Invalid view profile")?;
                    if !p.valid() {
                        return Err("Invalid Fuel view".into());
                    }
                    RevokeFuelWindow {
                        host_id: p.host_id,
                        grant_id: p.grant_id,
                    }
                };
            let result: SessionViewApplied = person("revoke", &request).await?;
            println!("{}", serde_json::to_string(&result).unwrap());
        }
        _ => return Err(HELP.into()),
    }
    Ok(0)
}
