// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bounded sliding-window detector for repeated tool-call loops.
//!
//! Normalizes each tool call's name, JSON or text arguments, and result
//! status/digest into a deterministic 128-bit signature, then tracks exact
//! counts within a fixed-capacity sliding window.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default number of recent steps retained in the sliding window.
pub const DEFAULT_LOOP_WINDOW_SIZE: usize = 10;

/// Default maximum allowed occurrences of one signature within the window
/// before loop detection triggers on the next repeat (`max_repeats + 1`).
pub const DEFAULT_LOOP_MAX_REPEATS: usize = 5;

const FNV1A_128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// Validation error returned when constructing a [`LoopDetectPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopDetectPolicyError {
    /// `max_repeats` must be at least 1 so a single call is not flagged as a loop.
    ZeroMaxRepeats,
    /// `window_size` must exceed `max_repeats` so `max_repeats + 1` repeats can fit in the window.
    WindowTooSmall {
        window_size: usize,
        max_repeats: usize,
    },
}

impl fmt::Display for LoopDetectPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroMaxRepeats => write!(f, "max_repeats must be at least 1"),
            Self::WindowTooSmall {
                window_size,
                max_repeats,
            } => write!(
                f,
                "window_size ({window_size}) must be greater than max_repeats ({max_repeats})"
            ),
        }
    }
}

impl std::error::Error for LoopDetectPolicyError {}

#[derive(Debug, Deserialize)]
struct RawLoopDetectPolicy {
    window_size: usize,
    max_repeats: usize,
}

/// Validated sliding-window policy for [`LoopDetector`].
///
/// Guarantees `max_repeats >= 1` and `window_size >= max_repeats + 1` so the
/// trigger threshold is always reachable inside the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawLoopDetectPolicy")]
pub struct LoopDetectPolicy {
    window_size: usize,
    max_repeats: usize,
}

impl LoopDetectPolicy {
    /// Constructs a validated policy.
    ///
    /// Returns [`LoopDetectPolicyError`] if `max_repeats == 0` or if
    /// `window_size <= max_repeats`.
    pub const fn new(
        window_size: usize,
        max_repeats: usize,
    ) -> Result<Self, LoopDetectPolicyError> {
        if max_repeats == 0 {
            return Err(LoopDetectPolicyError::ZeroMaxRepeats);
        }
        match max_repeats.checked_add(1) {
            Some(min_window) if window_size >= min_window => Ok(Self {
                window_size,
                max_repeats,
            }),
            _ => Err(LoopDetectPolicyError::WindowTooSmall {
                window_size,
                max_repeats,
            }),
        }
    }

    /// Maximum number of recent steps retained in the sliding window.
    #[must_use]
    pub const fn window_size(&self) -> usize {
        self.window_size
    }

    /// Maximum occurrences of a signature permitted before triggering.
    #[must_use]
    pub const fn max_repeats(&self) -> usize {
        self.max_repeats
    }

    /// Exact in-window count at which loop detection triggers (`max_repeats + 1`).
    #[must_use]
    pub const fn trigger_threshold(&self) -> usize {
        self.max_repeats + 1
    }
}

impl Default for LoopDetectPolicy {
    fn default() -> Self {
        Self {
            window_size: DEFAULT_LOOP_WINDOW_SIZE,
            max_repeats: DEFAULT_LOOP_MAX_REPEATS,
        }
    }
}

impl TryFrom<RawLoopDetectPolicy> for LoopDetectPolicy {
    type Error = LoopDetectPolicyError;

    fn try_from(raw: RawLoopDetectPolicy) -> Result<Self, Self::Error> {
        Self::new(raw.window_size, raw.max_repeats)
    }
}

/// Outcome category for a tool call recorded by [`LoopDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultStatus {
    Ok,
    Error,
    TimedOut,
    Cancelled,
}

impl ToolResultStatus {
    /// Stable lowercase token used during signature hashing.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One normalized tool-call step pairing tool name, arguments, and result digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallStep {
    pub tool_name: String,
    pub arguments: String,
    pub result_status: ToolResultStatus,
    pub result_digest: String,
}

impl ToolCallStep {
    /// Creates a tool-call step record.
    #[must_use]
    pub fn new(
        tool_name: impl Into<String>,
        arguments: impl Into<String>,
        result_status: ToolResultStatus,
        result_digest: impl Into<String>,
    ) -> Self {
        Self {
            tool_name: tool_name.into(),
            arguments: arguments.into(),
            result_status,
            result_digest: result_digest.into(),
        }
    }

