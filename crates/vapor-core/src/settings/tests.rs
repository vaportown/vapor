// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::collections::BTreeMap;

use proptest::prelude::*;
use serde_json::{Map, Value, json};

use super::*;
use crate::RoutingConfig;
use crate::mission_routing::{MissionRoutingPreferences, ModelFamily};

/// A key's pointer by its dotted name.
fn p(name: &str) -> String {
    pointer(key(name).expect(name))
}

fn doc_with(key: &Key, value: Value) -> Value {
    let mut root = json!({});
    insert_at(&mut root, key.path, value);
    root
}

fn with_layer(layer: Layer, doc: &Value) -> Layers<'_> {
    let mut layers = Layers::default();
    layers.set(layer, Some(doc));
    layers
}

/// A valid value of a shape; different `variant`s give different values.
fn sample_shape(shape: &Shape, variant: i64) -> Value {
    match shape {
        Shape::Bool => json!(variant % 2 == 1),
        Shape::Int { min, max } => json!((min + variant).min(*max)),
        Shape::Str => json!(format!("s{variant}")),
        Shape::Word(words) => json!(words[(variant as usize + 1) % words.len()]),
        Shape::List(item) => json!([sample_shape(item, variant)]),
        Shape::Record { fields, .. } => Value::Object(
            fields
                .iter()
                .map(|f| (f.name.to_owned(), sample_shape(&f.shape, variant)))
                .collect(),
        ),
        Shape::Map(item) => json!({ format!("k{variant}"): sample_shape(item, variant) }),
        Shape::Checked(..) => unreachable!("checked shapes have their own samples"),
    }
}

/// A valid value of a key; `variant`s 0 and 1 differ.
fn sample(key: &Key, variant: i64) -> Value {
    let v = variant;
    match key.name {
        "route.project" => json!(format!("project/p_{v}")),
        "route.cwd" => json!(format!("/work/{v}")),
        "route.class_orders" => {
            if v == 0 {
                json!({"taste": ["opus"], "routine": ["sol", "opus"]})
            } else {
                json!({"taste": ["sol"], "complex": ["astra"]})
            }
        }
        "placement.buckets" => json!({ format!("b{v}"): [format!("w{v}")] }),
        "placement.rules" => json!([{"set_window": format!("w{v}")}]),
        // The manager's set must stay inside the mid set.
        "route.manager" => json!({"set": "mid", "effort": EFFORTS[v as usize + 1]}),
        _ => sample_shape(&key.shape, v),
    }
}

fn merge_plain(base: &mut Value, nearer: &Value) {
    match (base, nearer) {
        (Value::Object(b), Value::Object(n)) => {
            for (k, v) in n {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_plain(existing, v);
                    }
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, n) => *b = n.clone(),
    }
}

/// What the merge rule says the value of `values`, farthest first, is.
fn expected(key: &Key, values: &[Value]) -> Option<Value> {
    let mut all: Vec<Value> = key.default.map(|d| d()).into_iter().collect();
    all.extend(values.iter().cloned());
    match key.merge {
        Merge::Replace => all.last().cloned(),
        Merge::ByKey => {
            let mut it = all.into_iter();
            let mut acc = it.next()?;
            for v in it {
                merge_plain(&mut acc, &v);
            }
            Some(acc)
        }
        Merge::Collect => Some(Value::Array(
            all.iter()
                .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                .collect(),
        )),
    }
}

#[test]
fn the_table_is_consistent() {
    let mut names = std::collections::BTreeSet::new();
    for key in KEYS {
        assert!(names.insert(key.name), "{} twice", key.name);
        assert_eq!(key.name, key.path.join("."), "{}", key.name);
        assert!(!key.scopes.is_empty(), "{}", key.name);
        if let Some(d) = key.default {
            let at = pointer(key);
            assert_eq!(check(&key.shape, &d(), &at), Ok(()), "{} default", key.name);
        }
        assert_eq!(
            key.spend_bearing,
            !matches!(key.wider, Wider::Never),
            "{}",
            key.name
        );
        if key.merge == Merge::Collect {
            assert!(matches!(key.shape, Shape::List(_)), "{}", key.name);
        }
        for v in 0..2 {
            assert_eq!(
                check(&key.shape, &sample(key, v), "/"),
                Ok(()),
                "{}",
                key.name
            );
        }
        assert_ne!(sample(key, 0), sample(key, 1), "{}", key.name);
        // No key's path is a prefix of another's, so a document names one key per path.
        for other in KEYS {
            if other.name != key.name {
                assert!(
                    !other.path.starts_with(key.path),
                    "{} {}",
                    key.name,
                    other.name
                );
            }
        }
    }
    assert_eq!(KEYS.len(), 44);
    assert_eq!(KEYS.iter().filter(|k| k.spend_bearing).count(), 37);
}

// spec[verify definition.scopes]
// spec[verify settings.resolve.layers+2]
// spec[verify settings.resolve.set-by]
#[test]
fn every_key_by_default_by_each_layer_alone_and_by_each_pair() {
    for key in KEYS {
        // Default only.
        let r = resolve(&Layers::default());
        assert_eq!(
            r.value(&pointer(key)).cloned(),
            key.default.map(|d| d()),
            "{}",
            key.name
        );
        assert_eq!(
            r.nearest(&pointer(key)),
            key.default.map(|_| Layer::Default),
            "{}",
            key.name
        );
        assert!(r.problems.is_empty(), "{:?}", r.problems);

        // Each layer alone.
        for layer in Layer::SUPPLIED {
            let a = sample(key, 0);
            let doc = doc_with(key, a.clone());
            let r = resolve(&with_layer(layer, &doc));
            let allowed = key.scopes.contains(&layer.scope().unwrap());
            if allowed {
                assert!(
                    r.problems.is_empty(),
                    "{} {layer:?}: {:?}",
                    key.name,
                    r.problems
                );
                assert_eq!(
                    r.value(&pointer(key)).cloned(),
                    expected(key, &[a]),
                    "{}",
                    key.name
                );
                assert_eq!(
                    r.nearest(&pointer(key)),
                    Some(layer),
                    "{} {layer:?}",
                    key.name
                );
            } else {
                assert_eq!(
                    r.problems,
                    vec![Problem {
                        layer,
                        path: pointer(key),
                        kind: ProblemKind::NotAllowedAtScope {
                            allowed: key.scopes.to_vec()
                        },
                    }],
                    "{} {layer:?}",
                    key.name
                );
                assert_eq!(r.value(&pointer(key)).cloned(), key.default.map(|d| d()));
            }
        }

        // Each pair of allowed layers: the nearer wins by the merge rule.
        let allowed: Vec<Layer> = Layer::SUPPLIED
            .into_iter()
            .filter(|l| key.scopes.contains(&l.scope().unwrap()))
            .collect();
        for (i, far) in allowed.iter().enumerate() {
            for near in &allowed[i + 1..] {
                let (a, b) = (sample(key, 0), sample(key, 1));
                let (da, db) = (doc_with(key, a.clone()), doc_with(key, b.clone()));
                let mut layers = Layers::default();
                layers.set(*far, Some(&da));
                layers.set(*near, Some(&db));
                let r = resolve(&layers);
                assert!(r.problems.is_empty(), "{}: {:?}", key.name, r.problems);
                assert_eq!(
                    r.value(&pointer(key)).cloned(),
                    expected(key, &[a, b]),
                    "{}",
                    key.name
                );
                assert_eq!(
                    r.nearest(&pointer(key)),
                    Some(*near),
                    "{} {far:?} {near:?}",
                    key.name
                );
            }
        }
    }
}

