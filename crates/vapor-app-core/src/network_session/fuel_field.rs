// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Admission for the native person's Field client. These functions perform no I/O.
//! The trusted application selects a local actor transport after the person's action.
use super::{SurfaceError, invalid};
use serde::{Serialize, de::DeserializeOwned};
use vapor_proto::fuel_views::{FuelMark, FuelSeries, FuelWindow};
use vapor_proto::session_views::opaque_id;
use vapor_store::fuel_field::{
    FieldFuelKey, FieldFuelPage, FieldFuelSearch, FieldFuelSelection, FieldFuelState,
    FieldFuelStatus, FuelPreview, SaveFieldFuel,
};

#[derive(Clone, Copy, uniffi::Enum)]
pub enum FuelFieldOperation {
    Prepare,
    Save,
    Status,
    Search,
    Forget,
}

fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, SurfaceError> {
    if bytes.len() > limit {
        return Err(invalid("Field request unavailable"));
    }
    serde_json::from_slice(bytes).map_err(|_| invalid("Field request unavailable"))
}

fn checked<T: Serialize>(value: T, valid: bool) -> Result<Vec<u8>, SurfaceError> {
    if !valid {
        return Err(invalid("Field request unavailable"));
    }
    serde_json::to_vec(&value).map_err(|_| invalid("Field request unavailable"))
}

const REQUEST: usize = 16 * 1024;
const REPLY: usize = 32 * 1024;

