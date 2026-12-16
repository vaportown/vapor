// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pull the authenticated history before sending a pending page. This also
//! recovers a committed push whose reply was lost, including across rotation.
//! The push receipt is a consistency check. Only a contiguous pull can retire
//! an item or advance the delivery cursor.

use super::http::{RelayHttp, bound_request, json_reply};
use super::{Advertisement, Client, Error, Item, Origin, Policy, Reader, Result, VaporStore, hex};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use vapor_store::sealed::{SealedProgress, Writer};

#[cfg(test)]
mod tests;

pub(super) const PUSH: &str = "/api/relay/v2/sealed/items/push";
pub(super) const PULL: &str = "/api/relay/v2/sealed/items/pull";
pub(super) const MAX_BODY: usize = 512 * 1024;
const PAGE: usize = 40;
const MAX_SEQ: u64 = (1 << 53) - 1;
const MAX_MS: u64 = 9_999_999_999_999;

/// One bounded turn. `pushed` counts items submitted, even if their echoes
/// lie beyond this turn's last pull. Consult `journal.pending` for recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyncStep {
    pub journal: SealedProgress,
    pub head_seq: u64,
    pub pulled: usize,
    pub pushed: usize,
    /// More positions were advertised or this writer can make progress.
    /// A future stamp can also require another poll after time advances.
    pub more: bool,
}

#[derive(Serialize)]
struct Pull {
    since_seq: u64,
    limit: usize,
}

#[derive(Serialize)]
struct Push<'a> {
    items: &'a [Item],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PullReply {
    group_id: String,
    head: String,
    head_seq: u64,
    relay_time_ms: u64,
    changes: Vec<Change>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    server_seq: u64,
    item: Item,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PushReply {
    group_id: String,
    head: String,
    head_seq: u64,
    relay_time_ms: u64,
    receipts: Vec<Receipt>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ictr: u64,
    hash: String,
    server_seq: u64,
}

/// The writer and the HTTP port must represent the same qualified device.
/// No network work starts on construction.
pub struct JournalSync<'a> {
    db: &'a VaporStore,
    reader: &'a Reader<'a>,
    writer: Option<&'a Writer<'a>>,
    policy: &'a dyn Policy,
}

impl<'a> JournalSync<'a> {
    pub fn new(
        db: &'a VaporStore,
        writer: &'a Writer<'a>,
        policy: &'a dyn Policy,
        members: &[Advertisement],
    ) -> Result<Self> {
        let mut client = Self::read_only(db, writer.reader(), policy, members)?;
        client.writer = Some(writer);
        Ok(client)
    }

    // spec[impl sync.sealed.companion-cutover]
    pub fn read_only(
        db: &'a VaporStore,
        reader: &'a Reader<'a>,
        policy: &'a dyn Policy,
        members: &[Advertisement],
    ) -> Result<Self> {
        let client = Self {
            db,
            reader,
            writer: None,
            policy,
        };
        client.qualified()?;
        if !reader.legacy_ended() || !reader.all_support_sealing(members) {
            return Err(Error::Denied);
        }
        Ok(client)
    }

