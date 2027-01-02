// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A native meter can identify a subscription. Never let the last of
//! two conflicting fields silently replace the first, even inside a bucket.

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

pub(super) struct Receipt(pub Value);

impl<'de> Deserialize<'de> for Receipt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Receipt;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a usage report without repeated fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Receipt, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = entries.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(A::Error::custom("repeated usage field"));
                    }
                    values.insert(key, entries.next_value::<Receipt>()?.0);
                }
                Ok(Receipt(Value::Object(values)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut elements: A) -> Result<Receipt, A::Error> {
                let mut values = Vec::new();
                while let Some(Receipt(value)) = elements.next_element()? {
                    values.push(value);
                }
                Ok(Receipt(Value::Array(values)))
            }
            fn visit_unit<E>(self) -> Result<Receipt, E> {
                Ok(Receipt(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Receipt, E> {
                Ok(Receipt(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Receipt, E> {
                Ok(Receipt(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Receipt, E> {
                Ok(Receipt(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Receipt, E> {
                Ok(Receipt(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Receipt, E> {
                Ok(Receipt(v.into()))
            }
        }
        d.deserialize_any(Read)
    }
}

#[test]
fn a_repeated_field_cannot_hide_a_failed_refresh_or_a_different_payer() {
    for raw in [
        r#"{"status":"ERROR","status":"SUCCESS"}"#,
        r#"{"command":{"data":{"accountId":"a","account\u0049d":"b"}}}"#,
        r#"{"groups":[{"buckets":[{"remaining_fraction":0.0,"remaining_fraction":0.6}]}]}"#,
    ] {
        assert!(serde_json::from_str::<Receipt>(raw).is_err());
    }
    let raw = r#"{"items":[null,false,"ok",0,-1,0.5,{"id":"a"},{"id":"b"}]}"#;
    let parsed = serde_json::from_str::<Receipt>(raw).unwrap();
    assert_eq!(parsed.0, serde_json::from_str::<Value>(raw).unwrap());
}
