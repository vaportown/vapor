// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Shared, bounded wire admission for Field clients. Only a typed result may reach a surface.
use super::{
    FieldFuelKey, FieldFuelPage, FieldFuelSearch, FieldFuelSelection, FieldFuelState,
    FieldFuelStatus, FuelPreview, SaveFieldFuel,
};
use serde::{
    Deserializer, Serialize,
    de::{DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::marker::PhantomData;
use vapor_proto::fuel_views::{FuelMark, FuelSeries, FuelWindow};
use vapor_proto::session_views::opaque_id;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Prepare,
    Save,
    Status,
    Search,
    Forget,
}

// The Field wire format names every field. Serde also accepts positional arrays
// for a derived struct unless its input is restricted to a map.
struct Object<T>(PhantomData<T>);

impl<'de, T: DeserializeOwned> Visitor<'de> for Object<T> {
    type Value = T;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Field object")
    }

    fn visit_map<A: MapAccess<'de>>(self, fields: A) -> Result<T, A::Error> {
        T::deserialize(MapAccessDeserializer::new(fields))
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, &'static str> {
    if bytes.len() > limit {
        return Err("Field request unavailable");
    }
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = json
        .deserialize_map(Object(PhantomData))
        .map_err(|_| "Field request unavailable")?;
    json.end().map_err(|_| "Field request unavailable")?;
    Ok(value)
}

fn checked<T: Serialize>(value: T, valid: bool) -> Result<Vec<u8>, &'static str> {
    if !valid {
        return Err("Field request unavailable");
    }
    serde_json::to_vec(&value).map_err(|_| "Field request unavailable")
}

const REQUEST: usize = 16 * 1024;
const REPLY: usize = 32 * 1024;

pub fn request(operation: Operation, body: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    match operation {
        Operation::Prepare => {
            let item: FieldFuelSelection = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        Operation::Save => {
            let item: SaveFieldFuel = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        Operation::Status | Operation::Forget => {
            let item: FieldFuelKey = decode(&body, REQUEST)?;
            checked(&item, item.valid())
        }
        Operation::Search => {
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
pub fn reply(
    operation: Operation,
    request: Vec<u8>,
    reply: Vec<u8>,
) -> Result<Vec<u8>, &'static str> {
    let request = self::request(operation, request)?;
    match operation {
        Operation::Prepare => {
            let input: FieldFuelSelection = decode(&request, REQUEST)?;
            let output: FuelPreview = decode(&reply, 4096)?;
            let valid = input.request_id == output.request_id
                && opaque_id(&output.receipt, "p-")
                && point(&input, &output.mark, output.end_secs);
            checked(output, valid)
        }
        Operation::Search => {
            let input: FieldFuelSearch = decode(&request, REQUEST)?;
            let output: FieldFuelPage = decode(&reply, REPLY)?;
            let term = input.normalized_term();
            let valid = output.items.len() <= super::PAGE
                && output
                    .next_before
                    .is_none_or(|n| n > 0 && input.before.is_none_or(|old| n < old))
                && output.items.iter().enumerate().all(|(index, item)| {
                    let sel = &item.selection;
                    sel.source.host_id == input.host_id
                        && sel.source.project == input.project
                        && input.origin_session_id.as_ref().is_none_or(|origin| {
                            sel.surface.field.as_ref().is_some_and(|field| {
                                matches!(field.kind, crate::forum_quotes::FieldKind::Session)
                                    && field.id == *origin
                            })
                        })
                        && !output.items[..index]
                            .iter()
                            .any(|prior| prior.selection.request_id == sel.request_id)
                        && sel.valid()
                        && point(sel, &item.mark, item.end_secs)
                        && item.matches_term(&term).unwrap_or(false)
                });
            checked(output, valid)
        }
        _ => {
            let output: FieldFuelStatus = decode(&reply, 1024)?;
            let valid = match operation {
                Operation::Save => matches!(
                    output.state,
                    FieldFuelState::Saved | FieldFuelState::Unavailable
                ),
                Operation::Forget => output.state == FieldFuelState::Unavailable,
                Operation::Status => true,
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
    fn operations_require_named_fields_and_one_complete_json_document() {
        let key = json!({"host_id":"studio", "request_id":"a".repeat(32)});
        let pair = wire(&json!(["studio", "a".repeat(32)]));
        let saved = wire(&json!({"state":"saved"}));
        let array = wire(&json!(["saved"]));
        let mut two = saved.clone();
        two.extend_from_slice(&saved);
        assert!(request(Operation::Status, pair.clone()).is_err());
        assert!(reply(Operation::Status, pair, saved.clone()).is_err());
        assert!(reply(Operation::Status, wire(&key), array).is_err());
        assert!(reply(Operation::Status, wire(&key), two).is_err());
        assert_eq!(
            reply(Operation::Status, wire(&key), saved.clone()).unwrap(),
            saved
        );
    }

    #[test]
    fn previews_require_same_request_mark_revision_and_an_admitted_amount() {
        let (request, preview) = fixture();
        let reply = |v: &Value| reply(Operation::Prepare, wire(&request), wire(v));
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
            reply(
                Operation::Search,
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
    fn search_rows_must_match_the_requested_comment_or_amount() {
        let (mut item, preview) = fixture();
        item["mark"] = preview["mark"].clone();
        item["end_secs"] = preview["end_secs"].clone();
        let page = wire(&json!({"items":[item],"next_before":null}));
        let search = |term: &str| {
            let query = json!({"host_id":"studio","project":"research","q":term});
            reply(Operation::Search, wire(&query), page.clone())
        };
        for term in ["", " LOCAL ", "0.455000 FUEL"] {
            assert!(search(term).is_ok());
        }
        assert!(search("other note").is_err());
        assert!(search("1.455000").is_err());
    }

    #[test]
    fn a_search_row_rejects_surplus_and_duplicate_fields() {
        let (mut item, preview) = fixture();
        item["mark"] = preview["mark"].clone();
        item["end_secs"] = preview["end_secs"].clone();
        let query = wire(&json!({"host_id":"studio","project":"research"}));
        let admit = |row: String| {
            let page = format!(r#"{{"items":[{row}]}}"#);
            reply(Operation::Search, query.clone(), page.into_bytes())
        };
        let row = item.to_string();
        assert!(admit(row.clone()).is_ok());
        for extra in [
            r#""comment":"duplicate""#,
            r#""end_secs":200"#,
            r#""private_unapproved_key":"private_value""#,
        ] {
            let changed = row.replacen('{', &format!("{{{extra},"), 1);
            assert_eq!(admit(changed).unwrap_err(), "Field request unavailable");
        }
    }

    #[test]
    fn operation_shapes_cannot_cross_and_do_not_echo_untrusted_fields() {
        let (request, _) = fixture();
        let mut input = request;
        input["private_unapproved_key"] = json!("private_value");
        let err = super::request(Operation::Prepare, wire(&input))
            .unwrap_err()
            .to_string();
        assert_eq!(err, "Field request unavailable");
        let key = json!({"host_id":"studio","request_id":"a".repeat(32)});
        assert!(super::request(Operation::Status, wire(&key)).is_ok());
        assert!(super::request(Operation::Save, wire(&key)).is_err());
        assert!(
            reply(
                Operation::Forget,
                wire(&key),
                wire(&json!({"state":"saved"}))
            )
            .is_err()
        );
        assert!(super::request(Operation::Prepare, vec![b' '; REQUEST + 1]).is_err());
    }
}
