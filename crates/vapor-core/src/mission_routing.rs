// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Owner-defined family order and release selection for Mission passes.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use vapor_proto::{ModelTier, ProviderKind, dispatch::ModelChoice, missions::WorkClass};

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
}

impl ModelFamily {
    pub fn tier(self) -> ModelTier {
        match self {
            Self::Fable | Self::Astra | Self::Carbon => ModelTier::Frontier,
            Self::Sonnet | Self::Terra | Self::Hydrogen => ModelTier::Hydrogen,
            _ => ModelTier::Standard,
        }
    }

    pub fn provider(self) -> ProviderKind {
        match self {
            Self::Fable | Self::Opus | Self::Sonnet => ProviderKind::Claude,
            Self::Sol | Self::Astra | Self::Terra => ProviderKind::Codex,
            Self::Carbon | Self::Neon | Self::Hydrogen => ProviderKind::Antigravity,
        }
    }

    /// Recognize complete release IDs. A provider's reserve, preview, or mini variant
    /// can contain the family name without offering that family's production model.
    pub fn release(id: &str) -> Option<(Self, Vec<u32>)> {
        if !id.is_ascii() || id.len() > 100 {
            return None;
        }
        // Some catalogs publish a dated snapshot as the only exact release ID.
        // Compare major, minor, and patch before any snapshot date.
        let (id, stamp) = undate(id);
        let (family, version) = if let Some(rest) = id.strip_prefix("claude-") {
            let (name, version) = rest.split_once('-')?;
            (
                match name {
                    "fable" => Self::Fable,
                    "opus" => Self::Opus,
                    "sonnet" => Self::Sonnet,
                    _ => return None,
                },
                version,
            )
        } else {
            let (prefix, rest) = id.split_once('-')?;
            let (version, name) = rest.split_once('-')?;
            (
                match (prefix, name) {
                    ("gpt", "astra") => Self::Astra,
                    ("gpt", "sol") => Self::Sol,
                    ("gpt", "terra") => Self::Terra,
                    ("gemini", "neon") => Self::Neon,
                    ("gemini", "hydrogen") => Self::Hydrogen,
                    ("gemini", "carbon") => Self::Carbon,
                    _ => return None,
                },
                version,
            )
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
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        parts.resize(3, 0);
        parts.push(stamp);
        Some((family, parts))
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissionRoutingPreferences {
    pub version: u8,
    pub taste: Vec<ModelFamily>,
    pub complex: Vec<ModelFamily>,
    pub routine: Vec<ModelFamily>,
}

// spec[impl routing.sets.defaults]
impl Default for MissionRoutingPreferences {
    fn default() -> Self {
        use ModelFamily::*;
        Self {
            version: 1,
            taste: vec![Fable, Opus, Astra, Carbon, Sol, Neon],
            complex: vec![Astra, Fable, Carbon, Opus, Neon, Sol],
            routine: vec![Opus, Neon, Sol],
        }
    }
}

impl MissionRoutingPreferences {
    pub fn order(&self, class: WorkClass) -> &[ModelFamily] {
        match class {
            WorkClass::Taste => &self.taste,
            WorkClass::Complex => &self.complex,
            WorkClass::Routine => &self.routine,
        }
    }

    /// A tier orders eligible families by the existing work-class preference,
    /// followed by the remaining offered families in the tier's displayed order.
    pub fn choice_order(&self, class: WorkClass, choice: ModelChoice) -> Vec<ModelFamily> {
        use ModelFamily::*;
        let group: &[ModelFamily] = match choice {
            ModelChoice::Auto => return self.order(class).to_vec(),
            ModelChoice::Frontier => &[Fable, Astra, Carbon],
            ModelChoice::Standard => &[Opus, Neon, Sol],
            ModelChoice::Light => &[Sonnet, Terra, Hydrogen],
            ModelChoice::Fable => &[Fable],
            ModelChoice::Astra => &[Astra],
            ModelChoice::Carbon => &[Carbon],
            ModelChoice::Opus => &[Opus],
            ModelChoice::Neon => &[Neon],
            ModelChoice::Sol => &[Sol],
            ModelChoice::Sonnet => &[Sonnet],
            ModelChoice::Terra => &[Terra],
            ModelChoice::Hydrogen => &[Hydrogen],
        };
        let mut order = group.to_vec();
        order.sort_by_key(|family| {
            self.order(class)
                .iter()
                .position(|other| other == family)
                .unwrap_or(usize::MAX)
        });
        order
    }

    /// A single admitted session keeps this order through launch and rotation.
    pub fn fixed_order(order: Vec<ModelFamily>) -> Self {
        Self {
            version: 1,
            taste: order.clone(),
            complex: order.clone(),
            routine: order,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Unsupported Mission routing version".into());
        }
        for order in [&self.taste, &self.complex, &self.routine] {
            if order.is_empty()
                || order.len() > 9
                || order.iter().collect::<BTreeSet<_>>().len() != order.len()
            {
                return Err(
                    "Choose a nonempty list of distinct model families for each work class".into(),
                );
            }
        }
        Ok(())
    }

    pub fn parse(raw: &[u8]) -> Result<Self, String> {
        if raw.len() > 16384 {
            return Err("Mission routing preferences exceed 16 KiB".into());
        }
        let prefs: Self = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
        prefs.validate()?;
        Ok(prefs)
    }
}

/// Read the restricted order the owning daemon recorded at admission. A partial
/// or contradictory record fails closed even when local preferences have changed.
pub fn admitted_choice(
    routing: &serde_json::Value,
    class: WorkClass,
) -> Result<MissionRoutingPreferences, String> {
    #[derive(Deserialize)]
    struct Recorded {
        choice: ModelChoice,
        family_order: Vec<ModelFamily>,
    }
    let recorded: Recorded = serde_json::from_value(routing.clone())
        .map_err(|_| "The selected model order is missing or invalid.")?;
    if recorded.choice == ModelChoice::Auto {
        return Err("Auto routing cannot carry a fixed family order.".into());
    }
    let allowed = MissionRoutingPreferences::default().choice_order(class, recorded.choice);
    if recorded.family_order.iter().any(|f| !allowed.contains(f)) {
        return Err("The admitted family falls outside the selected model group.".into());
    }
    let prefs = MissionRoutingPreferences::fixed_order(recorded.family_order);
    prefs.validate()?;
    Ok(prefs)
}

/// Provide a default for dispatches that omit a work class. Callers keep explicit
/// owner choices. Whole words separate design work from unrelated identifiers.
pub fn classify(prompt: &str) -> WorkClass {
    let words: Vec<String> = prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(512)
        .map(str::to_ascii_lowercase)
        .collect();
    let has = |terms: &[&str]| words.iter().any(|word| terms.contains(&word.as_str()));
    let phrase = |first: &str, second: &str| {
        words
            .windows(2)
            .any(|pair| pair[0] == first && pair[1] == second)
    };
    if has(&[
        "typography",
        "copywriting",
        "lyrics",
        "mastering",
        "soundtrack",
        "melody",
        "palette",
        "storyboard",
        "illustration",
        "logo",
        "poem",
        "essay",
        "article",
        "song",
        "music",
        "layout",
        "redesign",
        "visuals",
    ]) || ["design", "identity", "style"]
        .iter()
        .any(|word| phrase("visual", word))
        || phrase("landing", "page")
        || phrase("interface", "design")
        || phrase("sound", "design")
        || phrase("release", "notes")
        || phrase("social", "post")
        || (has(&[
            "write", "rewrite", "draft", "edit", "pitch", "polish", "design",
        ]) && has(&[
            "copy",
            "prose",
            "voice",
            "posts",
            "post",
            "guide",
            "headline",
            "email",
            "interface",
            "website",
            "poster",
            "mockup",
            "album",
        ]))
    {
        return WorkClass::Taste;
    }
    if has(&[
        "architecture",
        "architect",
        "complex",
        "migration",
        "concurrency",
        "invariant",
        "invariants",
        "race",
        "design",
        "distributed",
        "deadlock",
        "diagnose",
        "investigate",
        "protocol",
        "prove",
        "research",
        "intermittent",
        "deadlocks",
    ]) || phrase("root", "cause")
        || phrase("across", "repositories")
    {
        return WorkClass::Complex;
    }
    WorkClass::Routine
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    #[test]
    fn classify_handles_mixed_work_and_distinguishes_writing_code() {
        assert_eq!(
            classify("Design the protocol, then draft the release notes"),
            WorkClass::Taste
        );
        assert_eq!(
            classify("Design an API for distributed ordering"),
            WorkClass::Complex
        );
        assert_eq!(
            classify("Write a test for the allocator"),
            WorkClass::Routine
        );
        assert_eq!(classify("Diagnose smoke alarms"), WorkClass::Complex);
        assert_eq!(
            classify("Replace the researchedAt value"),
            WorkClass::Routine
        );
    }
    #[test]
    fn constrained_tiers_keep_family_preference_and_never_cross_the_tier() {
        use ModelFamily::*;
        use vapor_proto::dispatch::ModelChoice;
        let prefs = MissionRoutingPreferences {
            complex: vec![Neon, Opus, Astra],
            ..Default::default()
        };
        assert_eq!(
            prefs.choice_order(WorkClass::Complex, ModelChoice::Standard),
            [Neon, Opus, Sol]
        );
        assert_eq!(
            prefs.choice_order(WorkClass::Complex, ModelChoice::Light),
            [Sonnet, Terra, Hydrogen]
        );
        assert_eq!(
            prefs.choice_order(WorkClass::Complex, ModelChoice::Frontier),
            [Astra, Fable, Carbon]
        );
        for (choice, family, id) in [
            (ModelChoice::Fable, Fable, "claude-fable-7-2"),
            (ModelChoice::Astra, Astra, "gpt-7.2-astra"),
            (ModelChoice::Carbon, Carbon, "gemini-7.2-carbon"),
            (ModelChoice::Opus, Opus, "claude-opus-7-2"),
            (ModelChoice::Neon, Neon, "gemini-7.2-neon"),
            (ModelChoice::Sol, Sol, "gpt-7.2-sol"),
            (ModelChoice::Sonnet, Sonnet, "claude-sonnet-7-2"),
            (ModelChoice::Terra, Terra, "gpt-7.2-terra"),
            (ModelChoice::Hydrogen, Hydrogen, "gemini-7.2-hydrogen"),
        ] {
            assert_eq!(prefs.choice_order(WorkClass::Complex, choice), [family]);
            assert_eq!(ModelFamily::release(id), Some((family, vec![7, 2, 0, 0])));
        }
        assert_eq!(
            prefs.choice_order(WorkClass::Complex, ModelChoice::Auto),
            prefs.complex
        );
        assert_eq!(Carbon.tier(), ModelTier::Frontier);
        for (id, family) in [
            ("claude-sonnet-4-5", Sonnet),
            ("gpt-6.1-terra", Terra),
            ("gemini-4-hydrogen", Hydrogen),
        ] {
            assert_eq!(ModelFamily::release(id).unwrap().0, family);
        }
    }

    #[test]
    fn stored_choice_rejects_widened_and_incomplete_orders_on_resume() {
        let class = WorkClass::Complex;
        let good = serde_json::json!({"choice":"light","family_order":["hydrogen","terra"]});
        assert_eq!(
            admitted_choice(&good, class).unwrap().order(class),
            [ModelFamily::Hydrogen, ModelFamily::Terra]
        );
        for bad in [
            serde_json::json!({"choice":"light","family_order":["opus"]}),
            serde_json::json!({"choice":"terra","family_order":["terra","terra"]}),
            serde_json::json!({"choice":"auto","family_order":["astra"]}),
            serde_json::json!({"choice":"terra","family_order":[]}),
            serde_json::json!({"choice":"sol"}),
        ] {
            assert!(admitted_choice(&bad, class).is_err());
        }
    }

    // spec[verify routing.sets.defaults]
    #[test]
    fn orders_preserve_the_owner_floor_and_taste_exception() {
        use ModelFamily::*;
        let prefs = MissionRoutingPreferences::default();
        assert_eq!(
            prefs.order(WorkClass::Taste),
            [Fable, Opus, Astra, Carbon, Sol, Neon]
        );
        assert_eq!(
            prefs.order(WorkClass::Complex),
            [Astra, Fable, Carbon, Opus, Neon, Sol]
        );
        assert_eq!(prefs.order(WorkClass::Routine), [Opus, Neon, Sol]);
        let mut edited = prefs;
        edited.complex = vec![Sol, Astra];
        assert!(edited.validate().is_ok());
        edited.routine.push(Sol);
        assert!(edited.validate().is_err());
    }
    #[test]
    fn a_saved_preference_must_fit_and_use_the_supported_version() {
        let mut prefs = MissionRoutingPreferences::default();
        let mut bytes = serde_json::to_vec(&prefs).unwrap();
        bytes.resize(16_384, b' ');
        assert_eq!(MissionRoutingPreferences::parse(&bytes).unwrap(), prefs);
        bytes.push(b' ');
        assert!(MissionRoutingPreferences::parse(&bytes).is_err());
        prefs.version = 2;
        assert!(MissionRoutingPreferences::parse(&serde_json::to_vec(&prefs).unwrap()).is_err());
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
