// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The global definition: canonical bytes, the patch between versions, the seeding and
//! its refusals, and the proof that placement and the model route read the same
//! settings from the seeded definition as from today's files.

use serde_json::{Value, json};
use vapor_proto::{ProjectInfo, ProviderKind, missions::WorkClass};

use super::*;
use crate::mission_routing::{MissionRoutingPreferences, ModelFamily, classify};
use crate::{
    DEFAULT_MAX_PANES_PER_WINDOW, RexSessionInfo, RexWindowInfo, RoutingConfig, RoutingRule,
    resolve_dispatch_with_config,
};

#[test]
fn canonical_bytes_sort_keys_by_utf16_and_refuse_numbers_a_definition_cannot_hold() {
    // U+E000 sorts before U+1F600 by UTF-8 bytes and after it by UTF-16 code units.
    let doc = json!({"b": [1, {"z": true, "a": null}], "\u{e000}": 1, "\u{1f600}": 2, "a": "x\n\u{1}\"/"});
    assert_eq!(
        String::from_utf8(canonical_bytes(&doc).unwrap()).unwrap(),
        "{\"a\":\"x\\n\\u0001\\\"/\",\"b\":[1,{\"a\":null,\"z\":true}],\"\u{1f600}\":2,\"\u{e000}\":1}"
    );
    assert_eq!(
        canonical_bytes(&json!(1u64 << 53)).unwrap(),
        b"9007199254740992"
    );
    assert_eq!(
        canonical_bytes(&json!(-(1i64 << 53))).unwrap(),
        b"-9007199254740992"
    );
    for (bad, at) in [
        (json!({"x": [0, 1.5]}), "/x/1"),
        (json!({"a/b": (1u64 << 53) + 1}), "/a~1b"),
        (json!(u64::MAX), "/"),
        (json!(600.0), "/"),
    ] {
        let err = canonical_bytes(&bad).unwrap_err();
        assert!(err.starts_with(&format!("{at}: ")), "{err}");
    }
}

#[test]
fn the_patch_between_versions_turns_one_into_the_other() {
    let before =
        json!({"settings": {"placement": {"rules": [1], "buckets": {"a": ["x"]}}, "gone": 1}});
    let after = json!({"settings": {"placement": {"rules": [1, 2], "buckets": {"a": ["x"]}}, "route": {"x/y": 1}}});
    assert_eq!(
        json_patch(&before, &after),
        json!([
            {"op": "remove", "path": "/settings/gone"},
            {"op": "replace", "path": "/settings/placement/rules", "value": [1, 2]},
            {"op": "add", "path": "/settings/route", "value": {"x/y": 1}},
        ])
    );
    assert_eq!(json_patch(&after, &after), json!([]));
    assert_eq!(
        json_patch(&json!(1), &json!([1])),
        json!([{"op": "replace", "path": "", "value": [1]}])
    );
}

#[test]
fn seeding_refuses_a_value_no_setting_carries_and_names_it() {
    let refused = |routing: RoutingConfig| {
        seed_global(&TodayConfig {
            routing: Some(&routing),
            ..TodayConfig::default()
        })
        .unwrap_err()
    };
    // Today's parser refuses a cap of 0; only a configuration built in memory has one.
    let r = refused(RoutingConfig {
        max_panes_per_window: Some(0),
        ..RoutingConfig::default()
    });
    assert_eq!(
        (r.source.as_str(), r.field.as_str()),
        ("routing", "max_panes_per_window")
    );
    // A rule's own cap above 2^53 has no integer form in a definition.
    let r = refused(RoutingConfig {
        rules: vec![RoutingRule {
            max_panes_per_window: Some((1usize << 53) + 1),
            ..RoutingRule::default()
        }],
        ..RoutingConfig::default()
    });
    assert_eq!(r.source, "definition");
    assert!(
        r.message
            .starts_with("/settings/placement/rules/0/max_panes_per_window: "),
        "{r}"
    );
    // Nothing set seeds a document with no settings, and every default applies.
    let empty = seed_global(&TodayConfig::default()).unwrap();
    assert_eq!(empty.document["settings"], json!({}));
    assert_eq!(empty.document["vapor"], "definition/1");
    let r = resolve_global(&empty.document);
    assert_eq!(placement(&r).unwrap(), RoutingConfig::default());
    assert_eq!(
        class_orders(&r).unwrap(),
        MissionRoutingPreferences::default()
    );
}