    /// Computes the deterministic normalized signature for this step.
    #[must_use]
    pub fn signature(&self) -> StepSignature {
        StepSignature::from_step(self)
    }
}

/// Deterministic 128-bit digest of a normalized tool-call step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StepSignature(u128);

impl StepSignature {
    /// Computes a deterministic signature for a single tool-call step.
    #[must_use]
    pub fn from_step(step: &ToolCallStep) -> Self {
        Self::from_calls(std::slice::from_ref(step))
    }

    /// Computes a deterministic signature for an ordered batch of tool calls
    /// executed within one agent step.
    #[must_use]
    pub fn from_calls(calls: &[ToolCallStep]) -> Self {
        let mut hasher = Fnv1a128::new();
        hasher.write_len_prefixed_u64(calls.len() as u64);
        for call in calls {
            hasher.write_field(call.tool_name.trim().as_bytes());
            let normalized_args = normalize_arguments(&call.arguments);
            hasher.write_field(normalized_args.as_bytes());
            hasher.write_field(call.result_status.as_str().as_bytes());
            hasher.write_field(call.result_digest.trim().as_bytes());
        }
        Self(hasher.finish())
    }

    /// Returns the raw 128-bit digest value.
    #[must_use]
    pub const fn as_u128(self) -> u128 {
        self.0
    }
}

impl fmt::Display for StepSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// Result of recording a step in [`LoopDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopDetection {
    /// Whether the signature count exceeded `max_repeats` inside the sliding window.
    pub detected: bool,
    /// Signature of the recorded step.
    pub signature: StepSignature,
    /// Number of times `signature` now appears in the sliding window.
    pub signature_count: usize,
    /// Number of steps currently retained in the sliding window.
    pub window_len: usize,
    /// Configured maximum sliding window capacity.
    pub window_capacity: usize,
    /// Configured maximum repeats allowed before triggering at `max_repeats + 1`.
    pub max_repeats: usize,
}

impl LoopDetection {
    /// Returns `true` when the recorded step triggered loop detection.
    #[must_use]
    pub const fn is_loop(&self) -> bool {
        self.detected
    }
}

/// Bounded sliding-window detector for repeating tool-call patterns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopDetector {
    policy: LoopDetectPolicy,
    window: VecDeque<StepSignature>,
    counts: BTreeMap<StepSignature, usize>,
}

impl LoopDetector {
    /// Creates a new detector with the supplied validated policy.
    #[must_use]
    pub fn new(policy: LoopDetectPolicy) -> Self {
        Self {
            policy,
            window: VecDeque::with_capacity(policy.window_size()),
            counts: BTreeMap::new(),
        }
    }

    /// Creates a new detector using [`DEFAULT_LOOP_WINDOW_SIZE`] and
    /// [`DEFAULT_LOOP_MAX_REPEATS`].
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(LoopDetectPolicy::default())
    }

    /// Returns the active detection policy.
    #[must_use]
    pub const fn policy(&self) -> LoopDetectPolicy {
        self.policy
    }

    /// Number of steps currently stored in the sliding window.
    #[must_use]
    pub fn len(&self) -> usize {
        self.window.len()
    }

    /// Returns `true` when no steps are currently stored in the window.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    /// Number of distinct signatures currently tracked in the window.
    #[must_use]
    pub fn distinct_signatures(&self) -> usize {
        self.counts.len()
    }

    /// Returns the current in-window count for `signature`.
    #[must_use]
    pub fn signature_count(&self, signature: StepSignature) -> usize {
        self.counts.get(&signature).copied().unwrap_or(0)
    }

    /// Clears all recorded steps and signature counts.
    pub fn clear(&mut self) {
        self.window.clear();
        self.counts.clear();
    }

    /// Records a single tool-call step and returns the loop detection status.
    pub fn record_step(&mut self, step: &ToolCallStep) -> LoopDetection {
        self.record_signature(StepSignature::from_step(step))
    }

    /// Records a batch of tool calls from one agent step and returns the loop detection status.
    pub fn record_calls(&mut self, calls: &[ToolCallStep]) -> LoopDetection {
        self.record_signature(StepSignature::from_calls(calls))
    }

    /// Records a precomputed [`StepSignature`] and returns the loop detection status.
    pub fn record_signature(&mut self, signature: StepSignature) -> LoopDetection {
        if self.window.len() == self.policy.window_size()
            && let Some(evicted) = self.window.pop_front()
            && let Some(count) = self.counts.get_mut(&evicted)
        {
            if *count <= 1 {
                self.counts.remove(&evicted);
            } else {
                *count -= 1;
            }
        }

        self.window.push_back(signature);
        let entry = self.counts.entry(signature).or_insert(0);
        *entry += 1;
        let signature_count = *entry;

        LoopDetection {
            detected: signature_count > self.policy.max_repeats(),
            signature,
            signature_count,
            window_len: self.window.len(),
            window_capacity: self.policy.window_size(),
            max_repeats: self.policy.max_repeats(),
        }
    }
}

