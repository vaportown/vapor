// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The canonical text of a group version: the subset of RFC 8785 canonical JSON that the
//! record needs, read strictly. Values are objects, arrays, strings, non-negative integers,
//! and `null`. There is no whitespace, keys are in ascending byte order with no duplicates,
//! integers are decimal digits with no leading zero and at most 2^53 - 1, and strings hold only
//! printable ASCII (0x20 to 0x7E) other than `"` and `\`, so no string ever needs an escape. For these
//! values RFC 8785's output is exactly this text (ASCII keys sort the same in UTF-16 code
//! units and in bytes), so a reader that follows RFC 8785 produces the same bytes.

use crate::DecodeError;
use crate::check::{Check, on};

/// The largest record accepted, in bytes (2 MiB, sized for hybrid X-Wing box keys and
/// 2,048-byte sealed epoch boxes across up to 256 group entries with ~50% headroom).
pub const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
/// The most items one array or object holds: the longest lists a record has, its member
/// entries and an `add`'s adopted trail ids. Each field's own bound is checked when the record is read.
pub(crate) const MAX_ITEMS: usize = crate::record::MAX_MEMBERS;
/// The deepest nesting a record uses is four; one level of slack.
pub(crate) const MAX_DEPTH: usize = 5;
/// The longest string value, in bytes (holds 2,048-byte hex-encoded hybrid sealed boxes
/// and 1,216-byte hex-encoded X-Wing public encapsulation keys).
pub(crate) const MAX_STRING: usize = 4_160;
/// The largest integer: JavaScript's largest safe integer, so the relay reads it exactly.
pub const MAX_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    Str(String),
    Arr(Vec<Value>),
    Int(u64),
    Obj(Vec<(String, Value)>),
    Null,
}

impl Value {
    pub(crate) fn obj(pairs: Vec<(&str, Value)>) -> Value {
        let mut pairs: Vec<(String, Value)> =
            pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        pairs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        Value::Obj(pairs)
    }

    pub(crate) fn str(text: impl Into<String>) -> Value {
        Value::Str(text.into())
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        match self {
            Value::Null => out.extend_from_slice(b"null"),
            Value::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
            Value::Str(s) => {
                out.push(b'"');
                out.extend_from_slice(s.as_bytes());
                out.push(b'"');
            }
            Value::Arr(items) => {
                out.push(b'[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    item.write(out);
                }
                out.push(b']');
            }
            Value::Obj(pairs) => {
                out.push(b'{');
                for (i, (key, value)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    out.push(b'"');
                    out.extend_from_slice(key.as_bytes());
                    out.extend_from_slice(b"\":");
                    value.write(out);
                }
                out.push(b'}');
            }
        }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }
}

