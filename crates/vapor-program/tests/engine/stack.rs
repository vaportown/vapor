// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The build id's stack fingerprint is what a program observes.

use vapor_program::{Engine, Function, Limits, Request};

/// Each recursion path, alone in its own program, under the production limits.
const PATHS: &[(&str, &str)] = &[
    (
        "plain",
        "let d = 0; const f = () => { d++; f(); }; try { f(); } catch (e) {}",
    ),
    (
        "map",
        "let d = 0; const f = () => { d++; [0].map(f); }; try { f(); } catch (e) {}",
    ),
    (
        "getter",
        "let d = 0; const o = { get x() { d++; return o.x; } }; try { o.x; } catch (e) {}",
    ),
    (
        "constructor",
        "let d = 0; class C { constructor() { d++; new C(); } } try { new C(); } catch (e) {}",
    ),
    (
        "coercion",
        "let d = 0; const o = { toString() { d++; return `${o}`; } }; try { `${o}`; } catch (e) {}",
    ),
    (
        "json",
        "let d = 0; const ok = (n) => { try { JSON.parse('['.repeat(n) + ']'.repeat(n)); return true; } catch (e) { return false; } }; \
      let hi = 65536; while (d < hi) { const mid = (d + hi + 1) >> 1; if (ok(mid)) d = mid; else hi = mid - 1; }",
    ),
    (
        "regexp",
        "let d = 0; const ok = (n) => { try { new RegExp('(?:'.repeat(n) + 'a' + ')'.repeat(n)); return true; } catch (e) { return false; } }; \
      let hi = 65536; while (d < hi) { const mid = (d + hi + 1) >> 1; if (ok(mid)) d = mid; else hi = mid - 1; }",
    ),
];

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn each_recorded_depth_is_what_a_program_observes() {
    let recorded = vapor_program::stack_depths();
    assert_eq!(recorded.len(), PATHS.len());
    for ((path, body), (name, depth)) in PATHS.iter().zip(recorded) {
        assert_eq!(path, name);
        let source =
            format!("function step(s) {{ {body} return {{ state: {{ d }}, effects: [] }}; }}");
        let outcome = Engine::new(Limits::PRODUCTION.with_cpu_backstop(None)).run_step(&Request {
            source: &source,
            function: Function::Step,
            input: "[{},{},{}]",
        });
        let output: serde_json::Value = serde_json::from_str(
            outcome
                .output()
                .unwrap_or_else(|| panic!("{path}: {:?}", outcome.runs[0].summary())),
        )
        .unwrap();
        assert_eq!(output["state"]["d"].as_u64(), Some(*depth), "{path}");
    }
}
