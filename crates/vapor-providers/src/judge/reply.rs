//! Decode review frames without losing repeated fields. A plain JSON map
//! would silently keep the last value before we could check the decision.

use std::io::{self, BufRead, Read};

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Frame>(bytes).map(|frame| frame.0)
}

// Read exactly one object. The caller keeps the original bytes for the
// final check, including any suffix the client writes before exiting.
// Deserializing one value stops at its closing brace, even on a pipe.
pub(super) fn read_object(
    input: impl BufRead,
    saved: &mut Vec<u8>,
    multiline: bool,
) -> serde_json::Result<Value> {
    struct Capture<'a, R> {
        input: R,
        saved: &'a mut Vec<u8>,
        multiline: bool,
    }

    impl<R: BufRead> Read for Capture<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            // For a line protocol the decoder must see EOF at the first
            // newline. A partial object cannot borrow the next record.
            let chunk = self.input.fill_buf()?;
            let mut n = chunk.len().min(buf.len());
            if !self.multiline
                && let Some(end) = chunk[..n].iter().position(|&b| b == b'\n')
            {
                n = end;
            }
            buf[..n].copy_from_slice(&chunk[..n]);
            self.saved.extend_from_slice(&chunk[..n]);
            self.input.consume(n);
            Ok(n)
        }
    }

    let mut decoder = serde_json::Deserializer::from_reader(Capture {
        input,
        saved,
        multiline,
    });
    Frame::deserialize(&mut decoder).map(|frame| frame.0)
}

struct Frame(Value);

impl<'de> Deserialize<'de> for Frame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Fields)
    }
}

struct Fields;

impl<'de> Visitor<'de> for Fields {
    type Value = Frame;

    fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("a review event with distinct fields")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Frame, A::Error> {
        let mut map = Map::new();
        while let Some(key) = fields.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(de::Error::custom("duplicate review field"));
            }
            map.insert(key, fields.next_value::<Frame>()?.0);
        }
        Ok(Frame(Value::Object(map)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Frame, A::Error> {
        let mut values = Vec::new();
        while let Some(Frame(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Frame(Value::Array(values)))
    }

    fn visit_unit<E>(self) -> Result<Frame, E> {
        Ok(Frame(Value::Null))
    }

    fn visit_bool<E>(self, value: bool) -> Result<Frame, E> {
        Ok(Frame(value.into()))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Frame, E> {
        Ok(Frame(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Frame, E> {
        Ok(Frame(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Frame, E> {
        Ok(Frame(value.into()))
    }

    fn visit_str<E>(self, value: &str) -> Result<Frame, E> {
        Ok(Frame(value.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // spec[verify approval-request.judge.unavailable]
    proptest! {
        #[test]
        fn a_chunk_boundary_never_changes_the_end_of_an_object(
            text in ".{0,64}", size in 1usize..64, multiline: bool
        ) {
            let frame = serde_json::json!({ "result": [text, "a\n}b", null] });
            let mut data = if multiline {
                serde_json::to_vec_pretty(&frame).unwrap()
            } else {
                serde_json::to_vec(&frame).unwrap()
            };
            let end = data.len();
            data.extend_from_slice(b" \r\n{\"next\":true}\n");
            let mut reader = io::BufReader::with_capacity(size, data.as_slice());
            let mut saved = Vec::new();
            prop_assert_eq!(read_object(&mut reader, &mut saved, multiline).unwrap(), frame);
            prop_assert_eq!(saved.as_slice(), &data[..end]);
            let mut tail = Vec::new();
            reader.read_to_end(&mut tail).unwrap();
            prop_assert_eq!(tail.as_slice(), &data[end..]);
        }

        #[test]
        fn nested_frames_keep_distinct_values_and_reject_a_repeated_key(
            name in ".{0,32}", text in ".{0,64}", count: u64, offset: i64, flag: bool
        ) {
            let value = serde_json::json!({ "values": [{ &name: [text, count, offset, flag, null, 0.5] }] });
            let bytes = serde_json::to_vec(&value).unwrap();
            prop_assert_eq!(decode(&bytes).unwrap(), value);
            let key = serde_json::to_string(&name).unwrap();
            let repeated = format!(r#"{{"values":[{{{key}:false,{key}:true}}]}}"#);
            prop_assert!(decode(repeated.as_bytes()).is_err());
        }

        #[test]
        fn any_accepted_frame_agrees_with_the_json_decoder(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            if let Ok(frame) = decode(&bytes) {
                prop_assert_eq!(frame, serde_json::from_slice::<Value>(&bytes).unwrap());
            }
        }
    }
}
