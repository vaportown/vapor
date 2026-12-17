// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Synthetic reducer traces for specs/rotation-replay.py. No provider or user data.
use vapor_core::{InPlaceRotation, RotationInput};
use vapor_proto::{
    AccountId, HandoffBundle, HostId, Lease, LeaseToken, ModelTier, ProviderKind, QueuedPrompt,
    SessionId,
};

fn lease(token: u64) -> Lease {
    Lease {
        token: LeaseToken(token),
        account_id: AccountId(format!("acct-{token}")),
        session_id: SessionId("s".into()),
        host_id: HostId("h".into()),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        acquired_at_secs: 100,
        expires_at_secs: 400,
    }
}

#[derive(Clone, Copy)]
enum Action {
    Limit,
    Grant,
    GrantAcrossProviders,
    Type,
    Admit,
    Timeout,
    Limited,
    Exhausted,
    Commit,
    Renewed,
    Recovered,
    Advanced,
    Queue(&'static str),
}

fn main() {
    use Action::*;
    let plans: &[(&str, &[Action])] = &[
        ("commit", &[Limit, Grant, Admit, Commit]),
        ("release", &[Limit, Grant, Type, Admit, Renewed]),
        ("retire", &[Limit, Grant, Admit, Renewed]),
        ("recovered", &[Limit, Grant, Admit, Recovered]),
        ("advanced", &[Limit, Grant, Admit, Advanced]),
        ("late_timeout", &[Limit, Grant, Admit, Timeout]),
        ("typed_timeout", &[Limit, Grant, Type, Timeout]),
        (
            "retry_commit",
            &[Limit, Grant, Timeout, GrantAcrossProviders, Admit, Commit],
        ),
        (
            "typed_then_exhausted",
            &[Limit, Grant, Admit, Type, Timeout, Exhausted],
        ),
        (
            "limit_then_typed",
            &[Limit, Grant, Limited, Grant, Type, Admit, Renewed],
        ),
        (
            "ordered",
            &[
                Limit,
                Grant,
                Queue("p1"),
                Type,
                Admit,
                Timeout,
                Queue("p2"),
                Queue("p1"),
                Grant,
                Admit,
                Commit,
            ],
        ),
    ];
    for &(name, actions) in plans {
        let mut rotation = InPlaceRotation::new(Some(lease(1)));
        let mut token = 1;
        let mut records = Vec::new();
        for (index, &action) in actions.iter().enumerate() {
            let now_secs = 100 + index as u64;
            let input = match action {
                Limit => RotationInput::LimitDetected {
                    now_secs,
                    watermark: None,
                    reason: "limit".into(),
                },
                Grant | GrantAcrossProviders => {
                    token += 1;
                    let mut replacement = lease(token);
                    if matches!(action, GrantAcrossProviders) {
                        replacement.provider = ProviderKind::Codex;
                    }
                    let current = rotation.active_lease().unwrap();
                    let handoff = HandoffBundle {
                        handoff_id: format!("id-{token}"),
                        session_id: replacement.session_id.clone(),
                        cwd: "/tmp".into(),
                        source_provider: current.provider,
                        source_account: current.account_id.clone(),
                        target_provider: replacement.provider,
                        target_account: replacement.account_id.clone(),
                        active_prompt: None,
                        recent_turns: vec![],
                        last_final_answer_index: None,
                        background_note: None,
                        redacted_screen_tail: String::new(),
                        staged_transcript_path: None,
                        watermark: None,
                        continuation_prompt: "resume".into(),
                    };

                    RotationInput::ReplacementLeased {
                        now_secs,
                        lease: replacement,
                        handoff,
                    }
                }
                Admit => RotationInput::ReplacementAdmitted { now_secs },
                Type => RotationInput::ReplacementUserTyped { now_secs },
                Timeout => RotationInput::ReplacementTimedOut { now_secs },
                Limited => RotationInput::ReplacementLimited {
                    now_secs,
                    reason: "limited".into(),
                },
                Exhausted => RotationInput::NoAccountAvailable {
                    now_secs,
                    reason: "none".into(),
                },
                Commit | Renewed | Advanced | Recovered => RotationInput::OriginalCheckResult {
                    now_secs,
                    still_limited: !matches!(action, Recovered),
                    transcript_advanced: matches!(action, Advanced),
                    quota_renewed: matches!(action, Renewed),
                },
                Queue(id) => RotationInput::UserQueuedPrompt {
                    prompt: QueuedPrompt {
                        id: id.into(),
                        text: format!("message at {now_secs}"),
                        has_images: false,
                        queued_at_secs: now_secs,
                    },
                },
            };
            records.push(rotation.observe(input));
        }
        assert_eq!(rotation.step_count() as usize, actions.len());
        println!("{}", serde_json::to_string(&(name, records)).unwrap());
    }
}
