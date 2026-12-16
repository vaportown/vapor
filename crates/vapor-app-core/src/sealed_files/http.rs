// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The signed journal and files share a bounded, account-bound HTTP port.
//! Neither the port nor the file protocol can choose a different relay.

use super::{
    Anchor, CopyChallenge, Digest, Error, FullCopy, ObjectTransport, Readback, Reader, Result, hex,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use vapor_files::sealed::{Generation, MAX_REFS, Object, SYNC_BLOCK, Upload};
use vapor_store::VaporStore;

#[cfg(feature = "sealed-http")]
mod native;
#[cfg(feature = "sealed-http")]
pub use native::AuthenticatedHttp;
#[cfg(feature = "sealed-http")]
mod paired;
#[cfg(feature = "sealed-http")]
pub use paired::{FileAccount, PairedFiles};

#[cfg(all(test, feature = "sealed-http"))]
mod flight;
#[cfg(test)]
mod tests;

const PREFIX: &str = "/api/relay/v2/sealed/files/";
const MAX_BYTES: usize = SYNC_BLOCK + 28;
const MAX_JSON: usize = 8192;

#[derive(Default)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    pub refs: Vec<String>,
    pub generation: Option<String>,
}

pub trait RelayHttp {
    /// Credentialed ports must also verify the origin, account, and author
    /// of the supplied replica against their own authenticated session.
    fn check_binding(&self, db: &VaporStore, reader: &Reader<'_>) -> Result<()> {
        db.sealed_head_matches(reader)
            .then_some(())
            .ok_or(Error::Denied)
    }

    /// Authenticated JSON POST. The transport must enforce this limit before
    /// accepting the response body, including chunked or malformed replies.
    fn post(&mut self, path: &str, body: &[u8], max_reply: usize) -> Result<Reply>;

    /// The only non-JSON request sends a conditional block as raw ciphertext.
    fn put_block(&mut self, _transfer: &str, _hash: &str, _ciphertext: &[u8]) -> Result<Reply> {
        Err(Error::Denied)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Missing {
    missing: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Reservation {
    generation: String,
    missing: Vec<String>,
    expires_at: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    transfer: String,
    root: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Incarnation {
    generation: String,
}

pub(super) fn bound_request<H: RelayHttp>(
    http: &mut H,
    db: &VaporStore,
    reader: &Reader<'_>,
    call: impl FnOnce(&mut H) -> Result<Reply>,
) -> Result<Reply> {
    http.check_binding(db, reader)?;
    let reply = call(http);
    http.check_binding(db, reader)?;
    reply
}

fn accepted(reply: &Reply, expected: u16, max: usize) -> Result<()> {
    if reply.body.len() > max {
        return Err(Error::Limit);
    }
    if reply.status == expected {
        return Ok(());
    }
    Err(match reply.status {
        400 | 415 | 422 => Error::Invalid,
        300..=399 | 401 | 403 => Error::Denied,
        404 => Error::Incomplete,
        409 => Error::Changed,
        410 => Error::Expired,
        413 | 429 => Error::Limit,
        _ => Error::Transport,
    })
}

pub(super) fn json_reply<T: DeserializeOwned + Serialize>(reply: Reply, max: usize) -> Result<T> {
    accepted(&reply, 200, max)?;
    if !reply.refs.is_empty() || reply.generation.is_some() {
        return Err(Error::Invalid);
    }
    // Parse directly into the struct so duplicate keys are refused. Serde
    // also accepts positional arrays for structs and can supply absent
    // nullable fields. Compare JSON values to require the named wire shape
    // at every level while allowing key order and whitespace to vary.
    let decoded: T = serde_json::from_slice(&reply.body).map_err(|_| Error::Invalid)?;
    let expected = serde_json::to_value(&decoded).map_err(|_| Error::Invalid)?;
    if expected != serde_json::from_slice::<Value>(&reply.body).map_err(|_| Error::Invalid)? {
        return Err(Error::Invalid);
    }
    Ok(decoded)
}

pub(super) fn decode<const N: usize>(text: &str) -> Result<[u8; N]> {
    if text.len() != N * 2
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid);
    }
    let mut out = [0; N];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| Error::Invalid)?;
    }
    Ok(out)
}