/// Reads one canonical object filling all of `bytes`.
pub(crate) fn parse(bytes: &[u8]) -> Result<Value, DecodeError> {
    if on(Check::Size) && bytes.len() > MAX_RECORD_BYTES {
        return Err(DecodeError::TooLarge);
    }
    let mut reader = Reader { bytes, pos: 0 };
    if reader.peek() != Some(b'{') {
        reader.skip_whitespace()?;
        if reader.peek() != Some(b'{') {
            return Err(DecodeError::Syntax);
        }
    }
    let value = reader.value(1)?;
    reader.skip_whitespace()?;
    if on(Check::Trailing) && reader.pos != bytes.len() {
        return Err(DecodeError::TrailingBytes);
    }
    Ok(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Whitespace is never canonical. With the check off (a test's mutant) it is skipped.
    fn skip_whitespace(&mut self) -> Result<(), DecodeError> {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            if on(Check::Whitespace) {
                return Err(DecodeError::Whitespace);
            }
            self.pos += 1;
        }
        Ok(())
    }

    fn expect(&mut self, byte: u8) -> Result<(), DecodeError> {
        self.skip_whitespace()?;
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(DecodeError::Syntax)
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, DecodeError> {
        self.skip_whitespace()?;
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b'n') => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(Value::Null)
                } else {
                    Err(DecodeError::Syntax)
                }
            }
            Some(b'0'..=b'9' | b'-') => self.number(),
            _ => Err(DecodeError::Syntax),
        }
    }

    fn nest(&self, depth: usize) -> Result<(), DecodeError> {
        // Without the check (a test's mutant) the bound is wider, so recursion ends.
        let limit = if on(Check::Depth) { MAX_DEPTH } else { 64 };
        if depth > limit {
            Err(DecodeError::TooDeep)
        } else {
            Ok(())
        }
    }

    /// Refuses an item past the bound before reading it.
    fn room(&self, held: usize) -> Result<(), DecodeError> {
        if on(Check::Bounds) && held >= MAX_ITEMS {
            Err(DecodeError::TooMany("array"))
        } else {
            Ok(())
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, DecodeError> {
        self.nest(depth)?;
        self.pos += 1;
        let mut pairs: Vec<(String, Value)> = Vec::new();
        self.skip_whitespace()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Obj(pairs));
        }
        loop {
            self.skip_whitespace()?;
            if self.peek() != Some(b'"') {
                return Err(DecodeError::Syntax);
            }
            let key = self.string()?;
            self.room(pairs.len())?;
            if let Some((last, _)) = pairs.last()
                && on(Check::KeyOrder)
            {
                match last.as_bytes().cmp(key.as_bytes()) {
                    std::cmp::Ordering::Less => {}
                    std::cmp::Ordering::Equal => return Err(DecodeError::DuplicateKey(key)),
                    std::cmp::Ordering::Greater => return Err(DecodeError::KeyOrder(key)),
                }
            }
            self.expect(b':')?;
            let value = self.value(depth + 1)?;
            pairs.push((key, value));
            self.skip_whitespace()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Obj(pairs));
                }
                _ => return Err(DecodeError::Syntax),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, DecodeError> {
        self.nest(depth)?;
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_whitespace()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Arr(items));
        }
        loop {
            self.room(items.len())?;
            items.push(self.value(depth + 1)?);
            self.skip_whitespace()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Arr(items));
                }
                _ => return Err(DecodeError::Syntax),
            }
        }
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        self.pos += 1;
        let start = self.pos;
        loop {
            match self.peek() {
                None => return Err(DecodeError::Syntax),
                Some(b'"') => break,
                Some(byte) => {
                    if on(Check::StringCharacter) && !(0x20..=0x7e).contains(&byte) || byte == b'\\'
                    {
                        return Err(DecodeError::StringCharacter);
                    }
                    self.pos += 1;
                }
            }
        }
        let raw = &self.bytes[start..self.pos];
        self.pos += 1;
        if on(Check::StringLength) && raw.len() > MAX_STRING {
            return Err(DecodeError::StringLength);
        }
        // Only reachable with the character check off: other bytes are refused above.
        String::from_utf8(raw.to_vec()).map_err(|_| DecodeError::StringCharacter)
    }

    fn number(&mut self) -> Result<Value, DecodeError> {
        let start = self.pos;
        while let Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') = self.peek() {
            self.pos += 1;
        }
        let text = &self.bytes[start..self.pos];
        let digits_only = text.iter().all(u8::is_ascii_digit);
        let canonical = digits_only && (text == b"0" || text[0] != b'0');
        if !digits_only || (on(Check::NumberForm) && !canonical) {
            return Err(DecodeError::NumberForm);
        }
        if text.len() > 19 {
            return Err(DecodeError::NumberRange);
        }
        let mut n: u64 = 0;
        for digit in text {
            n = n * 10 + u64::from(digit - b'0');
        }
        if on(Check::NumberRange) && n > MAX_INTEGER {
            return Err(DecodeError::NumberRange);
        }
        Ok(Value::Int(n))
    }
}
