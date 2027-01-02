// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;

fn shows(script: &str, label: &str) {
    assert_eq!(super::label(script).as_deref(), Some(label), "{script}");
}

#[test]
fn vapor_labels_each_subscription_command_without_the_prompt() {
    for provider in vapor_proto::ProviderKind::ALL {
        for command in [provider.command(), provider.as_str()] {
            let label = format!("vapor {command}");
            shows(&format!("{label} -- private words"), &label);
        }
    }
    shows("vapor private words", "vapor");
}

#[test]
fn a_label_has_programs_and_subcommands_and_no_argument() {
    shows("cargo test -p acme --lib usage", "cargo test");
    shows("git push origin main", "git push");
    shows("ssh build.example.com 'cargo test'", "ssh");
    shows("make check", "make check");
    shows("./target/debug/acme --port 80", "acme");
    shows(
        "curl -H 'Authorization: Bearer abc' https://example.com/x",
        "curl",
    );
}

#[test]
fn a_word_that_nobody_knows_never_shows() {
    shows("git zebra", "git");
    shows("make zebra", "make");
    shows("npm run zebra", "npm run");
    shows("npm run build", "npm run build");
    shows("pnpm build", "pnpm build");
    shows("gh zebra && gh pr view", "gh pr");
    // A key, a host, and a file can all look like a subcommand.
    shows("vercel 0a1b2c", "vercel");
    shows("docker localhost", "docker");
    shows("just notes", "just");
    shows("cargo --config zebra test", "cargo");
}

#[test]
fn a_label_names_what_runs_in_its_order() {
    shows("git fetch && cargo test", "git fetch, cargo test");
    shows(
        "cargo fmt --all\ncargo clippy; cargo test",
        "cargo fmt, clippy, test",
    );
    shows("cargo build || cargo build", "cargo build");
    shows(
        "git add . && npm ci && git push",
        "git add, npm ci, git push",
    );
    shows(
        "git add . && git commit -m x && git push && gh pr create",
        "git add, commit, push, …",
    );
}

#[test]
fn a_small_program_counts_only_when_nothing_else_runs() {
    shows("cd api && cargo test 2>&1 | tail -20", "cargo test");
    shows("sleep 30; gh pr checks 12 | grep fail", "gh pr");
    shows("grep -rn usage src | head -5", "grep");
    shows("mkdir -p out && cat a.txt > out/b.txt", "mkdir");
    assert_eq!(super::label("cd api"), None);
    assert_eq!(super::label("  "), None);
}

#[test]
fn what_stands_before_a_program_goes() {
    shows("RUST_LOG=debug sudo -u build cargo test", "cargo test");
    shows("timeout 60 nohup cargo test &", "cargo test");
    shows("git -C ../api --no-pager log -3", "git log");
    shows("cargo +stable test", "cargo test");
    shows("npx vitest run", "vitest");
    shows(
        "if ! cargo test; then git stash; fi",
        "cargo test, git stash",
    );
    // Which word is the program isn't certain here.
    shows("timeout --unknown cargo test", "timeout");
    // Another call says it, so the one that isn't certain says nothing more.
    shows("cargo --unknown test && cargo fmt", "cargo fmt");
}

#[test]
fn a_script_file_says_more_than_what_runs_it() {
    shows("bash scripts/check.sh --fast", "check.sh");
    shows("python3 -u tools/report.py data.csv", "report.py");
    shows("python3 -m pytest tests", "pytest");
    shows("bash -lc 'cargo fmt && cargo test'", "cargo fmt, test");
    shows("python3 - <<'EOF'\nimport os\nEOF", "python3");
    shows("node -e 'run(1)'", "node");
}

#[test]
fn a_script_inside_another_counts() {
    shows("echo \"$(git status --short)\"", "git status");
    shows("diff <(git show a:x) <(cargo tree)", "git show, cargo tree");
    shows(
        "V=`git describe` && (cd api; cargo build)",
        "git describe, cargo build",
    );
}

#[test]
fn what_people_write_is_no_command() {
    let commit = "git commit -m \"$(cat <<'EOF'\nIt's done; cargo \"runs\" (now)\n\nzebra run\nEOF\n)\" && git push";
    shows(commit, "git commit, push");
    shows(
        "cat <<-EOF > notes\n\tzebra run\n\tEOF\ngit add notes",
        "git add",
    );
    shows("git log # zebra; zebra run\n", "git log");
    shows("words=(zebra run); git log", "git log");
    shows("git log -- *(zebra|x) [a;z]", "git log");
    shows("git log <<< 'zebra' >zebra 2>>zebra", "git log");
}