#[test]
fn objects_merge_key_by_key_and_the_pin_replaces_whole() {
    let global = json!({"route": {"thresholds": {"taste": 500}, "pin": {"harness": "codex"},
                                  "sets": {"mid": {"families": ["sol"]}}},
                        "fuel": {"budgets": [{"id": "day", "kind": "day", "limit_fuel": 100, "on_cross": "stop"}]}});
    let mission = json!({"route": {"thresholds": {"parallel": 900}, "pin": {"model": "gpt-7-sol"},
                                   "sets": {"mid": {"order": "strict"}}},
                         "fuel": {"budgets": [{"id": "day", "kind": "day", "limit_fuel": 40, "on_cross": "stop"}]}});
    let r = resolve(&Layers {
        global: Some(&global),
        mission: Some(&mission),
        ..Layers::default()
    });
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(
        r.value(&p("route.thresholds")),
        Some(&json!({"taste": 500, "complexity": 700, "parallel": 900}))
    );
    assert_eq!(r.set_by["/route/thresholds/taste"], Layer::Global);
    assert_eq!(r.set_by["/route/thresholds/complexity"], Layer::Default);
    assert_eq!(r.set_by["/route/thresholds/parallel"], Layer::Mission);
    // A harness pinned by one scope never combines with a model pinned by another.
    assert_eq!(
        r.value(&p("route.pin")),
        Some(&json!({"model": "gpt-7-sol"}))
    );
    assert_eq!(r.set_by["/route/pin"], Layer::Mission);
    // A set merges by field; its families list replaces whole.
    assert_eq!(
        r.value(&p("route.sets")).unwrap()["mid"],
        json!({"families": ["sol"], "order": "strict"})
    );
    assert_eq!(r.set_by["/route/sets/mid/families"], Layer::Global);
    assert_eq!(r.set_by["/route/sets/mid/order"], Layer::Mission);
    // Budgets are collected from every layer, each with its own layer.
    assert_eq!(
        r.value(&p("fuel.budgets"))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(r.set_by["/fuel/budgets/0"], Layer::Global);
    assert_eq!(r.set_by["/fuel/budgets/1"], Layer::Mission);
    assert_eq!(r.values["route"]["thresholds"]["parallel"], json!(900));
    // Hook points are one segment although their names hold dots.
    let hooks = json!({"hooks": {"session.route": "my-router"}});
    let r = resolve(&with_layer(Layer::Project, &hooks));
    assert_eq!(
        r.value(&p("hooks.session.route")),
        Some(&json!("my-router"))
    );
    assert_eq!(r.set_by["/hooks/session.route"], Layer::Project);
}

#[test]
fn problems_are_reported_as_data_and_the_value_is_ignored() {
    let global = json!({
        "route": {"thresholds": {"taste": 6.5}, "effort": "ultra", "nope": 1, "pin": {}},
        "approvals": {"mode": null},
        "placement": 5,
        "spare_capacity": true,
        "colour": "blue"
    });
    let mission = json!({"route": {"manager": {"set": "best"}}});
    let not_an_object = json!([1, 2]);
    let r = resolve(&Layers {
        global: Some(&global),
        mission: Some(&mission),
        session: Some(&not_an_object),
        ..Layers::default()
    });
    let wrong = |layer, path: &str, expected: &str| Problem {
        layer,
        path: path.into(),
        kind: ProblemKind::WrongType {
            expected: expected.into(),
        },
    };
    assert_eq!(
        r.problems,
        vec![
            wrong(Layer::Global, "/approvals/mode", "one of off, review, auto"),
            Problem {
                layer: Layer::Global,
                path: "/colour".into(),
                kind: ProblemKind::UnknownKey
            },
            wrong(Layer::Global, "/placement", "an object"),
            wrong(
                Layer::Global,
                "/route/effort",
                "one of minimal, low, medium, high, xhigh, persistent, max",
            ),
            Problem {
                layer: Layer::Global,
                path: "/route/nope".into(),
                kind: ProblemKind::UnknownKey
            },
            wrong(
                Layer::Global,
                "/route/pin",
                "an object with at least one field"
            ),
            wrong(
                Layer::Global,
                "/route/thresholds/taste",
                "an integer from 0 to 1000"
            ),
            Problem {
                layer: Layer::Global,
                path: "/spare_capacity".into(),
                kind: ProblemKind::NotAllowedAtScope {
                    allowed: vec![Scope::Mission]
                }
            },
            Problem {
                layer: Layer::Mission,
                path: "/route/manager/set".into(),
                kind: ProblemKind::ManagerSetOutsideMid { set: "best".into() }
            },
            wrong(Layer::Session, "", "an object"),
        ]
    );
    assert_eq!(r.value(&p("approvals.mode")), Some(&json!("auto")));
    assert_eq!(r.nearest(&p("route.thresholds")), Some(Layer::Default));
    assert_eq!(r.value(&p("route.pin")), None);
    // The manager value is reported and ignored: the next layer's applies.
    assert_eq!(
        r.value(&p("route.manager")),
        Some(&json!({"set": "mid", "effort": "medium"}))
    );
}

/// The stable-domain example: a mission that pins another harness at a higher effort
/// than the global default, under a global scope seeded from today's configuration.
#[test]
fn stable_domain_example_reports_the_mission_for_its_keys_and_global_for_the_rest() {
    let routing = RoutingConfig::parse_toml(DOCS_ROUTING_TOML).unwrap();
    let seeded = from_today(&TodayConfig {
        routing: Some(&routing),
        ..TodayConfig::default()
    });
    let billing = json!({
        "route": {"pin": {"harness": "codex"}, "effort": "high",
                  "manager": {"set": "mid", "effort": "medium"}},
        "placement": {"bucket": "billing"},
        "hooks": {"session.route": "builtin"},
        "manager": {"mode": "judge"},
        "limits": {"max_parallel": 2, "starts_per_hour": 6},
        "fuel": {"budgets": [{"id": "day", "kind": "day", "limit_fuel": 40, "on_cross": "stop"}]}
    });
    let before = resolve(&Layers {
        global: Some(&seeded.settings),
        ..Layers::default()
    });
    let after = resolve(&Layers {
        global: Some(&seeded.settings),
        mission: Some(&billing),
        ..Layers::default()
    });
    assert!(after.problems.is_empty(), "{:?}", after.problems);
    assert_eq!(
        after.value(&p("route.pin")),
        Some(&json!({"harness": "codex"}))
    );
    assert_eq!(after.value(&p("route.effort")), Some(&json!("high")));
    for name in [
        "route.pin",
        "route.effort",
        "placement.bucket",
        "manager.mode",
    ] {
        assert_eq!(after.nearest(&p(name)), Some(Layer::Mission), "{name}");
    }
    for name in [
        "placement.rules",
        "placement.buckets",
        "placement.default_provider",
        "placement.max_panes_per_window",
    ] {
        assert_eq!(after.nearest(&p(name)), Some(Layer::Global), "{name}");
    }
    for (at, setting) in &after.keys {
        if billing.pointer(at).is_none() {
            assert_ne!(setting.nearest, Some(Layer::Mission), "{at}");
        }
    }

    let changes: BTreeMap<_, _> = compare_definition(&before, &after)
        .into_iter()
        .map(|c| (c.key.clone(), c))
        .collect();
    let widened = |name: &str| changes[&p(name)].wider;
    assert!(widened("route.pin"));
    assert!(widened("route.effort"));
    assert!(widened("manager.mode"));
    // Setting the manager is wider even at its default value.
    assert!(changes[&p("route.manager")].newly_set && widened("route.manager"));
    // A pinned lower limit still fixes it against a later global change.
    assert!(widened("limits.max_parallel"));
    assert!(!widened("hooks.session.route"));
    assert!(!widened("fuel.budgets"));
    assert!(!widened("placement.bucket"));
    assert!(!changes[&p("placement.bucket")].spend_bearing);
}

/// One golden row per key: default, scopes (G, P, M, S), spend-bearing, person-only at
/// session scope, and merge rule (R replace, K by key, C collect). Pinned by hand from
/// the design's table, so a changed default, scope, or flag fails here.
#[rustfmt::skip]
fn golden_rows() -> Vec<(&'static str, Value, &'static str, bool, bool, char)> {
    let hook = |name| (name, json!("builtin"), "GPM", true, false, 'R');
    vec![
        ("route.pin", Value::Null, "GPMS", true, true, 'R'),
        ("route.effort", Value::Null, "GPMS", true, false, 'R'),
        ("route.effort_levels", json!({"light_below": 300, "light": "medium", "default": "high", "hard": "xhigh", "ceiling": "xhigh"}), "GPM", true, false, 'K'),
        ("route.sets", json!({"tasteful": {"families": ["fable", "opus"], "order": "strict"},
                              "best": {"families": ["fable", "astra", "carbon"], "order": "balanced"},
                              "mid": {"families": ["sol", "opus", "neon"], "order": "balanced"}}), "GPM", true, false, 'K'),
        ("route.thresholds", json!({"taste": 600, "complexity": 700, "parallel": 700}), "GPM", true, false, 'K'),
        ("route.ultra", json!({"auto": true, "lead": "mid", "lanes": "mid", "auto_max_size": "medium",
                               "caps": {"small": 4, "medium": 8, "large": 16}, "per_login": 1,
                               "headroom": {"primary_used_below": 50, "weekly_used_below": 80}}), "GPM", true, false, 'K'),
        ("route.limits", json!({"cross_provider": true, "step_down": true, "extra_billing": "never", "ultra_without": "continue"}), "G", true, false, 'K'),
        ("route.grader", json!({"order": ["local", "harness", "keywords"], "escalate": true, "deadline_secs": 8, "low_confidence_below": 50}), "GP", false, false, 'K'),
        ("route.switch", json!({"expire_secs": 600}), "GP", false, false, 'K'),
        ("route.explore", json!({"rate": 0}), "GP", false, false, 'K'),
        ("route.manager", json!({"set": "mid", "effort": "medium"}), "GM", true, false, 'K'),
        ("route.project", Value::Null, "GPM", true, false, 'R'),
        ("route.cwd", Value::Null, "GPM", true, false, 'R'),
        ("route.work_class", Value::Null, "M", true, false, 'R'),
        ("route.class_orders", json!({"taste": ["fable", "opus", "astra", "carbon", "sol", "neon"],
                                      "complex": ["astra", "fable", "carbon", "opus", "neon", "sol"],
                                      "routine": ["opus", "neon", "sol"]}), "GPM", true, false, 'K'),
        ("spare_capacity", json!(false), "M", true, false, 'R'),
        ("placement.buckets", json!({}), "GP", false, false, 'K'),
        ("placement.max_panes_per_window", json!(4), "GP", false, false, 'R'),
        ("placement.default_provider", Value::Null, "GP", true, false, 'R'),
        ("placement.rules", json!([]), "GP", false, false, 'R'),
        ("placement.bucket", Value::Null, "M", false, false, 'R'),
        hook("hooks.session.route"),
        hook("hooks.harness.select"),
        hook("hooks.session.name"),
        hook("hooks.harness.claim_reset.claude"),
        hook("hooks.harness.claim_reset.codex"),
        hook("hooks.harness.claim_reset.antigravity"),
        hook("hooks.trigger.fire"),
        hook("hooks.notification.deliver"),
        hook("hooks.mission.run.authorize"),
        ("approvals.mode", json!("auto"), "GPMS", true, true, 'R'),
        ("approvals.judge", json!({}), "GPM", true, false, 'K'),
        ("manager.mode", json!("none"), "PM", true, false, 'R'),
        ("manager.wakes", json!(["mission.started", "child.exited", "child.stalled", "child.deadline",
                                 "timer.fired", "decision.answered", "mailbox.overflow"]), "PM", true, false, 'R'),
        ("limits.max_parallel", json!(4), "GPM", true, false, 'R'),
        ("files.max_file_bytes", json!(1i64 << 30), "G", true, false, 'R'),
        ("limits.unattended", json!(8), "G", true, false, 'R'),
        ("limits.starts_per_hour", json!(12), "GPM", true, false, 'R'),
        ("limits.max_restarts", json!(3), "GPM", true, false, 'R'),
        ("limits.restart_window_secs", json!(3600), "GPM", true, false, 'R'),
        ("limits.steps_per_minute", json!(120), "GPM", true, false, 'R'),
        ("limits.stall_secs", json!(1800), "GPMS", true, false, 'R'),
        ("limits.deadline_secs", Value::Null, "GPMS", true, false, 'R'),
        ("fuel.budgets", json!([]), "GPM", true, false, 'C'),
    ]
}

#[test]
fn the_table_matches_its_golden_rows() {
    let rows = golden_rows();
    assert_eq!(rows.len(), KEYS.len());
    for (key, (name, default, scopes, spend, person, merge)) in KEYS.iter().zip(rows) {
        assert_eq!(key.name, name);
        assert_eq!(
            key.default.map(|d| d()).unwrap_or(Value::Null),
            default,
            "{name}"
        );
        let letters: String = key
            .scopes
            .iter()
            .map(|s| match s {
                Scope::Global => 'G',
                Scope::Project => 'P',
                Scope::Mission => 'M',
                Scope::Session => 'S',
            })
            .collect();
        assert_eq!(letters, scopes, "{name}");
        assert_eq!(key.spend_bearing, spend, "{name}");
        assert_eq!(key.session_person_only, person, "{name}");
        let m = match key.merge {
            Merge::Replace => 'R',
            Merge::ByKey => 'K',
            Merge::Collect => 'C',
        };
        assert_eq!(m, merge, "{name}");
    }
    let not_spend: Vec<_> = KEYS
        .iter()
        .filter(|k| !k.spend_bearing)
        .map(|k| k.name)
        .collect();
    assert_eq!(
        not_spend,
        [
            "route.grader",
            "route.switch",
            "route.explore",
            "placement.buckets",
            "placement.max_panes_per_window",
            "placement.rules",
            "placement.bucket"
        ]
    );
}

/// For every spend-bearing leaf: changing `narrow` to `wide` is wider; the reverse is
/// wider only where the rule says any change is.
#[rustfmt::skip]
#[test]
fn wider_both_ways_for_every_spend_bearing_leaf() {
    let day = |limit: i64, cross: &str| json!([{"id": "day", "kind": "day", "limit_fuel": limit, "on_cross": cross}]);
    let mut rows: Vec<(&str, Value, Value, bool)> = vec![
        ("route.pin", json!({"harness": "a"}), json!({"harness": "b"}), true),
        ("route.pin", json!({"harness": "a"}), json!({"harness": "a", "model": "m"}), true),
        ("route.effort", json!("high"), json!("xhigh"), false),
        ("route.effort", json!("minimal"), json!("low"), false),
        ("route.effort", json!("xhigh"), json!("max"), false),
        ("route.effort_levels", json!({"light_below": 300}), json!({"light_below": 200}), false),
        ("route.effort_levels", json!({"light": "medium"}), json!({"light": "high"}), false),
        ("route.effort_levels", json!({"default": "high"}), json!({"default": "xhigh"}), false),
        ("route.effort_levels", json!({"hard": "high"}), json!({"hard": "xhigh"}), false),
        ("route.effort_levels", json!({"ceiling": "high"}), json!({"ceiling": "max"}), false),
        ("route.sets", json!({"mid": {"families": ["sol"]}}), json!({"mid": {"families": ["sol", "fable"]}}), false),
        ("route.sets", json!({"mid": {"families": ["sol", "opus"]}}), json!({"mid": {"families": ["opus", "sol"]}}), true),
        ("route.sets", json!({"mid": {"order": "balanced"}}), json!({"mid": {"order": "strict"}}), true),
        ("route.sets", json!({}), json!({"new": {"families": []}}), false),
        ("route.thresholds", json!({"taste": 600}), json!({"taste": 500}), false),
        ("route.thresholds", json!({"complexity": 700}), json!({"complexity": 0}), false),
        ("route.thresholds", json!({"parallel": 700}), json!({"parallel": 699}), false),
        ("route.ultra", json!({"auto": false}), json!({"auto": true}), false),
        ("route.ultra", json!({"lead": "mid"}), json!({"lead": "best"}), false),
        ("route.ultra", json!({"lanes": "mid"}), json!({"lanes": "best"}), false),
        ("route.ultra", json!({"auto_max_size": "medium"}), json!({"auto_max_size": "large"}), false),
        ("route.ultra", json!({"caps": {"small": 4}}), json!({"caps": {"small": 5}}), false),
        ("route.ultra", json!({"caps": {"medium": 8}}), json!({"caps": {"medium": 9}}), false),
        ("route.ultra", json!({"caps": {"large": 16}}), json!({"caps": {"large": 32}}), false),
        ("route.ultra", json!({"per_login": 1}), json!({"per_login": 2}), false),
        ("route.ultra", json!({"headroom": {"primary_used_below": 50}}), json!({"headroom": {"primary_used_below": 60}}), false),
        ("route.ultra", json!({"headroom": {"weekly_used_below": 80}}), json!({"headroom": {"weekly_used_below": 90}}), false),
        ("route.limits", json!({"cross_provider": true}), json!({"cross_provider": false}), true),
        ("route.limits", json!({"step_down": true}), json!({"step_down": false}), true),
        ("route.limits", json!({"extra_billing": "never"}), json!({"extra_billing": "person"}), true),
        ("route.limits", json!({"ultra_without": "continue"}), json!({"ultra_without": "stop"}), true),
        ("route.manager", json!({"set": "mid"}), json!({"set": "other"}), true),
        ("route.manager", json!({"effort": "medium"}), json!({"effort": "high"}), false),
        ("route.project", json!("project/a"), json!("project/b"), true),
        ("route.cwd", json!("/work/a"), json!("/work/b"), true),
        ("route.work_class", json!("routine"), json!("taste"), false),
        ("route.work_class", json!("routine"), json!("complex"), false),
        ("route.class_orders", json!({"taste": ["opus", "fable"]}), json!({"taste": ["fable", "opus"]}), true),
        ("route.class_orders", json!({"complex": ["astra"]}), json!({"complex": ["astra", "fable"]}), false),
        ("route.class_orders", json!({"routine": ["opus", "sol"]}), json!({"routine": ["sol", "opus"]}), true),
        ("spare_capacity", json!(false), json!(true), false),
        ("placement.default_provider", json!("claude"), json!("codex"), true),
        ("approvals.mode", json!("off"), json!("review"), false),
        ("approvals.mode", json!("review"), json!("auto"), false),
        ("approvals.judge", json!({}), json!({"timeout_secs": 9}), false),
        ("approvals.judge", json!({"timeout_secs": 9}), json!({"timeout_secs": 10}), true),
        ("manager.mode", json!("none"), json!("judge"), false),
        ("manager.wakes", json!(["child.exited"]), json!(["child.exited", "timer.fired"]), false),
        ("limits.max_parallel", json!(2), json!(3), false),
        ("files.max_file_bytes", json!(1000), json!(1001), false),
        ("limits.unattended", json!(8), json!(9), false),
        ("limits.starts_per_hour", json!(12), json!(13), false),
        ("limits.max_restarts", json!(3), json!(4), false),
        ("limits.restart_window_secs", json!(3600), json!(60), false),
        ("limits.steps_per_minute", json!(60), json!(120), false),
        ("limits.stall_secs", json!(1800), json!(60), false),
        ("limits.deadline_secs", json!(60), json!(600), false),
        ("fuel.budgets", day(40, "stop"), day(50, "stop"), false),
        ("fuel.budgets", day(40, "stop"), day(40, "debt"), false),
        ("fuel.budgets", day(40, "stop"), json!([]), false),
    ];
    for k in KEYS.iter().filter(|k| k.name.starts_with("hooks.")) {
        rows.push((k.name, json!("builtin"), json!("my-provider"), false));
    }
    for k in KEYS.iter().filter(|k| k.spend_bearing) {
        assert!(rows.iter().any(|r| r.0 == k.name), "{} has no row", k.name);
    }
    for (name, narrow, wide, back) in rows {
        let k = key(name).unwrap();
        assert!(wider(k, Some(&narrow), Some(&wide)), "{name}: {narrow} to {wide}");
        assert_eq!(wider(k, Some(&wide), Some(&narrow)), back, "{name}: {wide} to {narrow}");
    }
    // A key that is not spend-bearing never widens.
    for k in KEYS.iter().filter(|k| !k.spend_bearing) {
        assert!(!wider(k, Some(&json!(1)), Some(&json!(2))), "{}", k.name);
    }
}

#[test]
fn wider_fails_closed_on_values_it_cannot_order() {
    let w = |name: &str, b: Option<Value>, a: Option<Value>| {
        wider(key(name).unwrap(), b.as_ref(), a.as_ref())
    };
    // Unknown words and wrong types on either side.
    assert!(w("route.effort", Some(json!("high")), Some(json!("bogus"))));
    assert!(w("route.effort", Some(json!("bogus")), Some(json!("low"))));
    assert!(w("approvals.mode", Some(json!("auto")), Some(json!(1))));
    assert!(w("limits.max_parallel", Some(json!(4)), Some(json!(2.5))));
    // No overflow: the most negative integer on a lower-is-wider key.
    assert!(w(
        "limits.restart_window_secs",
        Some(json!(5)),
        Some(json!(i64::MIN))
    ));
    assert!(!w(
        "limits.restart_window_secs",
        Some(json!(i64::MIN)),
        Some(json!(5))
    ));
    assert!(w(
        "limits.stall_secs",
        Some(json!(i64::MAX)),
        Some(json!(i64::MIN))
    ));
    // Lists, maps, records, and budgets of the wrong shape.
    assert!(w("manager.wakes", None, Some(json!("x"))));
    assert!(w(
        "manager.wakes",
        Some(json!(["a"])),
        Some(json!({"a": 1}))
    ));
    assert!(w(
        "route.class_orders",
        Some(json!({"taste": ["opus"]})),
        Some(json!({"taste": "opus"}))
    ));
    assert!(w("route.sets", Some(json!({})), Some(json!([1]))));
    assert!(w(
        "route.thresholds",
        Some(json!({"taste": 600})),
        Some(json!(600))
    ));
    assert!(w("fuel.budgets", Some(json!([])), Some(json!("x"))));
    assert!(w("fuel.budgets", None, Some(json!([{"id": "day"}]))));
    assert!(w(
        "fuel.budgets",
        Some(json!([{"id": "day", "kind": "day", "on_cross": "stop"}])),
        Some(json!([]))
    ));
    // Called directly, a budget row the resolver would refuse is wider wherever it
    // appears: a newly added row or one matching an earlier budget.
    let row = |id: &str, limit: i64, cross: &str| json!({"id": id, "kind": "day", "limit_fuel": limit, "on_cross": cross});
    for bad in [row("a", 1, "maybe"), row("a", -1, "stop"), row("a", 0, "")] {
        assert!(w("fuel.budgets", None, Some(json!([bad]))), "{bad}");
        assert!(
            w(
                "fuel.budgets",
                Some(json!([row("day", 40, "stop")])),
                Some(json!([row("day", 40, "stop"), bad]))
            ),
            "{bad}"
        );
    }
    assert!(w(
        "fuel.budgets",
        Some(json!([row("day", 40, "stop")])),
        Some(json!([row("day", -5, "stop")]))
    ));
    assert!(w(
        "fuel.budgets",
        Some(json!([row("day", 40, "debt")])),
        Some(json!([row("day", 40, "never")]))
    ));
    // Well-formed added rows, including a limit of 0, still narrow.
    assert!(!w("fuel.budgets", None, Some(json!([row("a", 0, "stop")]))));
    assert!(!w(
        "fuel.budgets",
        Some(json!([row("day", 40, "stop")])),
        Some(json!([row("day", 40, "stop"), row("week", 90, "debt")]))
    ));
    // Setting and clearing.
    assert!(w("route.effort", None, Some(json!("minimal"))));
    assert!(w("route.pin", Some(json!({"model": "m"})), None));
    assert!(w("limits.deadline_secs", Some(json!(600)), None));
    assert!(!w("limits.deadline_secs", None, Some(json!(600))));
    assert!(w("limits.deadline_secs", None, Some(json!("soon"))));
}

#[test]
fn the_child_and_start_layers_are_compared_like_the_mission() {
    // A mission-only key is refused in a child template: the child layer is session scope.
    let child = json!({"route": {"work_class": "taste"}, "spare_capacity": true});
    let r = resolve(&with_layer(Layer::Child, &child));
    assert_eq!(r.problems.len(), 2);
    assert!(
        r.problems
            .iter()
            .all(|p| matches!(p.kind, ProblemKind::NotAllowedAtScope { .. }))
    );

    let mission = json!({"route": {"effort": "medium"}});
    let base = Layers {
        mission: Some(&mission),
        ..Layers::default()
    };
    let before = resolve(&base);
    // A child template that newly sets a key, even at the value it resolved to before.
    let same = json!({"approvals": {"mode": "auto"}});
    let after = resolve(&Layers {
        child: Some(&same),
        ..base
    });
    let changes = compare_definition(&before, &after);
    assert_eq!(changes.len(), 1);
    assert!(changes[0].newly_set && changes[0].wider, "{changes:?}");
    let raise = json!({"route": {"effort": "max"}});
    let after = resolve(&Layers {
        child: Some(&raise),
        ..base
    });
    assert!(
        compare_definition(&before, &after)
            .iter()
            .any(|c| c.key == p("route.effort") && c.wider)
    );
    // A rule's start arguments are judged by compare_start exactly the same way.
    let after = resolve(&Layers {
        start: Some(&raise),
        ..base
    });
    let changes = compare_start(&before, &after);
    assert!(
        changes
            .iter()
            .any(|c| c.key == p("route.effort") && c.wider && c.newly_set)
    );
    let pin_limit = json!({"limits": {"stall_secs": 1800}});
    let after = resolve(&Layers {
        start: Some(&pin_limit),
        ..base
    });
    assert!(compare_definition(&before, &after).is_empty());
    assert!(compare_start(&before, &after)[0].wider);
    // Setting a deadline where there was none narrows; raising it later widens.
    let deadline = json!({"limits": {"deadline_secs": 600}});
    let after = resolve(&Layers {
        start: Some(&deadline),
        ..base
    });
    assert!(!compare_start(&before, &after)[0].wider);
}

#[test]
fn a_manager_outside_mid_is_ignored_and_blamed_on_its_layer() {
    let global = json!({"route": {"manager": {"set": "best"}}});
    let mission = json!({"route": {"manager": {"effort": "high"}}});
    let r = resolve(&Layers {
        global: Some(&global),
        mission: Some(&mission),
        ..Layers::default()
    });
    assert_eq!(
        r.value(&p("route.manager")),
        Some(&json!({"set": "mid", "effort": "high"}))
    );
    assert_eq!(r.set_by["/route/manager/set"], Layer::Default);
    assert_eq!(
        r.problems,
        vec![Problem {
            layer: Layer::Global,
            path: "/route/manager/set".into(),
            kind: ProblemKind::ManagerSetOutsideMid { set: "best".into() },
        }]
    );
    // A set inside mid is used.
    let sets =
        json!({"route": {"sets": {"small": {"families": ["sol"]}}, "manager": {"set": "small"}}});
    let r = resolve(&with_layer(Layer::Global, &sets));
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.value(&p("route.manager")).unwrap()["set"], json!("small"));
}

