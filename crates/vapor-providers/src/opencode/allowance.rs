// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A host allowance for one OpenRouter connection. A hold outlives the process
//! that made it. Only a receipt, a known rejection, or the person can close it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use vapor_proto::home::PaidFallback;

const SCALE: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Usd(u64);

impl Usd {
    /// One fuel costs one cent. Never round a fractional charge down.
    pub fn microfuel(self) -> u64 {
        self.0.div_ceil(10)
    }
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(u64::MAX);

    /// Amounts typed by a person have at most two decimal places.
    pub fn budget(raw: &str) -> Option<Self> {
        Self::parse(vapor_core::choice::weekly_usd(raw)?, false)
    }

    /// Parse API decimals, including scientific notation. Costs round up and
    /// available credit rounds down. No binary floating point in the ledger.
    fn parse(raw: &str, up: bool) -> Option<Self> {
        if raw.is_empty() || raw.len() > 48 {
            return None;
        }
        let (mantissa, exp) = match raw.split_once(['e', 'E']) {
            None => (raw, 0),
            Some((m, e)) => (m, e.parse::<i32>().ok()?),
        };
        let (whole, fraction) = match mantissa.split_once('.') {
            Some((_, "")) => return None,
            Some(v) => v,
            None => (mantissa, ""),
        };
        if whole.is_empty() {
            return None;
        }
        let mut digits = 0_u128;
        for byte in whole.bytes().chain(fraction.bytes()) {
            if !byte.is_ascii_digit() {
                return None;
            }
            digits = digits.checked_mul(10)?.checked_add((byte - b'0') as u128)?;
        }
        let power = exp.checked_add(9)?.checked_sub(fraction.len() as i32)?;
        let multiplier = 10_u128.checked_pow(power.unsigned_abs())?;
        let value = if power < 0 {
            if up {
                digits.div_ceil(multiplier)
            } else {
                digits / multiplier
            }
        } else {
            digits.checked_mul(multiplier)?
        };
        Some(Self(value.try_into().ok()?))
    }

    pub fn charge(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) => Self::parse(&n.to_string(), true),
            Value::String(n) => Self::parse(n, true),
            _ => None,
        }
    }

    pub fn credit(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) if n.as_f64()? < 0.0 => Some(Self::ZERO),
            Value::Number(n) => Self::parse(&n.to_string(), false),
            Value::String(n) => Self::parse(n, false),
            _ => None,
        }
    }

    pub fn plus(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }
    pub fn less(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
    pub fn times(self, n: u64) -> Option<Self> {
        self.0.checked_mul(n).map(Self)
    }
    pub fn per_million(self) -> String {
        format!("{}.{:03}", self.0 / 1000, self.0 % 1000)
    }

    /// Compact USD-per-million display such as `$0.12`, `$0.075`, or `$15`.
    pub fn per_million_compact(self) -> String {
        let mut s = self.per_million();
        while s.ends_with('0') && s.contains('.') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
        format!("${s}")
    }

    /// Parse a positive USD-per-million ceiling (such as `"15"` or `"0.50"`)
    /// into a per-token rate.
    pub fn per_million_limit(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix('$').unwrap_or(raw).trim();
        let (whole, frac) = match raw.split_once('.') {
            Some((_, "")) => return None,
            Some((w, f)) => (w, f),
            None => (raw, ""),
        };
        if whole.is_empty()
            || whole.len() > 6
            || frac.len() > 3
            || !whole
                .bytes()
                .chain(frac.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let whole_val: u64 = whole.parse().ok()?;
        let mut frac_val: u64 = 0;
        for (i, b) in frac.bytes().enumerate() {
            let weight = match i {
                0 => 100,
                1 => 10,
                2 => 1,
                _ => return None,
            };
            frac_val += u64::from(b - b'0') * weight;
        }
        let nanos_per_token = whole_val.checked_mul(1_000)?.checked_add(frac_val)?;
        (nanos_per_token > 0).then_some(Self(nanos_per_token))
    }

    /// Blended coding cost (`4 * input + output`) for comparing endpoints
    /// without floating point.
    pub fn weighted_cost(input: Self, output: Self) -> u128 {
        u128::from(input.0) * 4 + u128::from(output.0)
    }

    pub fn compact(self) -> String {
        let mut amount = self.precise();
        while amount.ends_with('0')
            && amount
                .split_once('.')
                .is_some_and(|(_, frac)| frac.len() > 2)
        {
            amount.pop();
        }
        amount
    }

    pub fn precise(self) -> String {
        format!("${}.{:09}", self.0 / SCALE, self.0 % SCALE)
    }
}

impl fmt::Display for Usd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 > 0 && self.0 < SCALE / 100 {
            return f.write_str("<$0.01");
        }
        write!(
            f,
            "${}.{:02}",
            self.0 / SCALE,
            self.0 % SCALE / (SCALE / 100)
        )
    }
}