/// A small deterministic generator, so the corpus is the same on every run.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, in_four: usize) -> bool {
        self.below(4) < in_four
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "deploy",
    "helm",
    "migration",
    "docs",
    "release",
    "notes",
    "fix",
    "test",
    "design",
    "api",
    "billing",
    "lyrics",
    "race",
    "logo",
    "refactor",
    "investigate",
    "cache",
    "readme",
];
const PROJECTS: &[&str] = &["vapor", "billing", "site", "scratch"];
const PROVIDERS: &[&str] = &["claude", "codex", "antigravity"];

fn quoted(words: &[&str]) -> String {
    let inner: Vec<String> = words.iter().map(|w| format!("\"{w}\"")).collect();
    format!("[{}]", inner.join(", "))
}

/// The text of a routing file, as a person writes it.
fn routing_text(g: &mut Gen) -> String {
    let mut text = String::new();
    if g.chance(2) {
        let cap = [1, 2, 3, 4, 6, 100][g.below(6)];
        text.push_str(&format!("max_panes_per_window = {cap}\n"));
    }
    if g.chance(1) {
        text.push_str(&format!("default_provider = \"{}\"\n", g.pick(PROVIDERS)));
    }
    let buckets = g.below(4);
    if buckets > 0 {
        text.push_str("[buckets]\n");
        for i in 0..buckets {
            let words = [g.pick(WORDS), g.pick(WORDS)];
            text.push_str(&format!("b{i}-{} = {}\n", g.pick(WORDS), quoted(&words)));
        }
    }
    for _ in 0..g.below(5) {
        text.push_str("[[rules]]\n");
        if g.chance(1) {
            text.push_str(&format!("project = \"{}\"\n", g.pick(PROJECTS)));
        }
        if g.chance(1) {
            text.push_str(&format!("cwd_prefix = \"/work/{}\"\n", g.pick(PROJECTS)));
        }
        if g.chance(2) {
            text.push_str(&format!("prompt_contains = {}\n", quoted(&[g.pick(WORDS)])));
        }
        if g.chance(1) {
            text.push_str(&format!("provider = \"{}\"\n", g.pick(PROVIDERS)));
        }
        for field in ["set_window", "set_pane", "set_session", "set_project"] {
            if g.chance(1) {
                text.push_str(&format!("{field} = \"{}\"\n", g.pick(WORDS)));
            }
        }
        if g.chance(1) {
            text.push_str(&format!("set_provider = \"{}\"\n", g.pick(PROVIDERS)));
        }
        if g.chance(1) {
            text.push_str(&format!("max_panes_per_window = {}\n", 1 + g.below(5)));
        }
    }
    text
}

/// The text of a mission routing file: three nonempty orders of distinct families.
fn mission_routing_text(g: &mut Gen) -> String {
    let families = ["fable", "opus", "astra", "carbon", "sol", "neon"];
    let order = |g: &mut Gen| {
        let mut pool = families.to_vec();
        let n = 1 + g.below(pool.len());
        let picked: Vec<&str> = (0..n).map(|_| pool.remove(g.below(pool.len()))).collect();
        quoted(&picked)
    };
    format!(
        "{{\"version\": 1, \"taste\": {}, \"complex\": {}, \"routine\": {}}}",
        order(g),
        order(g),
        order(g)
    )
}

fn approvals_text(g: &mut Gen) -> &'static str {
    [
        r#"{"mode": "review"}"#,
        r#"{"mode": "on", "judges": [{"provider": "codex", "model": "m"}], "timeout_secs": 2}"#,
        r#"{"mode": "maybe"}"#,
        r#"{"timeout_secs": 30}"#,
    ][g.below(4)]
}

fn rex_sessions(g: &mut Gen) -> Vec<RexSessionInfo> {
    (0..g.below(4))
        .map(|s| {
            let project = PROJECTS[s % PROJECTS.len()];
            RexSessionInfo {
                id: format!("s{s}"),
                label: project.to_owned(),
                cwd: g.chance(2).then(|| format!("/work/{project}")),
                windows: (0..g.below(4))
                    .map(|w| RexWindowInfo {
                        id: format!("s{s}w{w}"),
                        label: Some(g.pick(WORDS).to_owned()),
                        block_ids: (0..g.below(7)).map(|b| format!("s{s}w{w}b{b}")).collect(),
                        slots: Vec::new(),
                    })
                    .collect(),
            }
        })
        .collect()
}

/// One recorded dispatch: what was asked and what Rex showed at the time.
struct Dispatch {
    prompt: String,
    project: Option<&'static str>,
    cwd: Option<String>,
    provider: Option<ProviderKind>,
    sessions: Vec<RexSessionInfo>,
}