fn generation(text: &str) -> Result<Generation> {
    let raw = text.as_bytes();
    if raw.len() != 36
        || [8, 13, 18, 23].iter().any(|&i| raw[i] != b'-')
        || raw[14] != b'4'
        || !matches!(raw[19], b'8' | b'9' | b'a' | b'b')
    {
        return Err(Error::Invalid);
    }
    decode(&text.replace('-', ""))
}

fn uuid(bytes: Generation) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(text, "{b:02x}").expect("writing to String");
    }
    text
}

fn subset(raw: &[String], requested: &[Digest]) -> Result<Vec<Digest>> {
    if raw.len() > requested.len() {
        return Err(Error::Invalid);
    }
    let mut items = Vec::with_capacity(raw.len());
    for text in raw {
        let hash = decode(text)?;
        if !requested.contains(&hash) || items.contains(&hash) {
            return Err(Error::Invalid);
        }
        items.push(hash);
    }
    Ok(items)
}

type Confirmation<'a> = &'a mut dyn FnMut(&CopyChallenge) -> Result<FullCopy>;

/// Scope a transport to one verified root or one locally staged upload.
/// Phone eviction also needs a paired desktop's independently signed answer.
pub struct FilesHttp<'a, H> {
    http: &'a mut H,
    db: &'a VaporStore,
    reader: &'a Reader<'a>,
    anchor: Anchor,
    historical: bool,
    confirm: Option<Confirmation<'a>>,
}

impl<'a, H: RelayHttp> FilesHttp<'a, H> {
    pub(super) fn check_binding(&self) -> Result<()> {
        self.http.check_binding(self.db, self.reader)
    }

    pub fn new(
        http: &'a mut H,
        anchor: &Anchor,
        reader: &'a Reader<'a>,
        db: &'a VaporStore,
    ) -> Result<Self> {
        http.check_binding(db, reader)?;
        let (group, epoch) = reader.group_and_epoch();
        if !reader.legacy_ended() || group != anchor.epoch.group {
            return Err(Error::Denied);
        }
        Ok(Self {
            http,
            db,
            reader,
            anchor: *anchor,
            historical: epoch != anchor.epoch.epoch,
            confirm: None,
        })
    }

    pub fn with_confirmation(mut self, confirm: Confirmation<'a>) -> Self {
        self.confirm = Some(confirm);
        self
    }

    fn post<T: DeserializeOwned + Serialize>(&mut self, action: &str, value: Value) -> Result<T> {
        let body = serde_json::to_vec(&value).map_err(|_| Error::Invalid)?;
        let reply = bound_request(self.http, self.db, self.reader, |port| {
            port.post(&format!("{PREFIX}{action}"), &body, MAX_JSON)
        })?;
        json_reply(reply, MAX_JSON)
    }

    fn attached(&self, anchor: &Anchor) -> Result<Value> {
        if anchor != &self.anchor {
            return Err(Error::Denied);
        }
        Ok(json!({"transfer":hex(anchor.transfer),"root":hex(anchor.root)}))
    }

    fn batch(&self, count: usize) -> Result<()> {
        if self.historical {
            return Err(Error::Denied);
        }
        if !(1..=MAX_REFS).contains(&count) {
            return Err(Error::Limit);
        }
        Ok(())
    }

