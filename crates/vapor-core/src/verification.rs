// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Match a single test executable or a flat Node TAP stream to an exact
//! selection. A successful exit with the wrong selection proves nothing.

use crate::CheckOutcome;
use vapor_proto::verification::Runner;

pub fn classify(
    runner: Runner,
    cases: &[String],
    success: bool,
    bytes: &[u8],
) -> (CheckOutcome, Option<String>) {
    let Some(text) = std::str::from_utf8(bytes)
        .ok()
        .filter(|s| s.ends_with('\n'))
    else {
        return (CheckOutcome::Incomplete, None);
    };
    // Node escapes both backslashes and hashes in each TAP name. Looking
    // up the unescaped spelling too would let a different test satisfy a pin.
    let mut reported = std::collections::HashMap::new();
    if let Runner::Node = runner {
        for (index, case) in cases.iter().enumerate() {
            let name = case.replace('\\', "\\\\").replace('#', "\\#");
            if reported.insert(name, index).is_some() {
                return (CheckOutcome::Incomplete, None);
            }
        }
    }
    let mut found = Vec::new();
    let mut failed = None;
    let mut record = |name: &str, pass: bool| {
        let index = match runner {
            Runner::Node => *reported.get(name)?,
            Runner::Rust => cases.iter().position(|case| case == name)?,
        };
        if found.contains(&index) {
            return None;
        }
        found.push(index);
        if !pass && failed.is_none() {
            failed = Some(cases[index].clone());
        }
        Some(())
    };
    let complete = match runner {
        Runner::Rust => rust(text, cases, &mut record),
        Runner::Node => node(text, cases.len(), &mut record),
    };
    if !success || failed.is_some() {
        (CheckOutcome::Failed, failed)
    } else if !cases.is_empty() && complete.is_some() && found.len() == cases.len() {
        (CheckOutcome::Passed, None)
    } else {
        (CheckOutcome::Incomplete, None)
    }
}

fn rust(
    text: &str,
    cases: &[String],
    record: &mut impl FnMut(&str, bool) -> Option<()>,
) -> Option<()> {
    let n = cases.len();
    let mut lines = text.trim_start_matches('\n').lines();
    if lines.next()? != format!("running {n} test{}", if n == 1 { "" } else { "s" }) {
        return None;
    }
    for _ in 0..n {
        let line = loop {
            let line = lines.next()?.strip_prefix("test ")?;
            // libtest may report a slow case before printing its result.
            if let Some(name) = line.strip_suffix(" has been running for over 60 seconds")
                && cases.iter().any(|case| case == name)
            {
                continue;
            }
            break line;
        };
        let (name, result) = line.rsplit_once(" ... ")?;
        match result {
            "ok" => record(name, true)?,
            "FAILED" => record(name, false)?,
            _ => return None,
        }
    }
    if !lines.next()?.is_empty() {
        return None;
    }
    let rest = lines.next()?;
    let rest = rest.strip_prefix(&format!(
        "test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; "
    ))?;
    let (count, seconds) = rest.split_once(" filtered out; finished in ")?;
    count.parse::<usize>().ok()?;
    duration(seconds.strip_suffix('s')?)?;
    lines.all(str::is_empty).then_some(())
}

fn duration(s: &str) -> Option<()> {
    s.parse::<f64>()
        .ok()
        .filter(|t| t.is_finite() && *t >= 0.0)
        .map(drop)
}

