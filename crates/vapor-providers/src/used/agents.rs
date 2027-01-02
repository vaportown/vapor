// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which helpers are working, from the lines already read for usage. The cursor
//! remembers only short IDs and times, never what the agents said.

use super::{CALLS, Words, Writer, id};
use crate::claude::BackgroundTracker;
use crate::completed_turn::agy_agent;
use crate::interrupted::record_ms;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A start, sign of life or end. The same helper can appear in several files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: u64,
    pub at_ms: u64,
    pub running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Tracker {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) latest: Vec<Agent>,
    /// Only an interaction that answers one of these calls wakes a Codex agent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    calls: Vec<u64>,
    /// Remember checking the header even for a parent or a side chat.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) checked_header: bool,
    /// A helper's own rollout may start with a copy of its parent's earlier turns.
    #[serde(skip_serializing_if = "Option::is_none")]
    child_since: Option<u64>,
    /// A completion or cancellation can arrive after the next turn starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<u64>,
}

impl Tracker {
    pub(super) fn empty(&self) -> bool {
        !self.checked_header
            && self.latest.is_empty()
            && self.calls.is_empty()
            && self.child_since.is_none()
            && self.turn.is_none()
    }

    fn note(&mut self, writer: Writer, name: &str, at_ms: u64, running: bool) {
        if name.is_empty() {
            return;
        }
        let id = id(writer.client(), name);
        if let Some(i) = self.latest.iter().position(|a| a.id == id) {
            if self.latest[i].at_ms > at_ms {
                return;
            }
            self.latest.remove(i);
        }
        if self.latest.len() >= CALLS {
            self.latest.remove(0);
        }
        self.latest.push(Agent { id, at_ms, running });
    }

    pub(super) fn observe(&mut self, writer: Writer, own: &str, line: &[u8]) {
        static CLAUDE: Words = Words::new(&[
            "agentId",
            "resumedAgentId",
            "taskId",
            "task_id",
            "<task-notification>",
        ]);
        static CODEX: Words = Words::new(&[
            "session_meta",
            "SubAgentActivity",
            "CollabAgentToolCall",
            "followup_task",
            "spawn_agent",
            "task_started",
            "turn_started",
            "turn_aborted",
            "task_aborted",
        ]);
        static AGY: Words = Words::new(&["Created the following subagent", " sender="]);
        static CHILD: Words = Words::new(&["task_complete", "turn_complete", "token_usage_record"]);
        let words = match writer {
            Writer::ClaudeCalls | Writer::Grok => return,
            Writer::Claude => &CLAUDE,
            Writer::Codex => &CODEX,
            Writer::Antigravity => &AGY,
        };
        let relevant = words.matches(line) || (self.child_since.is_some() && CHILD.matches(line));
        if !relevant {
            return;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            return;
        };
        let Ok(row) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let stamp = if writer == Writer::Antigravity {
            "created_at"
        } else {
            "timestamp"
        };
        let Some(at) = record_ms(&row[stamp]) else {
            return;
        };
        match writer {
            Writer::ClaudeCalls | Writer::Grok => {}
            Writer::Claude => self.claude(&row, at),
            Writer::Codex => self.codex(&row, own, at),
            Writer::Antigravity => {
                if let Some((agent, running)) = agy_agent(&row) {
                    self.note(writer, agent, at, running);
                }
            }
        }
    }

    fn claude(&mut self, row: &Value, at: u64) {
        if row["type"] == "assistant"
            && row["isSidechain"] == true
            && let Some(agent) = row["agentId"].as_str()
        {
            let ended = matches!(
                row["message"]["stop_reason"].as_str(),
                Some("end_turn" | "stop_sequence")
            );
            self.note(Writer::Claude, agent, at, !ended);
        }
        let result = &row["toolUseResult"];
        if let Some(agent) = result["resumedAgentId"].as_str() {
            self.note(Writer::Claude, agent, at, true);
        } else if let Some(agent) = result["agentId"].as_str()
            && result["status"] == "async_launched"
            && !self
                .latest
                .iter()
                .any(|a| !a.running && a.id == id("claude", agent))
        {
            // A short job can end before Claude records its launch.
            self.note(Writer::Claude, agent, at, true);
        }
        let mut notices = BackgroundTracker::default();
        notices.observe(row);
        for agent in notices.ended() {
            self.note(Writer::Claude, agent, at, false);
        }
    }