#[test]
fn an_empty_object_is_a_leaf() {
    let r = resolve(&Layers::default());
    assert_eq!(r.set_by["/approvals/judge"], Layer::Default);
    assert_eq!(r.set_by["/placement/buckets"], Layer::Default);
    let mission = json!({"route": {"sets": {"new": {}}}, "approvals": {"judge": {}}});
    let r = resolve(&with_layer(Layer::Mission, &mission));
    assert_eq!(r.set_by["/route/sets/new"], Layer::Mission);
    assert_eq!(r.set_by["/approvals/judge"], Layer::Mission);
    let session = json!({"route": {"effort": "low"}});
    let filled = json!({"approvals": {"judge": {"timeout_secs": 9}}});
    let r = resolve(&Layers {
        global: Some(&filled),
        mission: Some(&mission),
        session: Some(&session),
        ..Layers::default()
    });
    assert_eq!(r.set_by["/approvals/judge/timeout_secs"], Layer::Global);
    assert!(!r.set_by.contains_key("/approvals/judge"));
}

// spec[verify manager.mission.every+4]
#[test]
fn manager_settings_are_refused_in_global_and_allowed_on_project_and_mission() {
    let manager_on = json!({"manager": {"mode": "judge", "wakes": ["timer.fired"]}});
    let global = resolve(&with_layer(Layer::Global, &manager_on));
    assert_eq!(
        global.problems,
        vec![
            Problem {
                layer: Layer::Global,
                path: "/manager/mode".into(),
                kind: ProblemKind::NotAllowedAtScope {
                    allowed: vec![Scope::Project, Scope::Mission],
                },
            },
            Problem {
                layer: Layer::Global,
                path: "/manager/wakes".into(),
                kind: ProblemKind::NotAllowedAtScope {
                    allowed: vec![Scope::Project, Scope::Mission],
                },
            },
        ]
    );
    assert_eq!(global.value(&p("manager.mode")), Some(&json!("none")));
    assert_eq!(global.nearest(&p("manager.mode")), Some(Layer::Default));

    let project = resolve(&with_layer(Layer::Project, &manager_on));
    assert!(project.problems.is_empty(), "{:?}", project.problems);
    assert_eq!(project.value(&p("manager.mode")), Some(&json!("judge")));
    assert_eq!(project.nearest(&p("manager.mode")), Some(Layer::Project));

    let mission_off = json!({"manager": {"mode": "none"}});
    let overridden = resolve(&Layers {
        project: Some(&manager_on),
        mission: Some(&mission_off),
        ..Layers::default()
    });
    assert!(overridden.problems.is_empty(), "{:?}", overridden.problems);
    assert_eq!(overridden.value(&p("manager.mode")), Some(&json!("none")));
    assert_eq!(overridden.nearest(&p("manager.mode")), Some(Layer::Mission));
}

