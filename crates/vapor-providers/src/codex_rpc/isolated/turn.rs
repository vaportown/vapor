// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Accept one complete turn. A tool, a second answer, an uncorrelated frame
//! or a different final transcript invalidates the result.
use super::{INVALID, Value};

pub(super) struct Receipt<'a> {
    thread: &'a str,
    turn: String,
    started: bool,
    user: bool,
    active: Option<(String, String)>,
    answer: Option<(String, String)>,
    usage: Option<Value>,
}

fn valid_start(turn: &Value) -> Option<&str> {
    (turn["status"] == "inProgress"
        && turn["error"].is_null()
        && turn["items"].as_array()?.is_empty())
    .then_some(turn["id"].as_str()?)
    .filter(|id| !id.is_empty() && id.len() <= 128)
}

impl<'a> Receipt<'a> {
    pub(super) fn start(thread: &'a str, turn: &Value) -> Option<Self> {
        Some(Self {
            thread,
            turn: valid_start(turn)?.to_owned(),
            started: false,
            user: false,
            active: None,
            answer: None,
            usage: None,
        })
    }

    pub(super) fn consume(&mut self, msg: &Value) -> Result<Option<(String, Value)>, &'static str> {
        let p = &msg["params"];
        let name = msg["method"].as_str().ok_or(INVALID)?;
        if msg.get("id").is_some()
            || msg.get("result").is_some()
            || !p["error"].is_null()
            || p.get("turnId").is_some_and(|id| id != &self.turn)
            || p.get("threadId").is_some_and(|id| id != self.thread)
        {
            return Err(INVALID);
        }
        if name == "account/rateLimits/updated" && p["rateLimits"].is_object() {
            return Ok(None);
        }
        if p["threadId"] != self.thread {
            return Err(INVALID);
        }
        match name {
            "thread/status/changed"
                if p["status"]["type"] == "idle"
                    || (p["status"]["type"] == "active"
                        && p["status"]["activeFlags"]
                            .as_array()
                            .is_some_and(Vec::is_empty)) => {}
            "turn/started"
                if !self.started && valid_start(&p["turn"]) == Some(self.turn.as_str()) =>
            {
                self.started = true
            }
            _ if !self.started => return Err(INVALID),
            "turn/completed" => return self.finish(&p["turn"]).map(Some).ok_or(INVALID),
            _ if p["turnId"] != self.turn => return Err(INVALID),
            "item/started" if self.active.is_none() && self.answer.is_none() => {
                let item = &p["item"];
                let kind = item["type"].as_str().ok_or(INVALID)?;
                let id = item["id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                    .ok_or(INVALID)?;
                if !matches!(
                    (self.user, kind),
                    (false, "userMessage") | (true, "reasoning" | "agentMessage")
                ) {
                    return Err(INVALID);
                }
                self.active = Some((kind.to_owned(), id.to_owned()));
            }
            "item/completed" => {
                let (kind, id) = self.active.take().ok_or(INVALID)?;
                let item = &p["item"];
                if item["id"] != id || item["type"] != kind || !item["error"].is_null() {
                    return Err(INVALID);
                }
                match kind.as_str() {
                    "userMessage" => self.user = true,
                    "agentMessage" => {
                        self.answer = Some((id, item["text"].as_str().ok_or(INVALID)?.to_owned()))
                    }
                    _ => {}
                }
            }
            "item/agentMessage/delta" if self.delta(p, "agentMessage") => {}
            "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded"
            | "item/reasoning/textDelta"
                if self.delta(p, "reasoning") => {}
            "thread/tokenUsage/updated" if self.answer.is_some() && self.usage.is_none() => {
                let counts = &p["tokenUsage"];
                if !counts["last"].is_object() || counts["total"] != counts["last"] {
                    return Err(INVALID);
                }
                self.usage = Some(counts["last"].clone());
            }
            _ => return Err(INVALID),
        }
        Ok(None)
    }

    fn delta(&self, params: &Value, kind: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(k, id)| k == kind && params["itemId"] == *id)
    }

    fn finish(&mut self, turn: &Value) -> Option<(String, Value)> {
        let (id, text) = self.answer.take()?;
        let mut answers = 0;
        for item in turn["items"].as_array()? {
            match item["type"].as_str()? {
                "reasoning" | "userMessage" => {}
                "agentMessage" if item["id"] == id && item["text"] == text => answers += 1,
                _ => return None,
            }
        }
        (self.active.is_none()
            && turn["id"] == self.turn
            && answers == 1
            && turn["status"] == "completed"
            && turn["error"].is_null())
        .then_some((text, self.usage.take()?))
    }
}