    pub(super) fn codex_header(&mut self, row: &Value, own: &str) {
        let payload = &row["payload"];
        if row["type"] == "session_meta"
            && payload["id"] == own
            && payload["thread_source"] != "tui_side_chat"
            && payload["parent_thread_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && let Some(at) = record_ms(&row["timestamp"])
        {
            self.child_since = Some(at);
        }
    }

    fn codex(&mut self, row: &Value, own: &str, at: u64) {
        self.codex_header(row, own);
        if self.child_since.is_some_and(|since| at < since) {
            return;
        }
        let payload = &row["payload"];
        let turn = || {
            payload["turn_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(|name| id("codex", name))
        };
        match (row["type"].as_str(), payload["type"].as_str()) {
            (Some("event_msg"), Some("task_started" | "turn_started")) => {
                self.turn = turn();
                if self.child_since.is_some() {
                    self.note(Writer::Codex, own, at, true);
                }
            }
            (Some("token_usage_record"), _)
                if self.child_since.is_some() && payload["thread_id"] == own =>
            {
                self.note(Writer::Codex, own, at, true);
            }
            (
                Some("event_msg"),
                Some("task_complete" | "turn_complete" | "task_aborted" | "turn_aborted"),
            ) if self
                .turn
                .zip(turn())
                .is_some_and(|(active, closing)| active != closing) => {}
            (Some("event_msg"), Some("task_complete" | "turn_complete"))
                if self.child_since.is_some() =>
            {
                self.note(Writer::Codex, own, at, false);
            }
            (Some("event_msg"), Some("turn_aborted" | "task_aborted")) => {
                self.calls.clear();
                if self.child_since.is_some() {
                    self.note(Writer::Codex, own, at, false);
                }
                for agent in &mut self.latest {
                    if agent.running && agent.at_ms <= at {
                        agent.at_ms = at;
                        agent.running = false;
                    }
                }
            }
            (Some("response_item"), Some("function_call"))
                if matches!(
                    payload["name"].as_str(),
                    Some("followup_task" | "spawn_agent")
                ) =>
            {
                if let Some(call) = payload["call_id"].as_str().filter(|s| !s.is_empty()) {
                    if self.calls.len() >= CALLS {
                        self.calls.remove(0);
                    }
                    self.calls.push(id("codex", call));
                }
            }
            (Some("event_msg"), Some("item_completed")) => self.item(&payload["item"], own, at),
            _ => {}
        }
    }

    fn item(&mut self, item: &Value, own: &str, at: u64) {
        if item["type"] == "SubAgentActivity"
            && let Some(thread) = item["agent_thread_id"].as_str().filter(|s| *s != own)
        {
            let call = item["id"].as_str().map(|s| id("codex", s));
            let woke = call.is_some_and(|call| {
                let Some(i) = self.calls.iter().position(|&x| x == call) else {
                    return false;
                };
                self.calls.swap_remove(i);
                true
            });
            let running = match item["kind"].as_str() {
                Some("started") => true,
                Some("completed") => false,
                Some("interacted") if woke => true,
                _ => return,
            };
            self.note(Writer::Codex, thread, at, running);
        } else if item["type"] == "CollabAgentToolCall"
            && let Some(states) = item["agents_states"].as_object()
        {
            for (thread, state) in states {
                let running = match state["status"].as_str() {
                    Some("running" | "pending_init") => true,
                    Some("completed" | "failed" | "shutdown") => false,
                    _ => continue,
                };
                if thread != own {
                    self.note(Writer::Codex, thread, at, running);
                }
            }
        }
    }
}
