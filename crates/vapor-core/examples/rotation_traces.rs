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
    Check(bool, bool, bool),
    Queue(&'static str),
}

fn step(word: &str) -> Option<Action> {
    use Action::*;
    Some(match word {
        "limit" => Limit,
        "grant" => Grant,
        "cross" => GrantAcrossProviders,
        "type" => Type,
        "admit" => Admit,
        "timeout" => Timeout,
        "limited" => Limited,
        "exhausted" => Exhausted,
        "p1" => Queue("p1"),
        "p2" => Queue("p2"),
        flags => match flags.as_bytes() {
            [a @ b'0'..=b'1', b @ b'0'..=b'1', c @ b'0'..=b'1'] => {
                Check(*a == b'1', *b == b'1', *c == b'1')
            }
            _ => return None,
        },
    })
}

// spec[verify session.rotation.at-limit]
// spec[verify session.switch.no-stale-stop]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use Action::*;
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        if arg != "--plans" || args.next().is_some() {
            return Err("usage: rotation_traces [--plans]".into());
        }
        let mut lines = std::io::stdin().lines().peekable();
        if lines.peek().is_none() {
            return Err("expected a rotation plan on standard input".into());
        }
        for (index, line) in lines.enumerate() {
            let line = line?;
            let actions = line
                .split_whitespace()
                .map(step)
                .collect::<Option<Vec<_>>>()
                .filter(|plan| !plan.is_empty())
                .ok_or_else(|| format!("invalid rotation plan on line {}", index + 1))?;
            record(&line, &actions);
        }
        return Ok(());
    }
    const COMMIT: Action = Check(true, false, false);
    const RENEWED: Action = Check(true, false, true);
    let plans: &[(&str, &[Action])] = &[
        ("commit", &[Limit, Grant, Admit, COMMIT]),
        ("release", &[Limit, Grant, Type, Admit, RENEWED]),
        ("retire", &[Limit, Grant, Admit, RENEWED]),
        (
            "recovered",
            &[Limit, Grant, Admit, Check(false, false, false)],
        ),
        (
            "recovered_advanced",
            &[Limit, Grant, Admit, Check(false, true, false)],
        ),
        ("advanced", &[Limit, Grant, Admit, Check(true, true, false)]),
        ("late_timeout", &[Limit, Grant, Admit, Timeout]),
        ("typed_timeout", &[Limit, Grant, Type, Timeout]),
        (
            "retry_commit",
            &[Limit, Grant, Timeout, GrantAcrossProviders, Admit, COMMIT],
        ),
        (
            "typed_then_exhausted",
            &[Limit, Grant, Admit, Type, Timeout, Exhausted],
        ),
        (
            "limit_then_typed",
            &[Limit, Grant, Limited, Grant, Type, Admit, RENEWED],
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
                COMMIT,
            ],
        ),
    ];
    for &(name, actions) in plans {
        record(name, actions);
    }
    Ok(())
}

fn record(name: &str, actions: &[Action]) {
    use Action::*;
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
            Check(still_limited, transcript_advanced, quota_renewed) => {
                RotationInput::OriginalCheckResult {
                    now_secs,
                    still_limited,
                    transcript_advanced,
                    quota_renewed,
                }
            }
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
