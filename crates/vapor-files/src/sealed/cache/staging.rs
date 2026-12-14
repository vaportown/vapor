// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A failed publication can leave up to a GiB on the origin. Keep the
//! addresses of unfinished writes separate from resumable, staged transfers.

use super::{
    Cache, Digest, Error, Object, ObjectDir, OptionalExtension, Result, hex, params, read_only,
};
use crate::sealed::{SYNC_BLOCK, crypto};
use std::io::{self, Read, Write};
use vapor_os::object_dir::{is_read_only, try_own};

const OPEN_BLOCKS: usize = 8;

pub(in crate::sealed) struct Attempt<'a> {
    cache: &'a Cache<'a>,
    dir: &'a ObjectDir,
    transfer: Digest,
    pending: bool,
}

impl Attempt<'_> {
    pub(in crate::sealed) fn write(&self, hash: Digest, object: &Object) -> Result<()> {
        // Exclusive creation establishes ownership before recording a name.
        // The directory lock hides partial writes until the manifest commits.
        let name = hex(&hash);
        let mut file = self.dir.create(name.as_ref())?;
        let result = (|| {
            self.cache.db.execute(
                "INSERT INTO sealed_file_staging(transfer,address) VALUES(?1,?2)",
                params![self.transfer, hash],
            )?;
            file.write_all(&object.bytes)?;
            read_only(&file)?;
            file.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = self.dir.discard(name.as_ref(), &file);
        }
        result
    }

    pub(in crate::sealed) fn committed(&mut self) {
        self.pending = false;
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.pending {
            // Preserve the original error. A failed cleanup retains the
            // addresses for the next open, including an uncertain COMMIT.
            let _ = self.cache.discard_staging(
                self.dir,
                self.transfer,
                (crate::DEFAULT_MAX_BYTES as usize).div_ceil(SYNC_BLOCK),
            );
        }
    }
}

impl Cache<'_> {
    pub(in crate::sealed) fn begin_staging<'a>(
        &'a self,
        dir: &'a ObjectDir,
        transfer: Digest,
    ) -> Result<Attempt<'a>> {
        if !self.db.is_autocommit() || dir.entries()?.iter().any(|name| name != ".write-lock") {
            return Err(Error::Storage);
        }
        Ok(Attempt {
            cache: self,
            dir,
            transfer,
            pending: true,
        })
    }

    pub(super) fn recover_staging(&self) -> Result<()> {
        if !self.db.is_autocommit() {
            return Err(Error::Storage);
        }
        let mut left = OPEN_BLOCKS;
        let after = self
            .db
            .query_row(
                "SELECT after_transfer FROM sealed_file_staging_scan WHERE id=1",
                [],
                |row| row.get::<_, Digest>(0),
            )
            .optional()?;
        let transfers = self
            .db
            .prepare(
                "SELECT DISTINCT transfer FROM sealed_file_staging
                 WHERE transfer>coalesce(?1,x'') ORDER BY transfer LIMIT ?2",
            )?
            .query_map(params![after, left as i64], |row| row.get::<_, Digest>(0))?
            .collect::<vapor_os::rusqlite::Result<Vec<_>>>()?;
        let mut next = None;
        for (index, &transfer) in transfers.iter().enumerate() {
            // This cursor controls scan order only. The lock, manifest, and
            // encrypted block digest decide whether to discard a file.
            next =
                (index + 1 < transfers.len() || transfers.len() == OPEN_BLOCKS).then_some(transfer);
            let Some(dir) = self.objects.child_existing(hex(&transfer).as_ref())? else {
                continue;
            };
            let file = match dir.read(".write-lock".as_ref()) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if try_own(&file)? {
                left -= self.discard_staging(&dir, transfer, left)?;
                if left == 0 {
                    break;
                }
            }
        }
        if let Some(transfer) = next {
            self.db.execute(
                "INSERT INTO sealed_file_staging_scan(id,after_transfer) VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET after_transfer=excluded.after_transfer",
                [transfer],
            )?;
        } else if after.is_some() {
            self.db
                .execute("DELETE FROM sealed_file_staging_scan WHERE id=1", [])?;
        }
        Ok(())
    }

    // spec[impl files.sync.encrypted-blocks+2]
    fn discard_staging(&self, dir: &ObjectDir, transfer: Digest, limit: usize) -> Result<usize> {
        // Recheck after acquiring the lock. Never infer abandonment from a
        // missing manifest alone, including after an interrupted restore.
        if !self.db.is_autocommit() {
            return Err(Error::Storage);
        }
        let addresses = self
            .db
            .prepare(
                "SELECT address FROM sealed_file_staging WHERE transfer=?1
                 AND NOT EXISTS(SELECT 1 FROM sealed_file_transfer WHERE transfer=?1)
                 ORDER BY address LIMIT ?2",
            )?
            .query_map(params![transfer, limit as i64], |row| {
                row.get::<_, Digest>(0)
            })?
            .collect::<vapor_os::rusqlite::Result<Vec<_>>>()?;
        let Some(last) = addresses.last() else {
            return Ok(0);
        };
        let cap = SYNC_BLOCK + crypto::OVERHEAD;
        for hash in &addresses {
            let name = hex(hash);
            let file = match dir.read(name.as_ref()) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if !is_read_only(&file)? || file.metadata()?.len() > cap as u64 {
                continue;
            }
            let mut bytes = Vec::new();
            (&file).take(cap as u64 + 1).read_to_end(&mut bytes)?;
            if crypto::sha256(&bytes) == *hash {
                dir.discard(name.as_ref(), &file)?;
            }
        }
        dir.sync()?;
        self.db.execute(
            "DELETE FROM sealed_file_staging WHERE transfer=?1 AND address<=?2",
            params![transfer, last],
        )?;
        Ok(addresses.len())
    }
}
