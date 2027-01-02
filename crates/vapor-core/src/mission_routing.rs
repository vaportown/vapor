// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The model families that Vapor knows, and the release that a model's ID names.
use serde::{Deserialize, Serialize};
use vapor_proto::{ModelTier, ProviderKind, home::Effort};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFamily {
    Fable,
    Opus,
    Astra,
    Carbon,
    Sol,
    Neon,
    Sonnet,
    Terra,
    Hydrogen,
    Helium,
    Grok,
}

/// The unified CLI lists third-party models, custom endpoints, and previous
/// generations together. Only these exact releases have a subscription route.
/// Keep the order oldest to newest. [prompt.models]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GrokRelease {
    FourSeven,
    FiveBeta,
}

impl GrokRelease {
    pub const ALL: [Self; 2] = [Self::FourSeven, Self::FiveBeta];

    pub const fn id(self) -> &'static str {
        match self {
            Self::FourSeven => "grok-4.7",
            Self::FiveBeta => "grok-5-beta",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FourSeven => "4.7",
            Self::FiveBeta => "5 Beta",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.id() == id)
    }

    pub fn efforts(self) -> &'static [Effort] {
        use Effort::{High, Low, Max, Medium, Xhigh};
        match self {
            Self::FourSeven => &[Low, Medium, High, Xhigh],
            Self::FiveBeta => &[Low, Medium, High, Max],
        }
    }

    pub fn supports(self, effort: &str) -> bool {
        self.efforts().iter().any(|level| level.name() == effort)
    }

    pub(crate) fn version(self) -> [u32; 4] {
        match self {
            Self::FourSeven => [4, 7, 0, 0],
            Self::FiveBeta => [5, 0, 0, 0],
        }
    }
}

pub const GROK_5_BETA: &str = GrokRelease::FiveBeta.id();

impl ModelFamily {
    pub fn tier(self) -> ModelTier {
        match self {
            Self::Fable | Self::Astra | Self::Carbon | Self::Grok => ModelTier::Frontier,
            Self::Sonnet | Self::Terra | Self::Hydrogen | Self::Helium => ModelTier::Hydrogen,
            _ => ModelTier::Standard,
        }
    }

    pub fn provider(self) -> ProviderKind {
        match self {
            Self::Fable | Self::Opus | Self::Sonnet => ProviderKind::Claude,
            Self::Sol | Self::Astra | Self::Terra => ProviderKind::Codex,
            Self::Grok => ProviderKind::Grok,
            Self::Carbon | Self::Neon | Self::Hydrogen | Self::Helium => ProviderKind::Antigravity,
        }
    }

    /// Recognize complete release IDs. A provider's reserve, preview, or mini variant
    /// can contain the family name without offering that family's production model.
    pub fn release(id: &str) -> Option<(Self, Vec<u32>)> {
        let (maker, name, version) = release_parts(id)?;
        let family = match (maker, name) {
            ("claude", "fable") => Self::Fable,
            ("claude", "opus") => Self::Opus,
            ("claude", "sonnet") => Self::Sonnet,
            ("gpt", "astra") => Self::Astra,
            ("gpt", "sol") => Self::Sol,
            ("gpt", "terra") => Self::Terra,
            ("gemini", "neon") => Self::Neon,
            ("gemini", "hydrogen") => Self::Hydrogen,
            ("gemini", "helium") => Self::Helium,
            ("gemini", "carbon") => Self::Carbon,
            ("grok", "grok") => Self::Grok,
            _ => return None,
        };
        (!version.is_empty() || id == "gemini-helium").then_some((family, version))
    }
}

/// The maker, the family's name, and the version in a model's ID. A release without a
/// number, such as `gemini-helium`, has an empty version.
pub(crate) fn release_parts(id: &str) -> Option<(&str, &str, Vec<u32>)> {
    if !id.is_ascii() || id.len() > 100 {
        return None;
    }
    if id.starts_with("grok-") {
        return Some(("grok", "grok", GrokRelease::parse(id)?.version().to_vec()));
    }
    // Some catalogs publish a dated snapshot as the only exact release ID.
    // Compare major, minor, and patch before any snapshot date.
    let (id, stamp) = undate(id);
    let (maker, rest) = id.split_once('-')?;
    let (name, version) = match rest.split_once('-') {
        None => return Some((maker, rest, Vec::new())),
        Some((name, version)) if maker == "claude" => (name, version),
        Some((version, name)) => (name, version),
    };
    let mut parts = version
        .split(['.', '-'])
        .map(|p| {
            // Invalid or repeated calendar stamps must not outrank a numeric release.
            if p.is_empty() || p.len() >= 8 || !p.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        })
        .collect::<Option<Vec<_>>>()?;
    if parts.len() > 3 {
        return None;
    }
    parts.resize(3, 0);
    parts.push(stamp);
    Some((maker, name, parts))
}

