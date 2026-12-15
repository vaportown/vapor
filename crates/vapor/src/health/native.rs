// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Reuse the existing lease and unique child writer check. This reader
//! never scans directories, launches a provider, or waits on the PTY.

use crate::trail::NativeSource;
use std::path::PathBuf;
use vapor_proto::{LeaseToken, ProviderKind, TrailLeaseBinding};
use vapor_providers::codex_timing::CodexTiming;
use vapor_store::local_health::{Interval, Permit, Sample, Scope};

pub(crate) struct NativeTiming {
    permit: Permit,
    launch: Option<(LeaseToken, String)>,
    source: Option<(LeaseToken, String)>,
    cursor: CodexTiming,
}

impl NativeTiming {
    pub(crate) fn new(permit: Permit, launch: Option<(LeaseToken, String)>) -> Self {
        Self {
            permit,
            launch,
            source: None,
            cursor: CodexTiming::default(),
        }
    }

    // spec[impl health.measurement.content]
    pub(crate) fn accepts(&self, provider: ProviderKind) -> bool {
        provider == ProviderKind::Codex && self.permit.active()
    }

    pub(crate) fn sample(
        &mut self,
        token: LeaseToken,
        binding: &TrailLeaseBinding,
        source: &NativeSource,
        receipt: &(String, PathBuf),
        now: u64,
    ) {
        if !self.accepts(source.kind)
            || binding.provider != source.kind
            || source.profile_key != binding.profile_key
        {
            return;
        }
        let (id, path) = receipt;
        // A later writer or lease might also start from an empty rollout.
        // It cannot establish latency for the original prompt.
        if self
            .launch
            .as_ref()
            .is_some_and(|(initial, _)| *initial != token)
            || source.explicit_id.is_some()
            || self.source.as_ref().is_some_and(|(_, name)| name != id)
        {
            self.launch = None;
        }
        let Ok(root) = source.profile.canonicalize() else {
            return;
        };
        let Ok(rel) = path.strip_prefix(&root) else {
            return;
        };
        if !rel.starts_with("sessions") {
            return;
        }
        let Ok(mut file) = vapor_os::private_file::open_regular_below(&root, rel) else {
            return;
        };
        if self
            .source
            .as_ref()
            .is_none_or(|(old, name)| *old != token || name != id)
        {
            self.cursor = CodexTiming::default();
            self.source = Some((token, id.clone()));
        }
        let Ok(turns) = self
            .cursor
            .sample(&mut file, id, &source.cwd, binding.acquired_at, now)
        else {
            self.cursor = CodexTiming::default();
            self.launch = None;
            return;
        };
        for timing in turns {
            let launch = self.launch.take();
            let scope = Scope {
                session: Some(&binding.session_id.0),
                harness: Some(&source.harness),
                model: timing.model.as_deref(),
                client: timing.version.as_deref(),
                ..Scope::default()
            };
            let operation = format!("{id}/{}", timing.turn);
            if timing.first_token_ms.is_some() || timing.codex_review {
                self.permit.record_codex_turn(
                    scope,
                    &operation,
                    timing.first_token_ms,
                    launch.as_ref().zip(timing.first_output_window).map(
                        |((_, task), (lower, upper))| (task.as_str(), Interval { lower, upper }),
                    ),
                    timing.codex_review,
                );
            }
            if let Some(output) = timing.output {
                self.permit.record(
                    scope,
                    Sample::Generation {
                        output_tokens: output.tokens,
                        generation_ms: output.elapsed_ms,
                        clock: timing.clock.map(|c| vapor_store::local_health::TurnClock {
                            tool_ms: c.tool_ms,
                            overlap_ms: c.overlap_ms,
                            turn_ms: c.turn_ms,
                        }),
                    },
                    Some(&operation),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_store::local_health::Development;

    // spec[verify health.measurement.content]
    // spec[verify health.sample.evidence]
    #[test]
    fn native_timing_is_private_scoped_lease_bounded_and_never_crosses_opt_out() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let health = Development::in_state(&profile);
        health.configure(true).unwrap();
        let mut reader = NativeTiming::new(
            health.permit().unwrap(),
            Some((LeaseToken(1), "task".to_owned())),
        );
        let session = "wrapper-one";
        let source = NativeSource {
            profile_key: "profile".into(),
            profile: profile.clone(),
            harness: "codex:a".into(),
            pid: 13,
            bin: "mock".into(),
            cwd: "/work".into(),
            kind: ProviderKind::Codex,
            explicit_id: None,
            mission_run_id: None,
        };
        let mut binding = TrailLeaseBinding {
            provider: source.kind,
            session_id: vapor_proto::SessionId(session.into()),
            profile_key: "profile".into(),
            daemon_host: vapor_proto::HostId("host".into()),
            account: "a".repeat(64),
            acquired_at: 101,
            observed_at: 104,
        };
        std::fs::create_dir(profile.join("sessions")).unwrap();
        let path = profile.join("sessions/rollout-one.jsonl");
        let records = r#"{"type":"session_meta","payload":{"id":"one","model_provider":"openai","source":"cli","cli_version":"1.3.5","cwd":"/work"}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":100}}
{"type":"event_msg","payload":{"type":"raw_response_completed","response_id":"r-1","guardian":{"model":"private-review-model","parent_turn_id":"t1"}}}
{"type":"event_msg","payload":{"type":"raw_response_completed","response_id":"r-2","guardian":{"model":"private-review-model","parent_turn_id":"t1","incomplete_error":true}}}
{"type":"turn_context","payload":{"turn_id":"t1","model":"local-model"}}
{"timestamp":"1970-01-01T00:01:40.900Z","type":"response_item","payload":{"type":"function_call","name":"private program","call_id":"private-handle","arguments":"private arguments"}}
{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","thread_id":"one","item":{"type":"AgentMessage","id":"a","content":[{"text":"private message"}]},"started_at_ms":100650,"completed_at_ms":101450,"content_token_count":40}}
{"timestamp":"1970-01-01T00:01:41.600Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"other"}}
{"timestamp":"1970-01-01T00:01:41.900Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"other"}}
{"timestamp":"1970-01-01T00:01:42.100Z","type":"response_item","payload":{"type":"function_call_output","call_id":"private-handle","output":"private result"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","started_at":100,"completed_at":102,"duration_ms":2350,"time_to_first_token_ms":480,"last_agent_message":"private response"}}
"#;
        std::fs::write(&path, records).unwrap();
        let receipt = ("one".to_string(), path.clone());
        reader.sample(LeaseToken(1), &binding, &source, &receipt, 104);
        assert_eq!(
            health
                .report(Scope::default())
                .unwrap()
                .current
                .observations,
            0
        );
        binding.acquired_at = 99;
        reader.sample(LeaseToken(2), &binding, &source, &receipt, 104);
        assert!(reader.launch.is_none());
        // A reader restarting on the same lease must also deduplicate.
        let mut other = NativeTiming::new(health.permit().unwrap(), None);
        other.sample(LeaseToken(2), &binding, &source, &receipt, 104);
        let filter = Scope {
            session: Some(session),
            harness: Some("codex:a"),
            model: Some("local-model"),
            client: Some("1.3.5"),
            mission: None,
        };
        let report = health.report(filter).unwrap();
        assert_eq!(report.current.observations, 2);
        assert_eq!(report.current.output.first_token_ms.p50, Some(480));
        assert_eq!(report.current.output.tokens_per_second.p50, Some(50));
        let measured = serde_json::to_value(&report.current).unwrap();
        // Two reviewer responses in a turn prove activity, not two approvals or a verdict.
        assert_eq!(measured["approvals"]["codex_review_turns"], 1);
        assert_eq!(measured["approvals"]["auto"], 0);
        assert!(!measured.to_string().contains("private-review-model"));
        assert_eq!(
            measured["output"]["codex_turns"],
            serde_json::json!({
                "count":1, "tool_only_ms":650, "message_only_ms":250,
                "overlap_ms":550, "other_ms":900
            })
        );
        // These are completed turns. They never become wrapper work observations.
        assert_eq!(measured["work"]["tool_ms"], 0);
        assert_eq!(
            report.current.output.effective_api_tokens_per_second.p50,
            None
        );
        assert_eq!(
            health
                .report(Scope {
                    client: Some("1.3.4"),
                    ..filter
                })
                .unwrap()
                .current
                .observations,
            0
        );
        // Independently verify the native reader, CLI handoff, and local
        // database join for a fresh client on the very first lease.
        let fresh = ("two".to_owned(), profile.join("sessions/rollout-two.jsonl"));
        std::fs::write(&fresh.1, records.replace("\"one\"", "\"two\"")).unwrap();
        let permit = health.permit().unwrap();
        let mut client =
            NativeTiming::new(permit.clone(), Some((LeaseToken(3), "fresh".to_owned())));
        client.sample(LeaseToken(3), &binding, &source, &fresh, 104);
        for task in ["task", "fresh"] {
            permit.record(
                Scope {
                    model: None,
                    client: None,
                    ..filter
                },
                vapor_store::local_health::Sample::Dispatch {
                    outcome: vapor_store::local_health::DispatchOutcome::Attached,
                    received_at_ms: Some(99_700),
                    wrapper_ms: Some(290),
                    admission_ms: None,
                    pane_ms: None,
                    client_to_host_ms: None,
                    first_model_output_ms: None,
                },
                Some(task),
            );
        }
        let report = health.report(Scope::default()).unwrap();
        let d = &report.current.dispatches;
        assert_eq!((d.output, d.attached), (1, 1));
        assert_eq!(d.first_model_output_lower_ms.p50, Some(780));
        assert_eq!(d.first_model_output_upper_ms.p50, Some(1429));
        let output = serde_json::to_string(&report).unwrap();
        for forbidden in [
            "private program",
            "private arguments",
            "private-handle",
            "private result",
            "private response",
            "private message",
            session,
            "local-model",
            "codex:a",
            "1.3.5",
            "/work",
        ] {
            assert!(!output.contains(forbidden));
        }
        // Inspect only the synthetic Health directory, including any SQLite journal.
        for file in std::fs::read_dir(profile.join("health")).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(b"private".len()).any(|w| w == b"private"));
        }
        health.configure(false).unwrap();
        health.configure(true).unwrap();
        reader.sample(LeaseToken(3), &binding, &source, &receipt, 104);
        assert_eq!(
            health
                .report(Scope::default())
                .unwrap()
                .current
                .observations,
            0
        );
        assert_eq!(reader.source.unwrap().0, LeaseToken(2));
    }
}