fn node(text: &str, n: usize, record: &mut impl FnMut(&str, bool) -> Option<()>) -> Option<()> {
    let mut lines = text.lines();
    if lines.next()? != "TAP version 13" {
        return None;
    }
    for i in 1..=n {
        let name = lines.next()?.strip_prefix("# Subtest: ")?;
        let result = lines.next()?;
        if result == format!("not ok {i} - {name}") {
            record(name, false)?;
            return None;
        }
        if result != format!("ok {i} - {name}") {
            return None;
        }
        record(name, true)?;
        if lines.next()? != "  ---" {
            return None;
        }
        duration(lines.next()?.strip_prefix("  duration_ms: ")?)?;
        let mut end = lines.next()?;
        if end == "  type: 'test'" {
            end = lines.next()?
        }
        if end != "  ..." {
            return None;
        }
    }
    let expected = format!(
        "1..{n}\n# tests {n}\n# suites 0\n# pass {n}\n# fail 0\n# cancelled 0\n# skipped 0\n# todo 0"
    );
    for line in expected.lines() {
        if lines.next()? != line {
            return None;
        }
    }
    duration(lines.next()?.strip_prefix("# duration_ms ")?)?;
    lines.next().is_none().then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use CheckOutcome::*;
    use proptest::prelude::*;
    const TAP: &str = "TAP version 13\n# Subtest: control\nok 1 - control\n  ---\n  duration_ms: 1.23\n  type: 'test'\n  ...\n1..1\n# tests 1\n# suites 0\n# pass 1\n# fail 0\n# cancelled 0\n# skipped 0\n# todo 0\n# duration_ms 123\n";
    const RUST: &str = "\nrunning 1 test\ntest control ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.01s\n";

    // [field.project]
    #[test]
    fn node_matches_only_the_reported_spelling_of_the_requested_case() {
        for (name, printed) in [
            (r"issue #42", r"issue \#42"),
            (r"issue \#42", r"issue \\\#42"),
            (r"a\b", r"a\\b"),
        ] {
            let report = TAP.replace("control", printed);
            let classify_node = |case: &str, text: &str, success| {
                classify(Runner::Node, &[case.to_owned()], success, text.as_bytes())
            };
            assert_eq!(classify_node(printed, &report, true), (Incomplete, None));
            assert_eq!(classify_node(name, &report, true), (Passed, None));
            assert_eq!(
                classify_node(name, &report.replace("ok 1", "not ok 1"), false),
                (Failed, Some(name.into()))
            );
            assert_eq!(
                classify_node(name, &report.replacen(printed, name, 1), true),
                (Incomplete, None)
            );
        }
    }

    // [field.project]
    #[test]
    fn empty_wrong_truncated_or_skipped_selections_never_pass() {
        for (runner, text) in [(Runner::Rust, RUST), (Runner::Node, TAP)] {
            let run = |s: &str| classify(runner, &["control".into()], true, s.as_bytes()).0;
            assert_eq!(run(text), Passed);
            for end in 0..text.len() {
                assert_ne!(run(&text[..end]), Passed)
            }
            assert_ne!(run(&text.replace("control", "other")), Passed);
            assert_ne!(run(&text.repeat(2)), Passed);
            assert_ne!(run(&text.replace("ok", "ignored")), Passed);
            assert_ne!(classify(runner, &[], true, b"").0, Passed);
            assert_eq!(
                classify(runner, &["control".into()], false, text.as_bytes()).0,
                Failed
            );
        }
        assert_ne!(
            classify(
                Runner::Node,
                &["control".into()],
                true,
                TAP.replace("# skipped 0", "# skipped 1").as_bytes()
            )
            .0,
            Passed
        );
        assert_eq!(
            classify(
                Runner::Rust,
                &["control".into()],
                false,
                RUST.replace(" ... ok", " ... FAILED").as_bytes()
            )
            .1
            .as_deref(),
            Some("control")
        );
    }

    #[test]
    fn progress_is_not_a_test_result() {
        let run = |s: &str| classify(Runner::Rust, &["control".into()], true, s.as_bytes()).0;
        let progress = "test control has been running for over 60 seconds";
        assert_eq!(
            run(&RUST.replace(
                "test control ... ok",
                &format!("{progress}\ntest control ... ok")
            )),
            Passed
        );
        assert_eq!(
            run(&RUST.replace("test control ... ok", progress)),
            Incomplete
        );
        assert_eq!(
            run(&RUST.replace(
                "test control ... ok",
                "test other has been running for over 60 seconds\ntest control ... ok"
            )),
            Incomplete
        );
    }

    proptest! {
        #[test]
        fn no_arbitrary_suffix_or_failed_process_counts(bytes in prop::collection::vec(any::<u8>(),0..512)){
            for (runner,text) in [(Runner::Rust,RUST),(Runner::Node,TAP)]{
                let expected=["control".to_string()];
                prop_assert_ne!(classify(runner,&expected,false,&bytes).0,Passed);
                let mut joined=text.as_bytes().to_vec();
                joined.push(b'X');
                joined.extend(&bytes);
                prop_assert_ne!(classify(runner,&expected,true,&joined).0,Passed);
            }
        }
    }
}