fn undate(id: &str) -> (&str, u32) {
    let (base, date) = if id.len() > 11 && matches!(id.as_bytes()[id.len() - 11], b'-') {
        let idx = id.len() - 10;
        let s = &id[idx..];
        if s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
            (&id[..idx - 1], s.replace('-', ""))
        } else {
            return compact_date(id);
        }
    } else {
        return compact_date(id);
    };
    match valid_stamp(&date) {
        Some(stamp) => (base, stamp),
        None => (id, 0),
    }
}
fn compact_date(id: &str) -> (&str, u32) {
    if let Some((base, date)) = id.rsplit_once('-')
        && let Some(stamp) = valid_stamp(date)
    {
        return (base, stamp);
    }
    (id, 0)
}
fn valid_stamp(date: &str) -> Option<u32> {
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = date.parse::<u32>().ok()?;
    let year = n / 10000;
    let month = n / 100 % 100;
    let day = n % 100;
    let last = match month {
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    (year >= 2000 && (1..=last).contains(&day)).then_some(n)
}

// [prompt.models] The subscription catalog must advertise this exact release.
#[test]
fn grok_release_does_not_accept_other_billing_routes() {
    let (family, previous) = ModelFamily::release("grok-4.7").expect("latest 4");
    assert_eq!(family, ModelFamily::Grok);
    let (next, beta) = ModelFamily::release("grok-5-beta").expect("beta");
    assert_eq!(next, family);
    assert!(beta > previous);
    for id in [
        "grok-5",
        "grok-5-beta-fast",
        "xai/grok-5-beta",
        "auto",
        "grok-4.6",
        "grok-4.7-fast",
        "grok-4.7-20270101",
    ] {
        assert_eq!(ModelFamily::release(id), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    #[test]
    fn every_family_is_known_by_the_id_of_its_release() {
        use ModelFamily::*;
        for (family, id) in [
            (Fable, "claude-fable-7-2"),
            (Astra, "gpt-7.2-astra"),
            (Carbon, "gemini-7.2-carbon"),
            (Opus, "claude-opus-7-2"),
            (Neon, "gemini-7.2-neon"),
            (Sol, "gpt-7.2-sol"),
            (Sonnet, "claude-sonnet-7-2"),
            (Terra, "gpt-7.2-terra"),
            (Hydrogen, "gemini-7.2-hydrogen"),
            (Helium, "gemini-7.2-helium"),
        ] {
            assert_eq!(ModelFamily::release(id), Some((family, vec![7, 2, 0, 0])));
        }
        assert_eq!(
            ModelFamily::release("gemini-4-hydrogen").unwrap().0,
            Hydrogen
        );
        assert_eq!(Carbon.tier(), ModelTier::Frontier);
    }

    #[test]
    fn release_order_is_numeric_and_variants_are_distinct() {
        assert!(
            ModelFamily::release("gpt-7.11-astra")
                > ModelFamily::release("gpt-7.10-astra-2026-12-01")
        );
        assert!(
            ModelFamily::release("claude-opus-7-2")
                > ModelFamily::release("claude-opus-7-20261201")
        );
        assert!(
            ModelFamily::release("gpt-7.10-astra-2026-12-01")
                > ModelFamily::release("gpt-7.10-astra")
        );
        assert!(ModelFamily::release("gpt-7.10-astra") > ModelFamily::release("gpt-7.9-astra"));
        for id in [
            "claude-unknown-5",
            "claude-opus-5-7-1-2",
            "gpt-8-sol-mini",
            "claude-opus-auto",
            "gemini-4-neon-preview",
            "gpt-6-terra-preview",
            "gpt-+8-astra",
        ] {
            assert_eq!(ModelFamily::release(id), None);
        }
    }
    #[test]
    fn a_broken_snapshot_cannot_win_as_a_minor_or_patch_release() {
        for id in [
            "claude-opus-7-20260229",
            "claude-sonnet-7-3-20261301",
            "claude-fable-7-0-20260001",
            "claude-opus-7-20260231-20261201",
            "gpt-7.1-astra-2026-02-31",
        ] {
            assert_eq!(ModelFamily::release(id), None, "{id}");
        }
        assert_eq!(
            ModelFamily::release("claude-opus-7-1-20280229"),
            ModelFamily::release("claude-opus-7.1-2028-02-29")
        );
    }

    proptest! {
        #[test]
        fn a_snapshot_cannot_outrank_a_newer_version(major in 1u16..1000, minor in 0u16..999, year in 2000u16..9999, month in 1u8..=12, day in 1u8..=28) {
            let dated = format!("claude-opus-{major}-{minor}-{year:04}{month:02}{day:02}");
            let iso = format!("claude-opus-{major}.{minor}-{year:04}-{month:02}-{day:02}");
            let newer = format!("claude-opus-{major}-{}", minor+1);
            let release = ModelFamily::release(&dated);
            prop_assert!(release.is_some());
            prop_assert_eq!(&release, &ModelFamily::release(&iso));
            prop_assert!(release < ModelFamily::release(&newer));
        }

        #[test]
        fn unrecognized_suffix_cannot_select_an_approved_family(id in "[a-z0-9.-]{0,120}") {
            prop_assert!(ModelFamily::release(&(id + "-mini")).is_none());
        }
    }
}
