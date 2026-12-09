use std::collections::BTreeMap;

use proptest::prelude::*;
use serde_json::{Map, Value, json};

use super::*;
use crate::RoutingConfig;
use crate::mission_routing::{MissionRoutingPreferences, ModelFamily};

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
    assert_eq!(KEYS.len(), 43);
    assert_eq!(KEYS.iter().filter(|k| k.spend_bearing).count(), 32);
}

#[test]
fn every_key_by_default_by_each_layer_alone_and_by_each_pair() {
    for key in KEYS {
        // Default only.
        let r = resolve(&Layers::default());
        assert_eq!(
            r.value(key.name).cloned(),
            key.default.map(|d| d()),
            "{}",
            key.name
        );
        assert_eq!(
            r.set_by(key.name),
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
                    r.value(key.name).cloned(),
                    expected(key, &[a]),
                    "{}",
                    key.name
                );
                assert_eq!(r.set_by(key.name), Some(layer), "{} {layer:?}", key.name);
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
                assert_eq!(r.value(key.name).cloned(), key.default.map(|d| d()));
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
                    r.value(key.name).cloned(),
                    expected(key, &[a, b]),
                    "{}",
                    key.name
                );
                assert_eq!(
                    r.set_by(key.name),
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
        r.value("route.thresholds"),
        Some(&json!({"taste": 500, "complexity": 700, "parallel": 900}))
    );
    assert_eq!(r.set_by["/route/thresholds/taste"], Layer::Global);
    assert_eq!(r.set_by["/route/thresholds/complexity"], Layer::Default);
    assert_eq!(r.set_by["/route/thresholds/parallel"], Layer::Mission);
    // A harness pinned by one scope never combines with a model pinned by another.
    assert_eq!(r.value("route.pin"), Some(&json!({"model": "gpt-7-sol"})));
    assert_eq!(r.set_by["/route/pin"], Layer::Mission);
    // A set merges by field; its families list replaces whole.
    assert_eq!(
        r.value("route.sets").unwrap()["mid"],
        json!({"families": ["sol"], "order": "strict"})
    );
    assert_eq!(r.set_by["/route/sets/mid/families"], Layer::Global);
    assert_eq!(r.set_by["/route/sets/mid/order"], Layer::Mission);
    // Budgets are collected from every layer, each with its own layer.
    assert_eq!(
        r.value("fuel.budgets").unwrap().as_array().unwrap().len(),
        2
    );
    assert_eq!(r.set_by["/fuel/budgets/0"], Layer::Global);
    assert_eq!(r.set_by["/fuel/budgets/1"], Layer::Mission);
    assert_eq!(r.values["route"]["thresholds"]["parallel"], json!(900));
    // Hook points are one segment although their names hold dots.
    let hooks = json!({"hooks": {"session.route": "my-router"}});
    let r = resolve(&with_layer(Layer::Project, &hooks));
    assert_eq!(r.value("hooks.session.route"), Some(&json!("my-router")));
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
                "one of minimal, low, medium, high, xhigh, max"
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
    assert_eq!(r.value("approvals.mode"), Some(&json!("auto")));
    assert_eq!(r.set_by("route.thresholds"), Some(Layer::Default));
    assert_eq!(r.value("route.pin"), None);
    // The manager value is kept and reported, not dropped.
    assert_eq!(
        r.value("route.manager"),
        Some(&json!({"set": "best", "effort": "medium"}))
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
    assert_eq!(after.value("route.pin"), Some(&json!({"harness": "codex"})));
    assert_eq!(after.value("route.effort"), Some(&json!("high")));
    for name in [
        "route.pin",
        "route.effort",
        "placement.bucket",
        "manager.mode",
    ] {
        assert_eq!(after.set_by(name), Some(Layer::Mission), "{name}");
    }
    for name in [
        "placement.rules",
        "placement.buckets",
        "placement.default_provider",
        "placement.max_panes_per_window",
    ] {
        assert_eq!(after.set_by(name), Some(Layer::Global), "{name}");
    }
    for (name, setting) in &after.keys {
        if billing.pointer(&pointer(key(name).unwrap())).is_none() {
            assert_ne!(setting.set_by, Some(Layer::Mission), "{name}");
        }
    }

    let changes: BTreeMap<_, _> = is_wider(&before, &after)
        .into_iter()
        .map(|c| (c.key.clone(), c))
        .collect();
    let widened = |name: &str| changes[name].wider;
    assert!(widened("route.pin"));
    assert!(widened("route.effort"));
    assert!(widened("manager.mode"));
    // Setting the manager is wider even at its default value.
    assert!(changes["route.manager"].newly_set && widened("route.manager"));
    // A pinned lower limit still fixes it against a later global change.
    assert!(widened("limits.max_parallel"));
    assert!(!widened("hooks.session.route"));
    assert!(!widened("fuel.budgets"));
    assert!(!widened("placement.bucket"));
    assert!(!changes["placement.bucket"].spend_bearing);
}

#[test]
fn wider_follows_each_keys_direction() {
    let w = |name: &str, b: Value, a: Value| wider(key(name).unwrap(), Some(&b), Some(&a));
    assert!(w("route.effort", json!("high"), json!("xhigh")));
    assert!(!w("route.effort", json!("xhigh"), json!("high")));
    assert!(w("approvals.mode", json!("review"), json!("auto")));
    assert!(!w("approvals.mode", json!("auto"), json!("off")));
    assert!(w("limits.restart_window_secs", json!(3600), json!(60)));
    assert!(!w("limits.restart_window_secs", json!(60), json!(3600)));
    assert!(w(
        "route.thresholds",
        json!({"taste": 600}),
        json!({"taste": 500})
    ));
    assert!(w(
        "route.effort_levels",
        json!({"light_below": 300}),
        json!({"light_below": 200})
    ));
    assert!(!w(
        "route.effort_levels",
        json!({"hard": "xhigh"}),
        json!({"hard": "high"})
    ));
    assert!(w(
        "route.ultra",
        json!({"auto": false}),
        json!({"auto": true})
    ));
    assert!(w(
        "route.ultra",
        json!({"lanes": "mid"}),
        json!({"lanes": "best"})
    ));
    assert!(!w(
        "route.ultra",
        json!({"lanes": "best"}),
        json!({"lanes": "mid"})
    ));
    assert!(w(
        "route.ultra",
        json!({"caps": {"large": 16}}),
        json!({"caps": {"large": 32}})
    ));
    let sets = json!({"mid": {"families": ["sol"], "order": "balanced"}});
    assert!(!w(
        "route.sets",
        sets.clone(),
        json!({"mid": {"families": ["sol"], "order": "strict"}})
    ));
    assert!(w(
        "route.sets",
        sets.clone(),
        json!({"mid": {"families": ["sol", "fable"]}})
    ));
    assert!(w(
        "route.sets",
        sets,
        json!({"mid": {"families": ["sol"]}, "new": {"families": []}})
    ));
    assert!(w(
        "route.pin",
        json!({"harness": "a"}),
        json!({"harness": "b"})
    ));
    assert!(wider(
        key("route.pin").unwrap(),
        Some(&json!({"harness": "a"})),
        None
    ));
    assert!(w("route.work_class", json!("routine"), json!("taste")));
    assert!(!w("route.work_class", json!("taste"), json!("routine")));
    assert!(!w("hooks.session.route", json!("mine"), json!("builtin")));
    assert!(w("hooks.session.route", json!("builtin"), json!("mine")));
    assert!(!w("approvals.judge", json!({"timeout_secs": 9}), json!({})));
    assert!(w(
        "manager.wakes",
        json!(["child.exited"]),
        json!(["child.exited", "timer.fired"])
    ));
    assert!(w(
        "route.class_orders",
        json!({"routine": ["opus"]}),
        json!({"routine": ["opus", "fable"]})
    ));
    let day = |limit: i64, cross: &str| json!([{"id": "day", "kind": "day", "limit_fuel": limit, "on_cross": cross}]);
    assert!(w("fuel.budgets", day(40, "stop"), day(50, "stop")));
    assert!(w("fuel.budgets", day(40, "stop"), day(40, "debt")));
    assert!(w("fuel.budgets", day(40, "stop"), json!([])));
    assert!(!w("fuel.budgets", day(40, "stop"), day(30, "stop")));
    assert!(!w(
        "route.grader",
        json!({"escalate": true}),
        json!({"escalate": false})
    ));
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
            .value("placement.default_provider")
            .map(|v| serde_json::from_value(v.clone()).unwrap()),
        buckets: serde_json::from_value(r.value("placement.buckets").unwrap().clone()).unwrap(),
        rules: serde_json::from_value(r.value("placement.rules").unwrap().clone()).unwrap(),
    };
    let cap = r
        .value("placement.max_panes_per_window")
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
        assert_eq!(r.value("route.pin"), None);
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
    assert_eq!(
        seeded.settings["placement"]["max_panes_per_window"],
        json!(64)
    );
    assert_eq!(seeded.notes.len(), 1);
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
        let orders = r.value("route.class_orders").unwrap();
        let got = MissionRoutingPreferences {
            version: 1,
            taste: serde_json::from_value(orders["taste"].clone()).unwrap(),
            complex: serde_json::from_value(orders["complex"].clone()).unwrap(),
            routine: serde_json::from_value(orders["routine"].clone()).unwrap(),
        };
        assert_eq!(got, prefs);
        assert_eq!(r.set_by("route.class_orders"), Some(Layer::Global));
    }
    // With no file, today's defaults apply.
    let r = resolve(&Layers::default());
    assert_eq!(r.value("route.class_orders"), Some(&default_class_orders()));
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
        assert_eq!(r.value("approvals.mode"), Some(&mode));
    }
    let seeded = from_today(&TodayConfig {
        approvals: Some(Ok(&review)),
        ..TodayConfig::default()
    });
    assert_eq!(
        seeded.settings["approvals"]["judge"],
        json!({"harnesses": ["claude/sonnet"], "timeout_secs": 20})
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
fn fractions_are_stored_in_hundredths() {
    assert_eq!(to_hundredths(6.0), Some((600, None)));
    assert_eq!(to_hundredths(0.5), Some((50, None)));
    assert_eq!(to_hundredths(0.07), Some((7, None)));
    let (n, note) = to_hundredths(0.125).unwrap();
    assert_eq!(n, 13);
    assert!(note.unwrap().contains("13"));
    assert_eq!(to_hundredths(-0.125).unwrap().0, -13);
    assert_eq!(to_hundredths(f64::NAN), None);
    assert_eq!(to_hundredths(1e300), None);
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
        prop_assert!(is_wider(&first, &first).is_empty());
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
        prop_assert!(is_wider(&ra, &ra).is_empty());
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
            let mut supplying = alone.iter().filter(|(l, a)| a.set_by(key.name) == Some(*l));
            let want = supplying.next_back().map(|(l, _)| *l).or(key.default.map(|_| Layer::Default));
            prop_assert_eq!(r.set_by(key.name), want, "{}", key.name);
        }
    }
}