// spec[verify settings.resolve.layers+2]
// spec[verify mission.ephemeral.no-fuel-stop+2]
// spec[verify mission.ephemeral.no-manager]
#[test]
fn built_in_ephemeral_missions_skip_outer_fuel_budgets_and_project_managers() {
    let global = json!({
        "fuel": {"budgets": [{"id": "host-day", "kind": "day", "limit_fuel": 200, "on_cross": "stop"}]}
    });
    let project = json!({
        "manager": {"mode": "judge"},
        "fuel": {"budgets": [{"id": "proj-day", "kind": "day", "limit_fuel": 80, "on_cross": "stop"}]}
    });
    let governed_mission = json!({
        "fuel": {"budgets": [{"id": "mission-day", "kind": "day", "limit_fuel": 30, "on_cross": "stop"}]}
    });

    // A governed mission collects global, project, and mission fuel budgets together.
    let governed = resolve(&Layers {
        global: Some(&global),
        project: Some(&project),
        mission: Some(&governed_mission),
        ..Layers::default()
    });
    assert!(governed.problems.is_empty(), "{:?}", governed.problems);
    assert_eq!(
        governed
            .value(&p("fuel.budgets"))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(governed.set_by["/fuel/budgets/0"], Layer::Global);
    assert_eq!(governed.set_by["/fuel/budgets/1"], Layer::Project);
    assert_eq!(governed.set_by["/fuel/budgets/2"], Layer::Mission);
    assert_eq!(governed.value(&p("manager.mode")), Some(&json!("judge")));

    // An ephemeral mission under the built-in ephemeral definition with no rules or
    // program of its own has no fuel budget, is exempt from global and project fuel
    // budgets, and has no manager.
    let built_in = built_in_ephemeral_settings();
    for layers in [
        Layers {
            global: Some(&global),
            project: Some(&project),
            mission: Some(&built_in),
            ..Layers::default()
        }
        .for_built_in_ephemeral(),
        Layers {
            global: Some(&global),
            project: Some(&project),
            ..Layers::default()
        }
        .for_built_in_ephemeral(),
    ] {
        let ephemeral = resolve(&layers);
        assert!(ephemeral.problems.is_empty(), "{:?}", ephemeral.problems);
        assert_eq!(ephemeral.value(&p("fuel.budgets")), Some(&json!([])));
        assert_eq!(ephemeral.nearest(&p("fuel.budgets")), Some(Layer::Default));
        assert!(
            !ephemeral
                .set_by
                .keys()
                .any(|k| k.starts_with("/fuel/budgets")),
            "{:?}",
            ephemeral.set_by
        );
        assert_eq!(ephemeral.value(&p("manager.mode")), Some(&json!("none")));
    }
}

const DOCS_ROUTING_TOML: &str = r#"
max_panes_per_window = 4
default_provider = "claude"

[buckets]
release = ["release", "deploy"]

[[rules]]
project = "my-app"
prompt_contains = ["migration"]
set_window = "database"
set_provider = "codex"
max_panes_per_window = 1
"#;

const DAEMON_ROUTING_TOML: &str = r#"
max_panes_per_window = 3

[buckets]
deploy = ["deploy", "helm"]

[[rules]]
project = "vapor"
prompt_contains = ["migration"]
set_window = "db-ops"
set_pane = "run-migration"
set_provider = "codex"
"#;

/// Today's placement settings rebuilt from resolved values.
fn placement_from(r: &Resolved) -> (RoutingConfig, usize) {
    let config = RoutingConfig {
        max_panes_per_window: None,
        default_provider: r
            .value(&p("placement.default_provider"))
            .map(|v| serde_json::from_value(v.clone()).unwrap()),
        buckets: serde_json::from_value(r.value(&p("placement.buckets")).unwrap().clone()).unwrap(),
        rules: serde_json::from_value(r.value(&p("placement.rules")).unwrap().clone()).unwrap(),
    };
    let cap = r
        .value(&p("placement.max_panes_per_window"))
        .unwrap()
        .as_u64()
        .unwrap() as usize;
    (config, cap)
}

#[test]
fn todays_placement_files_resolve_to_todays_placement() {
    for raw in [
        DOCS_ROUTING_TOML,
        DAEMON_ROUTING_TOML,
        "[buckets]\nci-2 = ['build']\n",
        "",
    ] {
        let routing = RoutingConfig::parse_toml(raw).unwrap();
        let seeded = from_today(&TodayConfig {
            routing: Some(&routing),
            ..TodayConfig::default()
        });
        assert!(seeded.notes.is_empty());
        let r = resolve(&Layers {
            global: Some(&seeded.settings),
            ..Layers::default()
        });
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        let (config, cap) = placement_from(&r);
        assert_eq!(config.buckets, routing.buckets);
        assert_eq!(config.rules, routing.rules);
        assert_eq!(config.default_provider, routing.default_provider);
        assert_eq!(
            cap,
            routing
                .max_panes_per_window
                .unwrap_or(crate::DEFAULT_MAX_PANES_PER_WINDOW)
        );
        // The provider fallback is placement's, never a pin that skips grading.
        assert_eq!(r.value(&p("route.pin")), None);
    }
    let missing = from_today(&TodayConfig::default());
    assert_eq!(missing.settings, json!({}));
    let big = RoutingConfig {
        max_panes_per_window: Some(100),
        ..RoutingConfig::default()
    };
    let seeded = from_today(&TodayConfig {
        routing: Some(&big),
        ..TodayConfig::default()
    });
    // Any pane count of at least 1 is honoured as today's parser takes it.
    assert_eq!(
        seeded.settings["placement"]["max_panes_per_window"],
        json!(100)
    );
    assert!(seeded.notes.is_empty());
    let r = resolve(&with_layer(Layer::Global, &seeded.settings));
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(
        r.value(&p("placement.max_panes_per_window")),
        Some(&json!(100))
    );
    // Zero is no pane count: reported, and not seeded.
    let zero = RoutingConfig {
        max_panes_per_window: Some(0),
        ..RoutingConfig::default()
    };
    let seeded = from_today(&TodayConfig {
        routing: Some(&zero),
        ..TodayConfig::default()
    });
    assert_eq!(seeded.settings, json!({}));
    assert_eq!(
        seeded.notes[0].message,
        "0 is not a pane count: a window holds at least 1 pane, so it is not seeded"
    );
    let r = resolve(&with_layer(
        Layer::Global,
        &json!({"placement": {"max_panes_per_window": 0}}),
    ));
    assert_eq!(r.problems.len(), 1);
}

#[test]
fn todays_mission_routing_is_carried_exactly() {
    use ModelFamily::*;
    let custom = MissionRoutingPreferences {
        version: 1,
        taste: vec![Opus, Fable],
        complex: vec![Sol, Astra],
        routine: vec![Neon],
    };
    for prefs in [MissionRoutingPreferences::default(), custom] {
        let seeded = from_today(&TodayConfig {
            mission_routing: Some(&prefs),
            ..TodayConfig::default()
        });
        let r = resolve(&Layers {
            global: Some(&seeded.settings),
            ..Layers::default()
        });
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        let orders = r.value(&p("route.class_orders")).unwrap();
        let got = MissionRoutingPreferences {
            version: 1,
            taste: serde_json::from_value(orders["taste"].clone()).unwrap(),
            complex: serde_json::from_value(orders["complex"].clone()).unwrap(),
            routine: serde_json::from_value(orders["routine"].clone()).unwrap(),
        };
        assert_eq!(got, prefs);
        assert_eq!(r.nearest(&p("route.class_orders")), Some(Layer::Global));
    }
    // With no file, today's defaults apply.
    let r = resolve(&Layers::default());
    assert_eq!(
        r.value(&p("route.class_orders")),
        Some(&default_class_orders())
    );
}

#[test]
fn todays_approvals_file_seeds_mode_and_judge() {
    let review: TodayApprovals = serde_json::from_str(
        r#"{"mode":"review","judges":[{"provider":"claude","model":"sonnet"}],"timeout_secs":20}"#,
    )
    .unwrap();
    type Case<'a> = (Option<Result<&'a TodayApprovals, &'a str>>, Value, usize);
    let cases: Vec<Case<'_>> = vec![
        (None, json!("auto"), 0),
        (Some(Ok(&review)), json!("review"), 0),
        (Some(Err("unknown field `x`")), json!("off"), 1),
    ];
    for (approvals, mode, notes) in cases {
        let seeded = from_today(&TodayConfig {
            approvals,
            ..TodayConfig::default()
        });
        assert_eq!(seeded.notes.len(), notes);
        let r = resolve(&Layers {
            global: Some(&seeded.settings),
            ..Layers::default()
        });
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.value(&p("approvals.mode")), Some(&mode));
    }
    let seeded = from_today(&TodayConfig {
        approvals: Some(Ok(&review)),
        ..TodayConfig::default()
    });
    assert_eq!(
        seeded.settings["approvals"]["judge"],
        json!({"judges": [{"provider": "claude", "model": "sonnet"}], "timeout_secs": 20})
    );
    for (word, mode) in [
        ("on", "auto"),
        ("log-only", "review"),
        ("ask", "off"),
        ("maybe", "off"),
    ] {
        let file = TodayApprovals {
            mode: Some(word.into()),
            judges: Some(vec![TodayJudge {
                provider: vapor_proto::ProviderKind::Codex,
                model: "m".into(),
            }]),
            timeout_secs: Some(1),
            ..TodayApprovals::default()
        };
        let seeded = from_today(&TodayConfig {
            approvals: Some(Ok(&file)),
            ..TodayConfig::default()
        });
        assert_eq!(seeded.settings["approvals"]["mode"], json!(mode));
        assert_eq!(
            seeded.settings["approvals"]["judge"]["timeout_secs"],
            json!(5)
        );
    }
}

