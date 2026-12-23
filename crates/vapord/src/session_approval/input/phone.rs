// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Input from a phone is gone, so none of these values can exist.
use super::*;

pub(super) enum Grant {}

impl Grant {
    pub(super) fn live(&self, _now: u64) -> bool {
        match *self {}
    }
    pub(super) fn keep(&mut self, _previous: &[String]) {
        match *self {}
    }
    pub(super) fn remember(&mut self, _send: &SendInput) {
        match *self {}
    }
    pub(super) fn claimed(&mut self, _claim: Option<&ClaimedInput>) {
        match *self {}
    }
    pub(super) fn queued(&self, _id: &str) -> Option<String> {
        match *self {}
    }
}

pub(super) enum Command {}

impl Command {
    pub(super) fn sending(&self) -> bool {
        match *self {}
    }
}

pub(super) struct Delivery(Verified);

pub(super) async fn manage(
    _state: DaemonState,
    _op: &str,
    _body: Bytes,
) -> Result<Response, Error> {
    Err(Error::NOT_FOUND)
}

pub(super) async fn delivery_check(
    _state: &DaemonState,
    _session: &str,
    _body: &Bytes,
) -> Option<Box<Delivery>> {
    None
}

impl Offer {
    pub(super) fn withdraw(&mut self, _db: &VaporStore, _now: u64) -> Result<(), Error> {
        Ok(())
    }

    /// No claimed turn can be waiting on a phone, so local input is never held.
    pub(super) fn checked_delivery(
        &self,
        _state: &DaemonState,
        _db: &VaporStore,
        _delivery: Option<&Delivery>,
        _now: u64,
    ) -> Option<bool> {
        Some(false)
    }

    pub(super) fn private_claim_valid(
        &self,
        _state: &DaemonState,
        _db: &VaporStore,
        _delivery: Option<&Delivery>,
        _turn: &ClaimedInput,
    ) -> bool {
        self.phone.is_none()
    }

    pub(super) fn phone_command(
        &mut self,
        _state: &DaemonState,
        _db: &VaporStore,
        _task: &TaskRecord,
        cmd: Command,
        _now: u64,
    ) -> Result<Response, Error> {
        match cmd {}
    }
}
