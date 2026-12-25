// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How the screen reaches the daemon.

use std::sync::mpsc::Sender;
use vapor_proto::home::{HomeEvent, HomeReply, HomeRequest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromDaemon {
    Event(HomeEvent),
    /// The daemon doesn't answer. Another event means it is back.
    Offline {
        /// Why, for the person.
        words: String,
        /// Nobody but the person can change that.
        stuck: bool,
    },
    /// The answer to the request with this number.
    Reply(u64, HomeReply),
    /// Vapor was updated, so this screen must start again to read the feed.
    Restart,
}

/// `crates/vapor` provides the real one. Tests provide a fake.
pub trait Link: Send + Sync {
    /// Opens the feed and sends each event to `into`, until `into` closes. It reconnects by
    /// itself and returns at once.
    fn listen(&self, into: Sender<FromDaemon>);
    /// Sends one request and returns at once. The reply arrives in `into`.
    fn ask(&self, number: u64, request: HomeRequest, into: Sender<FromDaemon>);
}