impl Default for LoopDetector {
    fn default() -> Self {
        Self::with_defaults()
    }
}

fn normalize_arguments(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => canonical_json(&value),
        Err(_) => trimmed.to_owned(),
    }
}

fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            if let Ok(encoded) = serde_json::to_string(value) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            // Sort keys explicitly so output does not depend on serde_json's preserve_order feature.
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by(|a, b| a.0.cmp(b.0));

            out.push('{');
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(key) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                write_canonical_json(val, out);
            }
            out.push('}');
        }
    }
}

struct Fnv1a128 {
    state: u128,
}

impl Fnv1a128 {
    const fn new() -> Self {
        Self {
            state: FNV1A_128_OFFSET_BASIS,
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= u128::from(byte);
            self.state = self.state.wrapping_mul(FNV1A_128_PRIME);
        }
    }

    fn write_len_prefixed_u64(&mut self, value: u64) {
        self.write_bytes(&value.to_le_bytes());
    }

    fn write_field(&mut self, bytes: &[u8]) {
        self.write_len_prefixed_u64(bytes.len() as u64);
        self.write_bytes(bytes);
    }

    const fn finish(self) -> u128 {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample_step(name: &str, args: &str, status: ToolResultStatus, digest: &str) -> ToolCallStep {
        ToolCallStep::new(name, args, status, digest)
    }

    #[test]
    fn default_policy_matches_documented_bounds() {
        let policy = LoopDetectPolicy::default();
        assert_eq!(policy.window_size(), 10);
        assert_eq!(policy.max_repeats(), 5);
        assert_eq!(policy.trigger_threshold(), 6);
    }

    #[test]
    fn policy_rejects_invalid_bounds() {
        assert_eq!(
            LoopDetectPolicy::new(10, 0),
            Err(LoopDetectPolicyError::ZeroMaxRepeats)
        );
        assert_eq!(
            LoopDetectPolicy::new(5, 5),
            Err(LoopDetectPolicyError::WindowTooSmall {
                window_size: 5,
                max_repeats: 5,
            })
        );
        assert_eq!(
            LoopDetectPolicy::new(3, 5),
            Err(LoopDetectPolicyError::WindowTooSmall {
                window_size: 3,
                max_repeats: 5,
            })
        );
        assert_eq!(
            LoopDetectPolicy::new(usize::MAX, usize::MAX),
            Err(LoopDetectPolicyError::WindowTooSmall {
                window_size: usize::MAX,
                max_repeats: usize::MAX,
            })
        );
    }

    #[test]
    fn policy_serde_rejects_invalid_json() {
        let bad_zero =
            serde_json::from_str::<LoopDetectPolicy>(r#"{"window_size": 10, "max_repeats": 0}"#);
        assert!(bad_zero.is_err());

        let bad_window =
            serde_json::from_str::<LoopDetectPolicy>(r#"{"window_size": 5, "max_repeats": 5}"#);
        assert!(bad_window.is_err());

        let valid =
            serde_json::from_str::<LoopDetectPolicy>(r#"{"window_size": 6, "max_repeats": 5}"#)
                .expect("valid policy must deserialize");
        assert_eq!(valid.window_size(), 6);
        assert_eq!(valid.max_repeats(), 5);
    }

    #[test]
    fn signature_normalizes_json_key_order_and_whitespace() {
        let first = sample_step(
            " read_file ",
            r#"{ "b": [1, 2], "a": { "y": true, "x": "hi" } }"#,
            ToolResultStatus::Ok,
            "sha256:abc ",
        );
        let second = sample_step(
            "read_file",
            r#"{"a":{"x":"hi","y":true},"b":[1,2]}"#,
            ToolResultStatus::Ok,
            " sha256:abc",
        );

        assert_eq!(first.signature(), second.signature());
    }

    #[test]
    fn signature_distinguishes_name_args_status_and_digest() {
        let base = sample_step("grep", r#"{"q":"foo"}"#, ToolResultStatus::Ok, "d1");
        let diff_name = sample_step("rg", r#"{"q":"foo"}"#, ToolResultStatus::Ok, "d1");
        let diff_args = sample_step("grep", r#"{"q":"bar"}"#, ToolResultStatus::Ok, "d1");
        let diff_status = sample_step("grep", r#"{"q":"foo"}"#, ToolResultStatus::Error, "d1");
        let diff_digest = sample_step("grep", r#"{"q":"foo"}"#, ToolResultStatus::Ok, "d2");

        assert_ne!(base.signature(), diff_name.signature());
        assert_ne!(base.signature(), diff_args.signature());
        assert_ne!(base.signature(), diff_status.signature());
        assert_ne!(base.signature(), diff_digest.signature());
    }

    #[test]
    fn signature_length_prefixing_prevents_field_boundary_collisions() {
        let left = sample_step("ab", "c", ToolResultStatus::Ok, "");
        let right = sample_step("a", "bc", ToolResultStatus::Ok, "");
        assert_ne!(left.signature(), right.signature());
    }

    #[test]
    fn default_detector_triggers_at_sixth_repeat_in_window() {
        let mut detector = LoopDetector::with_defaults();
        let step = sample_step(
            "bash",
            r#"{"cmd":"cargo test"}"#,
            ToolResultStatus::Error,
            "e1",
        );

        for expected in 1..=5 {
            let report = detector.record_step(&step);
            assert!(!report.is_loop());
            assert_eq!(report.signature_count, expected);
            assert_eq!(report.window_len, expected);
            assert_eq!(report.window_capacity, 10);
            assert_eq!(report.max_repeats, 5);
        }

        let trigger = detector.record_step(&step);
        assert!(trigger.is_loop());
        assert_eq!(trigger.signature_count, 6);
        assert_eq!(trigger.window_len, 6);
    }

    #[test]
    fn sliding_window_evicts_old_repeats_so_later_calls_do_not_false_trigger() {
        let policy = LoopDetectPolicy::new(4, 2).expect("valid policy");
        let mut detector = LoopDetector::new(policy);
        let repeated = sample_step("read", "a", ToolResultStatus::Ok, "d1");
        let other_a = sample_step("read", "b", ToolResultStatus::Ok, "d2");
        let other_b = sample_step("read", "c", ToolResultStatus::Ok, "d3");
        let other_c = sample_step("read", "d", ToolResultStatus::Ok, "d4");

        assert!(!detector.record_step(&repeated).is_loop()); // [R]
        assert!(!detector.record_step(&repeated).is_loop()); // [R, R]
        assert!(!detector.record_step(&other_a).is_loop()); // [R, R, A]
        assert!(!detector.record_step(&other_b).is_loop()); // [R, R, A, B]
        // Evicts first R: window is [R, A, B, C]
        assert!(!detector.record_step(&other_c).is_loop());
        // Evicts second R: window is [A, B, C, R] -> count is 1, not a loop
        let report = detector.record_step(&repeated);
        assert!(!report.is_loop());
        assert_eq!(report.signature_count, 1);
        assert_eq!(report.window_len, 4);
    }

    #[test]
    fn clear_resets_window_and_counts() {
        let mut detector = LoopDetector::with_defaults();
        let step = sample_step("bash", "ls", ToolResultStatus::Ok, "d");
        for _ in 0..5 {
            detector.record_step(&step);
        }
        assert_eq!(detector.len(), 5);
        assert_eq!(detector.signature_count(step.signature()), 5);

        detector.clear();
        assert!(detector.is_empty());
        assert_eq!(detector.distinct_signatures(), 0);
        assert_eq!(detector.signature_count(step.signature()), 0);
    }

    #[test]
    fn record_calls_hashes_multi_call_batches() {
        let mut detector = LoopDetector::new(LoopDetectPolicy::new(4, 1).unwrap());
        let batch_ab = vec![
            sample_step("read", "a", ToolResultStatus::Ok, "1"),
            sample_step("read", "b", ToolResultStatus::Ok, "2"),
        ];
        let batch_ba = vec![
            sample_step("read", "b", ToolResultStatus::Ok, "2"),
            sample_step("read", "a", ToolResultStatus::Ok, "1"),
        ];

        assert!(!detector.record_calls(&batch_ab).is_loop());
        assert!(!detector.record_calls(&batch_ba).is_loop());
        let trigger = detector.record_calls(&batch_ab);
        assert!(trigger.is_loop());
        assert_eq!(trigger.signature_count, 2);
    }

    proptest! {
        #[test]
        fn prop_bounded_memory_and_exact_count_conservation(
            max_repeats in 1usize..=8,
            extra_window in 1usize..=16,
            inputs in prop::collection::vec(0u8..12, 0..120),
        ) {
            let window_size = max_repeats + extra_window;
            let policy = LoopDetectPolicy::new(window_size, max_repeats).unwrap();
            let mut detector = LoopDetector::new(policy);

            for (idx, key) in inputs.iter().enumerate() {
                let sig = StepSignature(u128::from(*key));
                let report = detector.record_signature(sig);

                // Memory stays strictly bounded by window_size.
                prop_assert!(detector.len() <= window_size);
                prop_assert!(detector.distinct_signatures() <= detector.len());
                prop_assert_eq!(report.window_len, detector.len());
                prop_assert_eq!(report.window_capacity, window_size);
                prop_assert_eq!(report.max_repeats, max_repeats);

                // Count matches naive reference over the trailing window slice.
                let start = (idx + 1).saturating_sub(window_size);
                let expected_count = inputs[start..=idx].iter().filter(|&&k| k == *key).count();
                prop_assert_eq!(report.signature_count, expected_count);
                prop_assert_eq!(detector.signature_count(sig), expected_count);
                prop_assert_eq!(report.detected, expected_count > max_repeats);
            }
        }

        #[test]
        fn prop_exact_trigger_at_max_repeats_plus_one_and_monotonic_while_repeating(
            max_repeats in 1usize..=12,
            extra_window in 1usize..=12,
            extra_repeats in 1usize..=15,
            sig_seed in any::<u128>(),
        ) {
            let window_size = max_repeats + extra_window;
            let policy = LoopDetectPolicy::new(window_size, max_repeats).unwrap();
            let mut detector = LoopDetector::new(policy);
            let sig = StepSignature(sig_seed);

            // Below or at max_repeats: never triggers, count climbs strictly by 1.
            for expected in 1..=max_repeats {
                let report = detector.record_signature(sig);
                prop_assert!(!report.is_loop());
                prop_assert_eq!(report.signature_count, expected);
            }

            // Exact trigger at max_repeats + 1.
            let trigger = detector.record_signature(sig);
            prop_assert!(trigger.is_loop());
            prop_assert_eq!(trigger.signature_count, max_repeats + 1);

            // Monotonicity: continuing to repeat never drops count and stays detected.
            let mut prev_count = trigger.signature_count;
            for _ in 0..extra_repeats {
                let report = detector.record_signature(sig);
                prop_assert!(report.is_loop());
                prop_assert!(report.signature_count >= prev_count);
                prop_assert!(report.signature_count <= window_size);
                prev_count = report.signature_count;
            }
        }

        #[test]
        fn prop_no_false_positives_when_all_steps_within_window_are_below_threshold(
            max_repeats in 1usize..=6,
            extra_window in 1usize..=8,
            sequence in prop::collection::vec(0u8..16, 1..80),
        ) {
            let window_size = max_repeats + extra_window;
            let policy = LoopDetectPolicy::new(window_size, max_repeats).unwrap();
            let mut detector = LoopDetector::new(policy);

            for (idx, key) in sequence.iter().enumerate() {
                let start = (idx + 1).saturating_sub(window_size);
                let in_window_count = sequence[start..=idx].iter().filter(|&&k| k == *key).count();
                let report = detector.record_signature(StepSignature(u128::from(*key)));

                if in_window_count <= max_repeats {
                    prop_assert!(!report.is_loop());
                } else {
                    prop_assert!(report.is_loop());
                }
            }
        }
    }
}
