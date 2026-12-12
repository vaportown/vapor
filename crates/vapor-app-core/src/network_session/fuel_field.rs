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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_fuel_operations_accept_only_their_own_request_and_reply_shapes() {
        use FuelFieldOperation::*;
        let key = br#"{"host_id":"studio","request_id":"0123456789abcdef0123456789abcdef"}"#;
        let query = br#"{"host_id":"studio","project":"research","q":"note"}"#;
        let available = br#"{"state":"saved"}"#;
        let gone = br#"{"state":"unavailable"}"#;
        let page = br#"{"items":[],"next_before":null}"#;
        let admitted = canonical_fuel_field_request(Search, query.to_vec()).unwrap();
        assert_eq!(
            canonical_fuel_field_reply(Search, admitted.clone(), page.to_vec()).unwrap(),
            page
        );
        assert!(canonical_fuel_field_reply(Search, admitted, available.to_vec()).is_err());
        assert!(canonical_fuel_field_reply(Status, key.to_vec(), available.to_vec()).is_ok());
        assert!(canonical_fuel_field_reply(Forget, key.to_vec(), available.to_vec()).is_err());
        assert!(canonical_fuel_field_reply(Forget, key.to_vec(), gone.to_vec()).is_ok());
        for op in [Prepare, Save, Search] {
            assert!(canonical_fuel_field_request(op, key.to_vec()).is_err());
        }
    }
}
