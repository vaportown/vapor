// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor no longer measures the host. These types stay until the session core
//! stops naming them.
use serde::Serialize;

#[derive(Clone, Default, Debug, Serialize)]
pub struct HostHealth {
    pub cpu_busy_basis_points: Option<u16>,
    pub memory_free_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub vapor_data_filesystem: Option<DataFilesystem>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DataFilesystem {
    pub space: DiskSpace,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiskSpace {
    pub available_bytes: u64,
}

/// Always `None`: nothing is measured.
pub fn sample() -> Option<HostHealth> {
    None
}