#[test]
fn fractions_are_stored_in_hundredths_from_their_decimal_text() {
    assert_eq!(to_hundredths(6.0), Some((600, None)));
    assert_eq!(to_hundredths(0.5), Some((50, None)));
    assert_eq!(to_hundredths(0.07), Some((7, None)));
    // Halves round away from zero on the decimal digits, not on a binary fraction.
    assert_eq!(to_hundredths(1.005).unwrap().0, 101);
    assert_eq!(to_hundredths(0.285).unwrap().0, 29);
    assert_eq!(to_hundredths(-1.005).unwrap().0, -101);
    assert_eq!(to_hundredths(2.675).unwrap().0, 268);
    let (n, note) = to_hundredths(0.125).unwrap();
    assert_eq!(n, 13);
    assert_eq!(note.as_deref(), Some("0.125 is stored as 13 hundredths"));
    assert_eq!(to_hundredths(-0.125).unwrap().0, -13);
    assert_eq!(to_hundredths(-0.0), Some((0, None)));
    assert_eq!(to_hundredths(0.004).unwrap().0, 0);
    assert_eq!(to_hundredths(f64::NAN), None);
    assert_eq!(to_hundredths(f64::INFINITY), None);
    assert_eq!(to_hundredths(1e300), None);
    assert_eq!(hundredths_from_text("6.5e-1"), Some((65, None)));
    assert_eq!(hundredths_from_text("1E2"), Some((10000, None)));
    assert_eq!(hundredths_from_text("+.5"), Some((50, None)));
    assert_eq!(hundredths_from_text("0.00049e1").unwrap().0, 0);
    for bad in ["", ".", "-", "1.2.3", "1e", "abc", "1_0", "0x10", "1e9999"] {
        assert_eq!(hundredths_from_text(bad), None, "{bad}");
    }
}