/// UTC weeks beginning on Monday. The Unix epoch was a Thursday.
pub fn week(seconds: u64) -> u64 {
    (seconds / 86400 + 3) / 7
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub number: u64,
    pub model: String,
    pub maximum: Usd,
    pub canonical: Option<String>,
    pub generation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub model: String,
    pub charge: Usd,
    pub estimated: bool,
    pub generation: Option<String>,
}

/// [limit.other-client] A different release or price ceiling needs a new
/// decision, even if the person's weekly limit has not changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Consent {
    release: String,
    input_per_million: String,
    output_per_million: String,
}

impl Consent {
    pub(super) fn current() -> Self {
        Self {
            release: super::routing::MISTRAL_FLASH.canonical.into(),
            input_per_million: PaidFallback::MAX_INPUT.into(),
            output_per_million: PaidFallback::MAX_OUTPUT.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    version: u8,
    week: u64,
    next: u64,
    pub connection: Option<String>,
    pub limit: Option<Usd>,
    /// An untouched allowance stays readable by older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback: Option<Consent>,
    pub spent: Usd,
    pub pending: Option<Hold>,
    pub last: Option<Receipt>,
    pub paused: bool,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            version: 1,
            week: 0,
            next: 1,
            connection: None,
            limit: None,
            fallback: None,
            spent: Usd::ZERO,
            pending: None,
            last: None,
            paused: false,
        }
    }
}

pub const PENDING: &str =
    "An OpenRouter request is pending. Wait for it to finish, then run vapor opencode usage.";
pub const PAUSED: &str =
    "OpenRouter routing paused. Run vapor opencode usage and review the charge.";
pub const EXHAUSTED: &str =
    "This request would exceed the available credits or allowance. Run vapor opencode usage.";

impl Ledger {
    pub fn set_limit(&mut self, limit: Option<Usd>) {
        self.limit = limit;
        if limit.is_none() {
            self.fallback = None;
        }
    }