    fn object(&mut self, hash: Digest, max: usize, proof: Option<Generation>) -> Result<Object> {
        if !(28..=MAX_BYTES).contains(&max) {
            return Err(Error::Limit);
        }
        let mut request = json!({"hash":hex(hash),"maxBytes":max});
        if self.historical {
            request["historicalRoot"] = json!(hex(self.anchor.root));
        }
        if let Some(id) = proof {
            request["readback"] = json!({"root":hex(self.anchor.root),"generation":uuid(id)});
        }
        let body = serde_json::to_vec(&request).map_err(|_| Error::Invalid)?;
        let reply = bound_request(self.http, self.db, self.reader, |port| {
            port.post(&format!("{PREFIX}get"), &body, max)
        })?;
        accepted(&reply, 200, max)?;
        if reply.generation.as_deref().map(generation).transpose()? != proof {
            return Err(Error::Changed);
        }
        if reply.body.len() < 28
            || reply.refs.len() > MAX_REFS
            || reply.refs.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(Error::Invalid);
        }
        let refs = reply
            .refs
            .iter()
            .map(|h| decode(h))
            .collect::<Result<_>>()?;
        let object = Object {
            bytes: reply.body,
            refs,
        };
        if object.digest() != hash {
            return Err(Error::Invalid);
        }
        Ok(object)
    }
}

impl<H: RelayHttp> ObjectTransport for FilesHttp<'_, H> {
    fn missing(&mut self, hashes: &[Digest]) -> Result<Vec<Digest>> {
        self.batch(hashes.len())?;
        let list: Vec<_> = hashes.iter().copied().map(hex).collect();
        let result: Missing = self.post(
            "missing",
            json!({"transfer":hex(self.anchor.transfer),"hashes":list}),
        )?;
        subset(&result.missing, hashes)
    }
    fn reserve(&mut self, items: &[Upload]) -> Result<()> {
        self.batch(items.len())?;
        let mut objects = Vec::with_capacity(items.len());
        for item in items {
            if item.refs.len() > MAX_REFS
                || item.refs.windows(2).any(|pair| pair[0] >= pair[1])
                || !(28..=MAX_BYTES).contains(&item.bytes)
            {
                return Err(Error::Invalid);
            }
            let refs: Vec<_> = item.refs.iter().copied().map(hex).collect();
            objects.push(json!({"hash":hex(item.hash),"bytes":item.bytes,"refs":refs}));
        }
        let receipt: Reservation = self.post(
            "reserve",
            json!({"transfer":hex(self.anchor.transfer),"objects":objects}),
        )?;
        generation(&receipt.generation)?;
        if receipt.expires_at == Some(0) {
            return Err(Error::Expired);
        }
        subset(
            &receipt.missing,
            &items.iter().map(|obj| obj.hash).collect::<Vec<_>>(),
        )?;
        Ok(())
    }
    fn put(&mut self, hash: Digest, object: &Object) -> Result<()> {
        self.batch(1)?;
        if !(28..=MAX_BYTES).contains(&object.bytes.len()) || object.digest() != hash {
            return Err(Error::Invalid);
        }
        let reply = bound_request(self.http, self.db, self.reader, |port| {
            port.put_block(&hex(self.anchor.transfer), &hex(hash), &object.bytes)
        })?;
        accepted(&reply, 204, MAX_JSON)?;
        if !reply.body.is_empty() || !reply.refs.is_empty() || reply.generation.is_some() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn get(&mut self, hash: Digest, max_bytes: usize) -> Result<Object> {
        self.object(hash, max_bytes, None)
    }
    fn commit(&mut self, anchor: &Anchor) -> Result<()> {
        self.batch(1)?;
        let receipt: Commit = self.post("commit", self.attached(anchor)?)?;
        if receipt.root != hex(anchor.root) || receipt.transfer != hex(anchor.transfer) {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

impl<H: RelayHttp> Readback for FilesHttp<'_, H> {
    fn generation(&mut self, anchor: &Anchor) -> Result<Generation> {
        let result: Incarnation = self.post("generation", self.attached(anchor)?)?;
        generation(&result.generation)
    }
    fn readback(
        &mut self,
        anchor: &Anchor,
        id: Generation,
        hash: Digest,
        max_bytes: usize,
    ) -> Result<(Generation, Object)> {
        self.attached(anchor)?;
        Ok((id, self.object(hash, max_bytes, Some(id))?))
    }
    fn confirm(&mut self, challenge: &CopyChallenge) -> Result<FullCopy> {
        self.attached(&challenge.anchor)?;
        self.confirm.as_mut().ok_or(Error::Denied)?(challenge)
    }
}