/// The value times 100 of the decimal `digits` / 10^`scale`, rounded half away from
/// zero, by integer arithmetic.
fn decimal_reference(digits: i64, scale: u32) -> i128 {
    let num = i128::from(digits) * 100;
    let den = 10i128.pow(scale);
    let (q, r) = (num / den, (num % den).abs());
    if 2 * r >= den { q + num.signum() } else { q }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn hundredths_match_a_decimal_reference(digits in -10_000_000_000i64..10_000_000_000, scale in 0u32..9) {
        let magnitude = digits.unsigned_abs().to_string();
        let padded = format!("{magnitude:0>width$}", width = scale as usize + 1);
        let (whole, fraction) = padded.split_at(padded.len() - scale as usize);
        let sign = if digits < 0 { "-" } else { "" };
        let text = if scale == 0 { format!("{sign}{whole}") } else { format!("{sign}{whole}.{fraction}") };
        let (got, note) = hundredths_from_text(&text).unwrap();
        prop_assert_eq!(i128::from(got), decimal_reference(digits, scale), "{}", text);
        let exact = i128::from(digits) * 100 % 10i128.pow(scale) == 0;
        prop_assert_eq!(note.is_none(), exact, "{}", text);
        // A parsed number goes through its shortest decimal text, so it agrees too.
        if let Ok(parsed) = text.parse::<f64>() && format!("{parsed}") == text {
            prop_assert_eq!(to_hundredths(parsed).map(|r| r.0), Some(got));
        }
    }
}