    pub fn set_fallback(&mut self, enabled: bool) -> Result<(), &'static str> {
        if enabled {
            if self.connection.is_none() || self.limit.is_none_or(|limit| limit == Usd::ZERO) {
                return Err("Connect OpenRouter and set a weekly limit first.");
            }
            if self.pending.is_some() {
                return Err(PENDING);
            }
            if self.paused {
                return Err(PAUSED);
            }
        }
        self.fallback = enabled.then(Consent::current);
        Ok(())
    }

    pub fn fallback_enabled(&self) -> bool {
        self.connection.is_some()
            && self.limit.is_some_and(|limit| limit > Usd::ZERO)
            && self
                .fallback
                .as_ref()
                .is_some_and(|terms| *terms == Consent::current())
    }

    pub fn may_fallback(&self) -> bool {
        self.fallback_enabled()
            && !self.paused
            && self.pending.is_none()
            && self
                .remaining(Usd::ZERO)
                .is_some_and(|left| left > Usd::ZERO)
    }

    /// A rollover cannot discard the last unconfirmed debit.
    pub fn advance(&mut self, now: u64) -> Result<(), &'static str> {
        if self.version != 1
            || self.next == 0
            || self
                .pending
                .as_ref()
                .is_some_and(|h| h.number.checked_add(1) != Some(self.next))
        {
            return Err("The OpenRouter ledger version or pending charge is invalid.");
        }
        let w = week(now);
        if w < self.week {
            return Err(
                "The clock moved behind the recorded allowance week. Check the system clock.",
            );
        }
        if w > self.week && self.pending.is_none() {
            self.week = w;
            self.spent = Usd::ZERO;
        }
        Ok(())
    }

    pub fn prior_week_pending(&self, now: u64) -> bool {
        self.pending.is_some() && week(now) > self.week
    }

    pub fn remaining(&self, provider_weekly: Usd) -> Option<Usd> {
        self.limit.map(|limit| {
            limit
                .less(self.spent.max(provider_weekly))
                .less(self.pending.as_ref().map_or(Usd::ZERO, |h| h.maximum))
        })
    }

    pub fn reserve(
        &mut self,
        connection: &str,
        model: &str,
        maximum: Usd,
        available: Usd,
        provider_weekly: Usd,
        now: u64,
    ) -> Result<u64, &'static str> {
        self.advance(now)?;
        if self.connection.as_deref() != Some(connection) {
            return Err("OpenRouter sign-in changed. Start a new session.");
        }
        if self.pending.is_some() {
            return Err(PENDING);
        }
        if self.paused {
            return Err(PAUSED);
        }
        if maximum > available || self.remaining(provider_weekly).is_some_and(|r| maximum > r) {
            return Err(EXHAUSTED);
        }
        let number = self.next;
        self.next = self.next.checked_add(1).ok_or(PAUSED)?;
        self.pending = Some(Hold {
            number,
            model: model.into(),
            maximum,
            canonical: None,
            generation: None,
        });
        Ok(number)
    }

    pub fn hold(&mut self, number: u64) -> Result<&mut Hold, &'static str> {
        self.pending
            .as_mut()
            .filter(|h| h.number == number)
            .ok_or(PENDING)
    }

    /// Release only when the upstream rejected the request before generation.
    pub fn reject(&mut self, number: u64) -> Result<(), &'static str> {
        if self.hold(number)?.generation.is_some() {
            return Err(PENDING);
        }
        self.pending = None;
        Ok(())
    }

    pub fn settle(
        &mut self,
        number: u64,
        charge: Usd,
        estimated: bool,
    ) -> Result<(), &'static str> {
        let hold = self.hold(number)?.clone();
        if estimated && charge != hold.maximum {
            return Err(PENDING);
        }
        self.spent = self.spent.plus(charge).ok_or(PAUSED)?;
        self.paused |= charge > hold.maximum;
        self.last = Some(Receipt {
            model: hold.model,
            charge,
            estimated,
            generation: hold.generation,
        });
        self.pending = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn paying_for_a_handoff_takes_a_separate_choice_and_a_weekly_limit() {
        let mut ledger = Ledger::default();
        let old = serde_json::to_value(&ledger).unwrap();
        assert!(old.get("fallback").is_none());
        ledger.connection = Some("af".repeat(16));
        let cap = Usd::budget("7.25").unwrap();
        ledger.set_limit(Some(cap));
        assert!(!ledger.may_fallback());
        ledger.set_fallback(true).unwrap();
        assert!(ledger.may_fallback());
        assert_eq!(ledger.limit, Some(cap));
        let mut saved: Ledger =
            serde_json::from_value(serde_json::to_value(&ledger).unwrap()).unwrap();
        assert!(saved.may_fallback());
        // The weekly allowance doesn't authorize a different model or prices.
        for field in ["release", "input_per_million", "output_per_million"] {
            let mut different = serde_json::to_value(&saved).unwrap();
            different["fallback"][field] = Value::String("changed".into());
            let changed: Ledger = serde_json::from_value(different).unwrap();
            assert!(!changed.fallback_enabled());
            assert_eq!(changed.limit, Some(cap));
        }
        saved.paused = true;
        assert!(!saved.may_fallback());
        saved.paused = false;
        saved.spent = cap;
        assert!(!saved.may_fallback());
        saved.set_limit(None);
        assert!(!saved.fallback_enabled());
        saved.set_limit(Some(cap));
        assert!(!saved.fallback_enabled());
        ledger.set_fallback(false).unwrap();
        assert!(!ledger.may_fallback());
        assert_eq!(ledger.limit, Some(cap));
        ledger.set_limit(None);
        assert!(ledger.set_fallback(true).is_err());
    }

    #[test]
    fn amounts_and_utc_boundary() {
        assert_eq!(Usd::budget("$10.4"), Some(Usd(10_400_000_000)));
        for raw in [
            "",
            "0",
            "-1",
            "2e3",
            "NaN",
            "1.999",
            "0.",
            ".1",
            "1.3.2",
            "++1",
            "99999999999",
        ] {
            assert_eq!(Usd::budget(raw), None);
        }
        assert_eq!(Usd::parse("8.81228e-7", true), Some(Usd(882)));
        assert_eq!(Usd::parse("8.81228e-7", false), Some(Usd(881)));
        assert_eq!(Usd(882).per_million(), "0.882");
        assert_eq!(week(345599), 0);
        assert_eq!(week(345600), 1);
    }

    #[test]
    fn interrupt_and_week_change_do_not_release_a_hold() {
        let mut l = Ledger {
            connection: Some("a".into()),
            limit: Some(Usd(10)),
            ..Default::default()
        };
        let id = l.reserve("a", "x", Usd(6), Usd(10), Usd(0), 0).unwrap();
        l.hold(id).unwrap().generation = Some("gen-test".into());
        let mut recovered: Ledger =
            serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
        assert!(!recovered.prior_week_pending(345599));
        assert!(recovered.prior_week_pending(345600));
        assert!(recovered.reject(id).is_err());
        assert_eq!(
            recovered.reserve("a", "y", Usd(2), Usd(10), Usd(0), 604800),
            Err(PENDING)
        );
        assert!(recovered.settle(id + 1, Usd(6), false).is_err());
        recovered.settle(id, Usd(7), false).unwrap();
        assert!(recovered.settle(id, Usd(7), false).is_err());
        assert_eq!(recovered.spent, Usd(7));
        recovered.advance(604800).unwrap();
        assert!(!recovered.prior_week_pending(604800));
        assert_eq!(recovered.spent, Usd::ZERO);
        assert!(recovered.paused);
        assert!(recovered.advance(0).is_err());
        assert!(
            recovered
                .reserve("a", "z", Usd(1), Usd(2), Usd(0), 604800)
                .is_err()
        );
    }

    proptest! {
        #[test]
        fn arbitrary_amounts_never_panic(s in ".{0,64}") {
            if let (Some(lo),Some(hi))=(Usd::parse(&s,false),Usd::parse(&s,true)){
                prop_assert!(lo<=hi && hi.0-lo.0<=1);
            }
            let _=Usd::budget(&s);
        }

        #[test]
        fn settlement_plus_outstanding_never_exceeds_admission(ops in prop::collection::vec((0u64..20,any::<u8>()),1..80)) {
            let mut l=Ledger{connection:Some("payer".into()),limit:Some(Usd(100)),..Default::default()};
            for (amount,act) in ops {
                if let Some(h)=l.pending.clone() {
                    prop_assert!(l.reserve("payer","x",Usd(1),Usd(100),Usd(0),0).is_err());
                    match act%4 {
                        0=>l.reject(h.number).unwrap(),
                        1=>l.settle(h.number,h.maximum,true).unwrap(),
                        2=>l.settle(h.number,Usd(amount.min(h.maximum.0)),false).unwrap(),
                        _=> l=serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap(),
                    }
                } else {
                    let ok=l.reserve("payer","x",Usd(amount),Usd(100),Usd(0),0).is_ok();
                    prop_assert_eq!(ok,l.spent.0+amount<=100);
                }
                prop_assert!(l.spent.0+l.pending.as_ref().map_or(0,|h|h.maximum.0)<=100);
            }
        }
    }
}