    fn qualified(&self) -> Result<()> {
        if !self.policy.qualified(self.reader) || !self.db.sealed_head_matches(self.reader) {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn post<T: DeserializeOwned + Serialize>(
        &self,
        http: &mut impl RelayHttp,
        path: &str,
        body: &[u8],
    ) -> Result<T> {
        if body.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        self.qualified()?;
        let response = bound_request(http, self.db, self.reader, |port| {
            port.post(path, body, MAX_BODY)
        });
        self.qualified()?;
        json_reply(response?, MAX_BODY)
    }

    fn verify_head(&self, group: &str, head: &str, seq: u64, ms: u64, floor: u64) -> Result<()> {
        if group != self.reader.group_id() {
            return Err(Error::Denied);
        }
        if head != self.reader.head() {
            return Err(Error::Changed);
        }
        if !(floor..=MAX_SEQ).contains(&seq) || ms > MAX_MS {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn push(&self, http: &mut impl RelayHttp, since: u64, items: &[Item]) -> Result<PushReply> {
        for item in items {
            self.reader.open(item).map_err(|_| Error::Invalid)?;
        }
        let body = serde_json::to_vec(&Push { items }).map_err(|_| Error::Invalid)?;
        let response: PushReply = self.post(http, PUSH, &body)?;
        self.verify_head(
            &response.group_id,
            &response.head,
            response.head_seq,
            response.relay_time_ms,
            since,
        )?;
        if response.receipts.len() != items.len() {
            return Err(Error::Invalid);
        }
        let mut previous = since;
        for (receipt, item) in response.receipts.iter().zip(items) {
            if receipt.ictr != item.ictr
                || receipt.hash != item.hash()
                || receipt.server_seq <= previous
                || receipt.server_seq > response.head_seq
            {
                return Err(Error::Invalid);
            }
            previous = receipt.server_seq;
        }
        Ok(response)
    }

    // spec[impl crypto.sync.column-sealed]
    fn pull(
        &self,
        http: &mut impl RelayHttp,
        now_ms: u64,
        since: u64,
        pushed: Option<&PushReply>,
    ) -> Result<SyncStep> {
        let body = serde_json::to_vec(&Pull {
            since_seq: since,
            limit: PAGE,
        })
        .map_err(|_| Error::Invalid)?;
        let response: PullReply = self.post(http, PULL, &body)?;
        self.verify_head(
            &response.group_id,
            &response.head,
            response.head_seq,
            response.relay_time_ms,
            pushed.map_or(since, |p| p.head_seq),
        )?;
        let pulled = response.changes.len();
        if pulled > PAGE
            || since + pulled as u64 > response.head_seq
            || (pulled == 0 && since != response.head_seq)
        {
            return Err(Error::Invalid);
        }
        let mut page = Vec::with_capacity(pulled);
        let author = self.reader.author();
        for (index, change) in response.changes.into_iter().enumerate() {
            let Change { server_seq, item } = change;
            if server_seq != since + index as u64 + 1 {
                return Err(Error::Invalid);
            }
            if let Some(push) = pushed {
                // Reject a mismatch in either direction before committing
                // any part of this page. A later turn starts with a fresh
                // pull and never depends on a previous network receipt.
                for receipt in &push.receipts {
                    let same_sequence = receipt.server_seq == server_seq;
                    let same_write = item.author == author && receipt.ictr == item.ictr;
                    if same_sequence != same_write || (same_write && receipt.hash != item.hash()) {
                        return Err(Error::Changed);
                    }
                }
            }
            page.push((server_seq, item));
        }
        self.qualified()?;
        let journal = self
            .db
            .receive_sealed(self.reader, &page, now_ms, response.relay_time_ms)
            .map_err(|_| Error::Invalid)?;
        Ok(SyncStep {
            journal,
            head_seq: response.head_seq,
            pulled,
            pushed: 0,
            more: journal.cursor < response.head_seq,
        })
    }

    /// Reissue this reviewed edit only. Choose a different enrolled writer
    /// with access to the original epoch. A poll never makes this decision.
    pub fn reissue_reviewed(&self, original: &Item, now_ms: u64) -> Result<Item> {
        self.qualified()?;
        let writer = self.writer.ok_or(Error::Denied)?;
        self.db
            .reissue_sealed_field(writer, original, now_ms)
            .map_err(|_| Error::Changed)
    }

    /// Run on a worker thread. Call again while `more` is true, subject to
    /// the caller's budget. A turn performs at most two pulls and one push.
    /// Pending file references stop the batch until the host rechecks
    /// placement through [Client::send_file] or [Client::sync_attachments].
    pub fn step(&self, http: &mut impl RelayHttp, device_now_ms: u64) -> Result<SyncStep> {
        self.advance(http, device_now_ms, |items| {
            Ok(items
                .iter()
                .take_while(|item| item.field.blob_refs.is_empty())
                .count())
        })
    }

    fn for_upload(client: &'a Client<'_>, writer: &'a Writer<'_>) -> Result<Self> {
        client.check_writer(writer)?;
        if !client.reader.legacy_ended() {
            return Err(Error::Denied);
        }
        Ok(Self {
            db: client.db,
            reader: client.reader,
            writer: Some(writer),
            policy: client.policy,
        })
    }

    // One file action cannot authorize preceding or following edits. A
    // writer's counter must stay contiguous even after an uncertain push.
    pub(super) fn send_file(
        client: &'a Client<'_>,
        writer: &'a Writer<'_>,
        item: &Item,
        http: &mut impl RelayHttp,
        device_now_ms: u64,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let journal = Self::for_upload(client, writer)?;
        journal.advance(http, device_now_ms, |items| {
            if items.first() != Some(item) {
                return Ok(0);
            }
            authorize()?;
            Ok(1)
        })?;
        Ok(())
    }

    fn advance(
        &self,
        http: &mut impl RelayHttp,
        device_now_ms: u64,
        permitted_prefix: impl FnOnce(&[Item]) -> Result<usize>,
    ) -> Result<SyncStep> {
        self.qualified()?;
        let cursor = self
            .db
            .sealed_progress(self.reader)
            .map_err(|_| Error::Storage)?
            .cursor;
        let first = self.pull(http, device_now_ms, cursor, None)?;
        let Some(writer) = self.writer else {
            return Ok(first);
        };
        if first.more || first.journal.pending == 0 {
            return Ok(first);
        }
        let mut items = self
            .db
            .pending_sealed(writer, PAGE)
            .map_err(|_| Error::Changed)?;
        items.truncate(permitted_prefix(&items)?);
        if items.is_empty() {
            return Ok(first);
        }
        let since = first.journal.cursor;
        let push = self.push(http, since, &items)?;
        let mut step = self.pull(http, device_now_ms, since, Some(&push))?;
        step.pulled += first.pulled;
        step.pushed = items.len();
        step.more |= step.journal.pending != 0
            && !self
                .db
                .sealed_recovery(self.reader, &writer.author(), 0, 1)
                .map_err(|_| Error::Storage)?
                .is_empty();
        Ok(step)
    }
}

impl Client<'_> {
    /// Run a signed sync turn including Mission and Forum attachments.
    /// Before posting, verify the exact local destination, winning version,
    /// placement, and live permission for each attachment in the page.
    /// A standalone file requires an explicit [Client::send_file] call.
    // spec[impl files.placement.by-kind]
    pub fn sync_attachments(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        http: &mut impl RelayHttp,
        now_ms: u64,
    ) -> Result<SyncStep> {
        let journal = JournalSync::for_upload(self, writer)?;
        self.origin_current(origin).ok_or(Error::Denied)?;
        journal.advance(http, now_ms, |items| {
            for (index, item) in items.iter().enumerate() {
                if item.field.blob_refs.is_empty() {
                    continue;
                }
                if item.field.table_name == "file" {
                    return Ok(index);
                }
                let reference = self.resolve(&item.field)?;
                let mut field = self.attachment_target(origin, reference.anchor())?;
                field.blob_refs.push(hex(reference.anchor.root));
                if reference.item != *item || field != item.field {
                    return Err(Error::Changed);
                }
            }
            Ok(items.len())
        })
    }
}