#[uniffi::export]
pub fn canonical_fuel_field_request(
    operation: FuelFieldOperation,
    body: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    match operation {
        FuelFieldOperation::Prepare => {
            let item: FieldFuelSelection = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        FuelFieldOperation::Save => {
            let item: SaveFieldFuel = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        FuelFieldOperation::Status | FuelFieldOperation::Forget => {
            let item: FieldFuelKey = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        FuelFieldOperation::Search => {
            let item: FieldFuelSearch = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
    }
}

fn point(selection: &FieldFuelSelection, mark: &FuelMark, end: u64) -> bool {
    let Some(width) = end
        .checked_sub(mark.start_secs)
        .and_then(|n| u32::try_from(n).ok())
    else {
        return false;
    };
    selection.source.mark_id == mark.id
        && selection.source.revision == mark.revision
        && FuelSeries {
            window: FuelWindow {
                start_secs: mark.start_secs,
                bucket_secs: width,
                buckets: 1,
            },
            marks: vec![mark.clone()],
        }
        .valid()
}

/// The returned preview and search rows must still describe the original source and revision.
#[uniffi::export]
pub fn canonical_fuel_field_reply(
    operation: FuelFieldOperation,
    request: Vec<u8>,
    reply: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    let request = canonical_fuel_field_request(operation, request)?;
    match operation {
        FuelFieldOperation::Prepare => {
            let input: FieldFuelSelection = decode(&request, REQUEST)?;
            let output: FuelPreview = decode(&reply, 4096)?;
            let valid = input.request_id == output.request_id
                && opaque_id(&output.receipt, "p-")
                && point(&input, &output.mark, output.end_secs);
            checked(output, valid)
        }
        FuelFieldOperation::Search => {
            let input: FieldFuelSearch = decode(&request, REQUEST)?;
            let output: FieldFuelPage = decode(&reply, REPLY)?;
            let mut seen = std::collections::HashSet::new();
            let valid = output.items.len() <= 8
                && output
                    .next_before
                    .is_none_or(|n| n > 0 && input.before.is_none_or(|old| n < old))
                && output.items.iter().all(|item| {
                    let sel = &item.selection;
                    sel.source.host_id == input.host_id
                        && sel.source.project == input.project
                        && input.origin_session_id.as_ref().is_none_or(|origin| {
                            sel.surface.field.as_ref().is_some_and(|field| {
                                matches!(field.kind, vapor_store::forum_quotes::FieldKind::Session)
                                    && field.id == *origin
                            })
                        })
                        && seen.insert(&sel.request_id)
                        && sel.valid()
                        && point(sel, &item.mark, item.end_secs)
                });
            checked(output, valid)
        }
        _ => {
            let output: FieldFuelStatus = decode(&reply, 1024)?;
            let valid = match operation {
                FuelFieldOperation::Save => matches!(
                    output.state,
                    FieldFuelState::Saved | FieldFuelState::Unavailable
                ),
                FuelFieldOperation::Forget => output.state == FieldFuelState::Unavailable,
                FuelFieldOperation::Status => true,
                _ => unreachable!(),
            };
            checked(output, valid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn wire(value: &Value) -> Vec<u8> {
        serde_json::to_vec(value).unwrap()
    }
    fn fixture() -> (Value, Value) {
        let hex = "a".repeat(32);
        let mark = json!({"id":format!("m-{hex}"),"revision":format!("v-{hex}"),"start_secs":100,
                          "measured_microfuel":"455000","measured_passes":1,"unpriced_passes":0});
        let request = json!({"request_id":hex,"source":{"host_id":"studio","project":"research",
            "grant_id":format!("f-{hex}"),"mark_id":mark["id"],"revision":mark["revision"]},
            "surface":{"view_id":"sessions","instance_id":"desk","revision":1,"component_id":"selected"},"comment":"Local note"});
        let preview =
            json!({"request_id":hex,"receipt":format!("p-{hex}"),"mark":mark,"end_secs":200});
        (request, preview)
    }
    #[test]
    fn previews_require_same_request_mark_revision_and_an_admitted_amount() {
        let (request, preview) = fixture();
        let reply = |v: &Value| {
            canonical_fuel_field_reply(FuelFieldOperation::Prepare, wire(&request), wire(v))
        };
        assert!(reply(&preview).is_ok());
        for (pointer, other) in [
            ("/request_id", json!("b".repeat(32))),
            ("/mark/id", json!(format!("m-{}", "b".repeat(32)))),
            ("/mark/revision", json!(format!("v-{}", "b".repeat(32)))),
            ("/mark/measured_microfuel", json!("9223372036854775808")),
            ("/receipt", json!("private")),
            ("/end_secs", json!(99)),
        ] {
            let mut changed = preview.clone();
            *changed.pointer_mut(pointer).unwrap() = other;
            assert!(reply(&changed).is_err());
        }
    }
    #[test]
    fn search_cannot_change_project_origin_or_repeat_a_saved_request() {
        let (mut item, preview) = fixture();
        item["mark"] = preview["mark"].clone();
        item["end_secs"] = preview["end_secs"].clone();
        item["surface"]["field"] = json!({"kind":"session","id":"origin"});
        let request = json!({"host_id":"studio","project":"research","origin_session_id":"origin"});
        let page = |q: &Value, items: Vec<Value>| {
            canonical_fuel_field_reply(
                FuelFieldOperation::Search,
                wire(q),
                wire(&json!({"items":items,"next_before":null})),
            )
        };
        assert!(page(&request, vec![item.clone()]).is_ok());
        assert!(page(&request, vec![item.clone(), item.clone()]).is_err());
        for (name, value) in [
            ("project", "other"),
            ("origin_session_id", "other"),
            ("host_id", "other"),
        ] {
            let mut changed = request.clone();
            changed[name] = json!(value);
            assert!(page(&changed, vec![item.clone()]).is_err());
        }
    }
    #[test]
    fn operation_shapes_cannot_cross_and_do_not_echo_untrusted_fields() {
        let (request, _) = fixture();
        let mut input = request;
        input["private_unapproved_key"] = json!("private_value");
        let err = canonical_fuel_field_request(FuelFieldOperation::Prepare, wire(&input))
            .unwrap_err()
            .to_string();
        assert_eq!(err, "Field request unavailable");
        let key = json!({"host_id":"studio","request_id":"a".repeat(32)});
        assert!(canonical_fuel_field_request(FuelFieldOperation::Status, wire(&key)).is_ok());
        assert!(canonical_fuel_field_request(FuelFieldOperation::Save, wire(&key)).is_err());
        assert!(
            canonical_fuel_field_reply(
                FuelFieldOperation::Forget,
                wire(&key),
                wire(&json!({"state":"saved"}))
            )
            .is_err()
        );
        assert!(
            canonical_fuel_field_request(FuelFieldOperation::Prepare, vec![b' '; REQUEST + 1])
                .is_err()
        );
    }
}