#[test]
fn what_a_construct_reads_is_no_command() {
    shows(
        "for name in zebra run; do cargo test -p $name; done",
        "cargo test",
    );
    shows(
        "while read -r zebra; do git add $zebra; done < zebra",
        "git add",
    );
    shows(
        "case \"$1\" in\n  zebra|run) git add . ;;\n  # zebra\n  (*) git push ;;\nesac; git log",
        "git add, push, log",
    );
    shows("[[ \"$(zebra)\" == run && -n x ]] && git log", "git log");
    shows(
        "(( a > 1 )) && echo $((zebra + 2)) ${b:-zebra} | git log",
        "git log",
    );
    shows("\"${title:-it's}\" ; git log 'zebra; zebra'", "git log");
}

#[test]
fn a_function_of_the_script_has_no_name() {
    shows("zebra() { cargo test \"$@\"; }\nzebra -p a", "cargo test");
    shows("function zebra {\n  git push\n}\nzebra", "git push");
}

#[test]
fn a_name_that_could_be_a_secret_is_left_out() {
    assert_eq!(super::label("ghp_0123456789abcdefghijklmn"), None);
    assert_eq!(super::label("$TOOL --all"), None);
    assert_eq!(super::label("\"two words\""), None);
    assert_eq!(super::label("~alice"), None);
}

#[test]
fn a_script_of_any_depth_or_length_is_read_quickly() {
    for nested in [
        "\"${",
        "$(",
        "\"$(",
        "(",
        "`",
        "${",
        "((",
        "bash -c \"",
        "case x in a) ",
    ] {
        let _ = super::label(&nested.repeat(30_000));
    }
    // The word where the reading stops can be half a word.
    let long = format!("cargo {}", "x".repeat(READ));
    shows(&long, "cargo");
    shows(
        &format!("git commit -m '{}'", "é".repeat(READ)),
        "git commit",
    );
}

/// Text as somebody writes it, with a word that passes for a program.
fn prose() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("zebra".to_owned()),
        Just("; zebra run\n".to_owned()),
        r#"[ ;|&(){}<>#$`"'\\\n=a-z*!\[\]-]{0,6}"#,
    ];
    proptest::collection::vec(piece, 0..12).prop_map(|pieces| pieces.concat())
}

fn escaped(text: &str, these: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if these.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Every program with subcommands, apart from those that also run a file by its name.
fn programs() -> impl Strategy<Value = &'static str> {
    let names = SUBCOMMANDS.iter().flat_map(|(names, _)| names.split(' '));
    let names = names.chain(TASK_RUNNERS.iter().copied());
    let names: Vec<_> = names.filter(|name| !INTERPRETERS.contains(name)).collect();
    proptest::sample::select(names)
}

proptest! {
    #[test]
    fn a_program_with_an_unknown_word_stands_alone(
        program in programs(),
        word in "zz[a-z0-9.:/@_-]{0,20}",
    ) {
        for script in [format!("{program} {word}"), format!("{program} {word} test")] {
            let label = super::label(&script);
            prop_assert_eq!(label.as_deref(), Some(program), "{}", script);
        }
        let label = super::label(&format!("{program} run {word}")).unwrap();
        prop_assert!(!label.contains("zz"), "{}", label);
    }

    #[test]
    fn no_word_of_a_text_ever_shows(text in prose()) {
        let single = text.replace('\'', "");
        let double = escaped(&text, "\"\\$`");
        let line = text.replace('\n', " ");
        for script in [
            format!("git commit -m '{single}' && git push"),
            format!("git commit -m \"{double}\" && git push"),
            format!("git commit -m $'{}' && git push", escaped(&text, "'\\")),
            format!("git commit -m \"$(cat <<'EOF'\n{text}\nEOF\n)\" && git push"),
            format!("git commit -F - <<-'EOF' && git push\n{text}\n\tEOF\n"),
            format!("git commit -a # {line}\ngit push"),
            format!("notes=('{single}' \"{double}\"); git commit -a; git push"),
            format!("[[ $a == '{single}' ]] || git commit -m \"${{b:-\"{double}\"}}\"; git push"),
        ] {
            let label = super::label(&script);
            prop_assert_eq!(label.as_deref(), Some("git commit, push"), "{}", script);
        }
    }

    #[test]
    fn any_text_gives_a_short_name_or_nothing(text in "\\PC*", script in prose()) {
        for label in [text, script].iter().filter_map(|script| super::label(script)) {
            let fine = |c: char| c.is_ascii_alphanumeric() || " ,.…_+-".contains(c);
            prop_assert!(label.chars().all(fine) && label.chars().count() <= LONG, "{}", label);
        }
    }
}
