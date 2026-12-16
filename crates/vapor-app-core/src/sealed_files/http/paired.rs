// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Open an account's admitted device history before handling a file. The
//! platform supplies its own keys, release policy, and trusted expectations.
//! Neither an HTTP response nor a saved file can supply those expectations.

use super::AuthenticatedHttp;
use crate::sealed_files::{
    Advertisement, Cache, Client, Delivery, Error, FileId, Origin, Policy, Result, StagedFile,
    sync::{JournalSync, SyncStep},
};
use vapor_store::{
    VaporStore,
    sealed::{DeviceKeys, HistoryGrant, PairedGroup, Pairing, Writer},
};

/// The durable pin and the account that authenticated it. A signed removal
/// takes effect even when this device can no longer open a session.
pub struct FileAccount<'a> {
    db: &'a VaporStore,
    origin: String,
    account: String,
    group: PairedGroup,
}

impl<'a> FileAccount<'a> {
    /// Use the last accepted head on restart. Only initial enrollment uses
    /// None. Install the history before asking the platform for the key.
    // spec[impl sync.sealed.companion-cutover]
    pub fn install(
        db: &'a VaporStore,
        trusted: Pairing<'_>,
        previous: Option<&str>,
        packets: &[&[u8]],
    ) -> Result<Self> {
        let group = db
            .install_sealed_group(trusted, previous, packets)
            .map_err(|_| Error::Denied)?;
        Ok(Self {
            db,
            origin: trusted.origin.to_owned(),
            account: trusted.account.to_owned(),
            group,
        })
    }

    /// Opening a local copy needs the device key and current device
    /// capabilities. A network credential is needed only for online work.
    pub fn open<'b>(
        &'b self,
        keys: &'b DeviceKeys,
        members: &'b [Advertisement],
        policy: &'b dyn Policy,
        cache: &'b Cache<'b>,
    ) -> Result<PairedFiles<'b>> {
        let writer = self
            .group
            .writer(keys, members)
            .map_err(|_| Error::Denied)?;
        let files = PairedFiles {
            account: self,
            writer,
            members,
            policy,
            cache,
        };
        files.current()?;
        Ok(files)
    }
}

/// A native file session. Online operations use the signed-in origin and
/// author from installation. The same local cache works without a network.
pub struct PairedFiles<'a> {
    account: &'a FileAccount<'a>,
    writer: Writer<'a>,
    members: &'a [Advertisement],
    policy: &'a dyn Policy,
    cache: &'a Cache<'a>,
}

impl PairedFiles<'_> {
    fn current(&self) -> Result<()> {
        let reader = self.writer.reader();
        if reader.legacy_ended()
            && self.policy.qualified(reader)
            && self.account.db.sealed_origin_matches(
                reader,
                &self.account.origin,
                &self.account.account,
            )
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    /// Recover a prior file epoch on an enrolled replacement. The signed
    /// grant names this recipient and the device that approved the transfer.
    pub fn install_history(&mut self, grant: &HistoryGrant) -> Result<()> {
        self.current()?;
        self.writer
            .install_history(grant)
            .map_err(|_| Error::Denied)
    }

    pub fn connect(&self, credential: &str) -> Result<AuthenticatedHttp<'_>> {
        self.current()?;
        AuthenticatedHttp::new(
            self.account.db,
            &self.account.origin,
            &self.account.account,
            credential,
            self.writer.reader(),
        )
    }

    /// Use this client for local status, offline reads, and verified downloads.
    pub fn client(&self) -> Result<Client<'_>> {
        self.current()?;
        Client::new(
            self.account.db,
            self.cache,
            self.writer.reader(),
            self.members,
            self.policy,
        )
    }

    /// Prepare one approved library file. Retain its opaque key across a
    /// restart to resume without creating a second journal entry.
    // spec[impl files.sync.only-vapor-files]
    pub fn stage(&self, origin: Origin<'_>, id: &FileId, now_ms: u64) -> Result<StagedFile> {
        self.client()?.stage_file(origin, &self.writer, id, now_ms)
    }

    /// Find the transfer to resume after a restart. An earlier journal
    /// entry must settle before a staged file can take its turn.
    pub fn next_upload(&self, origin: Origin<'_>) -> Result<Option<Delivery>> {
        let client = self.client()?;
        client.origin_current(origin).ok_or(Error::Denied)?;
        let pending = self
            .account
            .db
            .sealed_recovery(self.writer.reader(), &self.writer.author(), 0, 1)
            .map_err(|_| Error::Storage)?;
        if let Some(item) = pending.first() {
            if item.field.table_name != "file" {
                return Err(Error::Changed);
            }
            let anchor = client.retry_file(origin, &item.field.pk)?;
            return client.upload_status(origin, &anchor).map(Some);
        }

        // Unsigned stages share the cache with attachments. Page by root,
        // looking for the first approved file. Preserve a denial if there
        // are held stages and no approved file can resume.
        let mut after = None;
        let mut held = false;
        loop {
            let page = client.pending_after(after)?;
            if page.is_empty() {
                return if held { Err(Error::Denied) } else { Ok(None) };
            }
            for anchor in page {
                after = Some(anchor.root);
                match client.file_upload_status(origin, &anchor) {
                    Ok(Some(file)) => return Ok(Some(file)),
                    Ok(None) => continue,
                    Err(Error::Denied) => {
                        client.origin_current(origin).ok_or(Error::Denied)?;
                        held = true;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }

    /// Resume the selected transfer, including after a lost receipt.
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn send(
        &self,
        origin: Origin<'_>,
        key: &str,
        http: &mut AuthenticatedHttp<'_>,
        now_ms: u64,
    ) -> Result<Delivery> {
        let client = self.client()?;
        let anchor = client.retry_file(origin, key)?;
        client.send_file(origin, &self.writer, &anchor, http, now_ms)
    }

    /// Refresh the inbox without publishing any local edits.
    pub fn pull(&self, http: &mut AuthenticatedHttp<'_>, now_ms: u64) -> Result<SyncStep> {
        self.current()?;
        JournalSync::read_only(
            self.account.db,
            self.writer.reader(),
            self.policy,
            self.members,
        )?
        .step(http, now_ms)
    }

    /// Page through delivered file keys. This list requires no block downloads.
    pub fn delivered_after(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        self.current()?;
        self.account
            .db
            .sealed_files_after(self.writer.reader(), after, limit)
            .map(|page| page.into_iter().map(|item| item.field.pk).collect())
            .map_err(|_| Error::Invalid)
    }
}