fn dispatch(g: &mut Gen) -> Dispatch {
    let mut words: Vec<&str> = (0..1 + g.below(6)).map(|_| g.pick(WORDS)).collect();
    if g.chance(1) {
        words.insert(0, ["@vapor", "@billing", "@site"][g.below(3)]);
    }
    Dispatch {
        prompt: words.join(" "),
        project: g.chance(1).then(|| PROJECTS[g.below(PROJECTS.len())]),
        cwd: g
            .chance(1)
            .then(|| format!("/work/{}", PROJECTS[g.below(PROJECTS.len())])),
        provider: g.chance(1).then(|| {
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ][g.below(3)]
        }),
        sessions: rex_sessions(g),
    }
}

fn known_projects() -> Vec<ProjectInfo> {
    PROJECTS
        .iter()
        .map(|name| ProjectInfo {
            facet_id: String::new(),
            facets: Default::default(),
            name: (*name).to_owned(),
            path: format!("/work/{name}"),
            active_rex_session: false,
            host_id: None,
            worktree_of: None,
        })
        .collect()
}

pub(super) const CONFIGS: usize = 48;
pub(super) const DISPATCHES_PER_CONFIG: usize = 40;

/// Over a corpus of generated files and recorded dispatches, today's readers of the files
/// and the same router reading the seeded global definition's resolved settings give the
/// same placement (bucket, Rex session, window, pane, and provider) for every dispatch,
/// and the same family order, which is all the model route reads of the settings, for
/// every work class.
#[test]
fn placement_and_model_route_read_the_same_from_the_seeded_definition_as_from_the_files() {
    let mut g = Gen(0x9e37_79b9_7f4a_7c15);
    let projects = known_projects();
    let classes = [WorkClass::Taste, WorkClass::Complex, WorkClass::Routine];
    let (mut compared, mut with_rules, mut per_class) = (0, 0, [0usize; 3]);
    for config in 0..CONFIGS {
        // Today's readers, over the files' text.
        let routing_text = routing_text(&mut g);
        let file_routing = RoutingConfig::parse_toml(&routing_text)
            .unwrap_or_else(|e| panic!("{e}\n{routing_text}"));
        let orders_text = (config % 4 != 0).then(|| mission_routing_text(&mut g));
        let file_orders = orders_text.as_ref().map(|t| {
            MissionRoutingPreferences::parse(t.as_bytes()).unwrap_or_else(|e| panic!("{e}\n{t}"))
        });
        let approvals = serde_json::from_str::<TodayApprovals>(approvals_text(&mut g)).unwrap();

        // The seeded definition, through its stored bytes.
        let seeded = seed_global(&TodayConfig {
            routing: Some(&file_routing),
            mission_routing: file_orders.as_ref(),
            approvals: Some(Ok(&approvals)),
        })
        .unwrap_or_else(|r| panic!("{r}\n{routing_text}"));
        let stored: Value = serde_json::from_slice(&seeded.bytes).unwrap();
        let resolved = resolve_global(&stored);
        assert!(resolved.problems.is_empty(), "{:?}", resolved.problems);
        let scoped_routing = placement(&resolved).unwrap();
        let scoped_orders = class_orders(&resolved).unwrap();
        with_rules += usize::from(!file_routing.rules.is_empty());

        let file_orders = file_orders.unwrap_or_default();
        for class in classes {
            assert_eq!(scoped_orders.order(class), file_orders.order(class));
        }
        for _ in 0..DISPATCHES_PER_CONFIG {
            let d = dispatch(&mut g);
            let route = |config: &RoutingConfig| {
                resolve_dispatch_with_config(
                    &d.prompt,
                    d.project,
                    d.cwd.as_deref(),
                    d.provider,
                    &projects,
                    &d.sessions,
                    "/work",
                    DEFAULT_MAX_PANES_PER_WINDOW,
                    config,
                )
            };
            assert_eq!(
                route(&scoped_routing),
                route(&file_routing),
                "{}\n{routing_text}",
                d.prompt
            );
            let class = classify(&d.prompt);
            per_class[classes.iter().position(|c| *c == class).unwrap()] += 1;
            let families: &[ModelFamily] = scoped_orders.order(class);
            assert_eq!(families, file_orders.order(class));
            compared += 1;
        }
    }
    assert_eq!(compared, CONFIGS * DISPATCHES_PER_CONFIG);
    // The corpus reaches rules, and every work class.
    assert!(with_rules > CONFIGS / 2, "{with_rules}");
    assert!(per_class.iter().all(|n| *n > 50), "{per_class:?}");
}
