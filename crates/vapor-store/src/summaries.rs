// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Summaries of a session's chapters: who gets them, what they may cost, and a receipt for
//! each call. The tables have the names of the removed feature that had receipts first.

use super::VaporStore;
use super::sqlite_ffi::SqliteConn;

pub mod automatic;
pub mod digest;
