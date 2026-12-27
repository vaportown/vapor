// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A single named upgrade operation. A runner asks to start by signing
//! the immutable order. Its receipt covers that same order and the result.
//! The person pins the runner key independently at confirmation.

use super::*;
use ring::signature::{ED25519, UnparsedPublicKey};
use vapor_proto::work::UpgradeEdit;

const BAD: &str = "Check the runner signature and the current job.";

fn bytes<const N: usize>(text: &str) -> Result<[u8; N], String> {
    if text.len() != N * 2 || !text.is_ascii() {
        return Err(BAD.into());
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| BAD)?;
    }
    Ok(out)
}

impl Scope<'_> {
    // Only a new authorization generates an identity. Verify against the
    // revision the caller saw. The write checks that revision again.
    pub(super) fn upgrade(&self, record: &Record, change: &UpgradeEdit) -> Result<String, String> {
        use UpgradeEdit::*;
        let (proof, receipt) = match change {
            Propose { .. } | Authorize { .. } | Claim { .. } => {
                self.same_project(&record.owner, &record.project, true)?;
                if let Subject::Session(id) = &record.owner
                    && mission_of(&self.state.get_task(id).ok_or(FOLDER)?).is_some()
                {
                    return Err("Use the mission as owner for this worker’s upgrade.".into());
                }
                match change {
                    Authorize { .. } => {
                        if !matches!(self.actor, Actor::Person) {
                            return Err("Only the person can authorize a runner.".into());
                        }
                        let mut job = crate::local_auth::generate()
                            .map_err(|_| "Vapor could not assign a job ID.")?;
                        job.truncate(32);
                        return Ok(job);
                    }
                    Claim { signature } => (signature, None),
                    _ => return Ok(String::new()),
                }
            }
            Receipt {
                outcome,
                clone_id,
                signature,
            } => (signature, Some((*outcome, clone_id.as_str()))),
            Revoke | Inconclusive { .. } => return Ok(String::new()),
        };
        let key = &record.upgrade.as_deref().ok_or(BAD)?.public_key;
        let mut projected = record.clone();
        use sha2::{Digest, Sha256};
        projected.project = format!("{:x}", Sha256::digest(record.project.as_bytes()));
        let message = work::statement(&projected, receipt)?;
        UnparsedPublicKey::new(&ED25519, bytes::<32>(key)?)
            .verify(&message, &bytes::<64>(proof)?)
            .map_err(|_| BAD)?;
        Ok(String::new())
    }
}
