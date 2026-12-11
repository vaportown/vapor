// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure UniFFI entry points for the same request and response checks as the installed CLI.
use super::{SurfaceError, invalid};
use vapor_store::fuel_field::wire;

#[derive(Clone, Copy, uniffi::Enum)]
pub enum FuelFieldOperation {
    Prepare,
    Save,
    Status,
    Search,
    Forget,
}

impl From<FuelFieldOperation> for wire::Operation {
    fn from(value: FuelFieldOperation) -> Self {
        match value {
            FuelFieldOperation::Prepare => Self::Prepare,
            FuelFieldOperation::Save => Self::Save,
            FuelFieldOperation::Status => Self::Status,
            FuelFieldOperation::Search => Self::Search,
            FuelFieldOperation::Forget => Self::Forget,
        }
    }
}

#[uniffi::export]
pub fn canonical_fuel_field_request(
    operation: FuelFieldOperation,
    body: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    wire::request(operation.into(), body).map_err(invalid)
}

#[uniffi::export]
pub fn canonical_fuel_field_reply(
    operation: FuelFieldOperation,
    request: Vec<u8>,
    reply: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    wire::reply(operation.into(), request, reply).map_err(invalid)
}