fn arb_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        "[a-z._]{0,8}".prop_map(Value::String),
    ];
    leaf.prop_recursive(4, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(
                prop_oneof![
                    Just("route".to_owned()),
                    Just("limits".to_owned()),
                    Just("hooks".to_owned()),
                    Just("fuel".to_owned()),
                    "[a-z._]{1,8}"
                ],
                inner,
                0..5
            )
            .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

/// A layer's entries: a key, a sample variant, and whether to corrupt the value.
fn arb_entries() -> impl Strategy<Value = Vec<(usize, i64, bool)>> {
    prop::collection::vec((0..KEYS.len(), 0..2i64, prop::bool::weighted(0.1)), 0..8)
}

fn build(entries: &[(usize, i64, bool)], reverse: bool) -> Value {
    let mut root = Value::Object(Map::new());
    let mut items: Vec<_> = entries.to_vec();
    if reverse {
        items.reverse();
    }
    // The last entry for a key wins in both orders.
    let mut last: BTreeMap<usize, (i64, bool)> = BTreeMap::new();
    for (k, v, bad) in entries {
        last.insert(*k, (*v, *bad));
    }
    for (k, _, _) in items {
        let (v, bad) = last[&k];
        let value = if bad {
            json!("not a value")
        } else {
            sample(&KEYS[k], v)
        };
        insert_at(&mut root, KEYS[k].path, value);
    }
    root
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn arbitrary_documents_never_panic_and_resolve_the_same_twice(
        docs in prop::collection::vec(prop::option::of(arb_json()), 6)
    ) {
        let mut layers = Layers::default();
        for (layer, doc) in Layer::SUPPLIED.into_iter().zip(&docs) {
            layers.set(layer, doc.as_ref());
        }
        let first = resolve(&layers);
        prop_assert_eq!(&first, &resolve(&layers));
        let mut sorted = first.problems.clone();
        sorted.sort();
        prop_assert_eq!(&sorted, &first.problems);
        prop_assert!(compare_definition(&first, &first).is_empty());
    }

    #[test]
    fn resolution_does_not_depend_on_document_order(
        layers in prop::collection::vec(arb_entries(), 6)
    ) {
        let forward: Vec<Value> = layers.iter().map(|e| build(e, false)).collect();
        let backward: Vec<Value> = layers.iter().map(|e| build(e, true)).collect();
        let mut a = Layers::default();
        let mut b = Layers::default();
        for (i, layer) in Layer::SUPPLIED.into_iter().enumerate() {
            a.set(layer, Some(&forward[i]));
            b.set(layer, Some(&backward[i]));
        }
        let ra = resolve(&a);
        prop_assert_eq!(&ra, &resolve(&b));
        prop_assert!(compare_definition(&ra, &ra).is_empty());
    }

    #[test]
    fn removing_the_nearest_layer_falls_back_to_the_next_that_sets_each_key(
        layers in prop::collection::vec(arb_entries(), 6)
    ) {
        let docs: Vec<Value> = layers.iter().map(|e| build(e, false)).collect();
        let mut all = Layers::default();
        for (i, layer) in Layer::SUPPLIED.into_iter().enumerate() {
            all.set(layer, Some(&docs[i]));
        }
        let nearest = Layer::SUPPLIED.into_iter().rev().find(|l| all.get(*l).is_some()).unwrap();
        let mut rest = all;
        rest.set(nearest, None);
        let r = resolve(&rest);
        // Each remaining layer resolved on its own, once.
        let alone: Vec<(Layer, Resolved)> = Layer::SUPPLIED
            .into_iter()
            .filter_map(|l| rest.get(l).map(|doc| (l, resolve(&with_layer(l, doc)))))
            .collect();
        for key in KEYS {
            // The nearest remaining layer that supplies a valid value on its own.
            let mut supplying = alone.iter().filter(|(l, a)| a.nearest(&pointer(key)) == Some(*l));
            let want = supplying.next_back().map(|(l, _)| *l).or(key.default.map(|_| Layer::Default));
            prop_assert_eq!(r.nearest(&pointer(key)), want, "{}", key.name);
        }
    }
}
