#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the CI path filter against divergent base/head and an actual integration commit."""
from pathlib import Path
import json
import os
import re
import runpy
import shutil
import subprocess
import tempfile
import textwrap
import unittest
from unittest.mock import patch

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml"
ALL = {"code", "tla", "tlaheavy", "lean", "kani", "tamarin", "macos", "view", "shadow", "vocab", "local_files", "paired_preview", "client", "release", "release_version", "apple_sdk", "windows"}


def run_block(marker):
    step = WORKFLOW.read_text().split(marker + "\n", 1)[1]
    lines = step.split("        run: |\n", 1)[1].splitlines()
    end = next((i for i, line in enumerate(lines) if line.strip() and not line.startswith("          ")), len(lines))
    return textwrap.dedent("\n".join(lines[:end]))


class WorkflowPins(unittest.TestCase):
    def test_workflow_tokens_without_a_filter_process_per_action(self):
        script = (WORKFLOW.parents[2] / "scripts/verify-repo.sh").read_text()
        block = script[script.index("# 1. Every GitHub Action"):script.index("# 2. Enforce zero-I/O")]
        command = 'set -euo pipefail\nROOT_DIR=$PWD\nFAIL=0\n' + block + '\nexit "$FAIL"'
        pin = "fa42" * 10
        good = ("permissions: {}\n"
                f"  - uses: actions/checkout@{pin} # pinned\n"
                f"    uses:\torg/project/.github/workflows/release.yml@{pin}\r\n"
                "  - uses: ./relative/path\n"
                "  # uses: ignored/comment@v1\n"
                "    args: uses: not/an/action\n"
                "  - uses: # no token\n")
        bad = ["actions/checkout@main", "org/action@" + pin[:-1], "org/action@" + pin.upper(),
               "org/action@" + pin + "0", "org/action@" + pin[:-1] + "g", "org/unversioned"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            workflows = root / ".github/workflows"
            workflows.mkdir(parents=True)
            (workflows / "valid.yml").write_text(good)
            # Reject the old per-reference sed pipeline even on a passing file.
            stub = root / "sed"
            stub.write_text("#!/bin/sh\nexit 73\n")
            stub.chmod(0o700)

            def check():
                return subprocess.run(["bash", "-c", command], cwd=root,
                                      env={"PATH": f"{root}:{os.environ['PATH']}"},
                                      capture_output=True, text=True, timeout=10)

            valid = check()
            self.assertEqual(valid.returncode, 0, valid.stderr)
            path = ".github/workflows/unpinned.yaml"
            (root / path).write_text("  permissions: {}\n" + "\n".join(
                f"\t- uses: {ref}#comment" for ref in bad))
            failed = check()
            self.assertEqual(failed.returncode, 1, failed.stderr)
            self.assertEqual(failed.stderr.splitlines(), [
                f"FAIL: {path} missing top-level 'permissions:' declaration",
                *(f"FAIL: {path} uses unpinned action '{ref}' (must be 40-hex SHA)" for ref in bad),
            ])


class PreflightLedger(unittest.TestCase):
    def run_preflight(self, *, findings=(), spec="", checker=0):
        """Only exercise the spec check, with the other fast preflight tools stubbed."""
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for name in ("crates/vapor/src/help.rs", "crates/vapor/tests/golden/help.txt",
                         "specs/test_observe.py", "specs/observe.py", "scripts/verify-repo.sh",
                         "scripts/check-journey-claims.py", "scripts/check-readme-claims.py"):
                target = root / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.touch()
            for source in (WORKFLOW.parents[2] / "scripts").glob("preflight*"):
                shutil.copyfile(source, root / "scripts" / source.name)
            for name in ("git", "cargo", "cumulus"):
                script = root / name
                body = 'if [ "$1 $2" = "spec check" ]; then echo "$REPORT"; fi' if name == "cumulus" else ":"
                script.write_text("#!/bin/sh\n" + body + "\n")
                script.chmod(0o700)
            source = root / "trusted spec" / "tool"
            source.mkdir(parents=True)
            (source / "require-ledger.py").touch()
            (source / "ci-check.sh").write_text(
                'echo "ledger=$VAPOR_SPEC_REQUIRE_LEDGER base=$1"\nexit "$RESULT"\n')
            report = {"mode": "product", "exit": 0, "ok": True, "errors": [], "report": findings}
            env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", PLATFORM_LEDGER_BASE="integration",
                       VAPOR_SPEC_DIR=spec, VAPOR_SPEC_REQUIRE_LEDGER="false",
                       REPORT=json.dumps(report), RESULT=str(checker))
            proc = subprocess.run(["bash", "scripts/preflight.sh"], cwd=root, env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=10)
            return proc.returncode, proc.stdout

    def test_question_needs_a_ledger_entry_even_when_the_local_scan_succeeds(self):
        # The session.live.question test in #745 added a verify marker with no ledger update.
        for kind in ("newly-verified", "below-ledger", "review"):
            code, output = self.run_preflight(findings=[{
                "kind": kind, "what": "verified", "message": "session.live.question needs review",
            }])
            self.assertNotEqual(code, 0, output)
            self.assertIn("session.live.question", output)
            self.assertNotIn("Preflight OK", output)
        code, output = self.run_preflight(findings=[{"kind": "no-verify", "message": "advisory"}])
        self.assertEqual(code, 0, output)
        self.assertIn("Spec pin unverified.", output)
        self.assertIn("VAPOR_SPEC_DIR=/path/to/vapor-spec bash scripts/preflight.sh\n", output)
        self.assertNotIn("ledger=true", output)

    def test_unavailable_trusted_checkout_cannot_fall_back_to_local_advisories(self):
        code, output = self.run_preflight(spec="missing")
        self.assertNotEqual(code, 0, output)
        self.assertIn("trusted vapor-spec checkout", output)
        self.assertNotIn("Preflight OK", output)

    def test_trusted_check_requires_the_ledger_and_propagates_failure(self):
        for result in (0, 1):
            code, output = self.run_preflight(spec="trusted spec", checker=result)
            self.assertEqual(code, result, output)
            self.assertIn("ledger=true base=integration", output)
            self.assertEqual("Preflight OK" in output, result == 0)


class JourneyClaims(unittest.TestCase):
    def test_ci_and_preflight_keep_the_map_probes_after_all_shared_cases(self):
        root = WORKFLOW.parents[2]
        command = "python3 -IB scripts/check-journey-claims.py"
        step = run_block("- name: Check which claims each source edit affects")
        self.assertIn("cumulus test\n" + command, step)
        self.assertIn("cumulus test && " + command, (root / "scripts/preflight.sh").read_text())
        self.assertIn("cumulus test\n" + command, (root / "AGENTS.md").read_text())
        runner = runpy.run_path(str(root / "scripts/check-journey-claims.py"))
        cases = json.loads(runner["CASES"].read_bytes())
        self.assertGreaterEqual(len(cases), 22)
        self.assertGreaterEqual(sum(not case["expect"] for case in cases.values()), 3)
        self.assertGreaterEqual(sum(bool(case.get("expectBroken")) for case in cases.values()), 8)

        # A missing break, a passage reported as a source, and an invalid
        # probe of a quiet control must each fail the step.
        for name, status in [("terminal.regular-image", 0), ("terminal.regular-action", 0),
                             ("terminal.other-screen", 2)]:
            case = cases[name]
            report = {"path": case["path"], "source": case["expect"], "document": [],
                      "affected": case["expect"], "broken": []}
            result = subprocess.CompletedProcess([], status, json.dumps(report), "")
            with self.subTest(name=name), patch("subprocess.run", return_value=result):
                with self.assertRaises(ValueError):
                    runner["probe"]((name, case))


class ReadmeClaims(unittest.TestCase):
    root = WORKFLOW.parents[2]

    def test_every_full_check_includes_the_readme_batch(self):
        first = "python3 -IB scripts/check-journey-claims.py"
        second = "python3 -IB scripts/check-readme-claims.py"
        step = run_block("- name: Check which claims each source edit affects")
        self.assertIn(first + "\n" + second, step)
        self.assertIn(first + " && " + second, (self.root / "scripts/preflight.sh").read_text())
        self.assertIn(first + "\n" + second, (self.root / "AGENTS.md").read_text())

    def test_readme_preserves_quiet_and_multiple_claim_edits(self):
        runner = runpy.run_path(str(self.root / "scripts/check-readme-claims.py"))
        _, cases = runner["load_cases"](self.root)
        self.assertGreaterEqual(sum(not c["expect"] for c in cases.values()), 8)
        self.assertGreaterEqual(sum(len(c["expect"]) > 1 for c in cases.values()), 24)
        with self.assertRaises(ValueError):
            runner["decode"]('{"same": {}, "same": {}}')
        rows = [{"id": name, "kind": "document", "path": "README.md",
                 "passed": True, "affected": sorted(case["expect"])} for name, case in cases.items()]
        verify = runner["verify"]
        verify(cases, rows)
        for bad in [rows[1:], rows[1:] + [rows[1]], [{**rows[0], "affected": ["unexpected"]}, *rows[1:]]]:
            with self.assertRaises(ValueError):
                verify(cases, bad)

    def test_readme_fixture_rejects_missing_shadowed_or_repeated_cases(self):
        runner = runpy.run_path(str(self.root / "scripts/check-readme-claims.py"))
        raw, cases = runner["load_cases"](self.root)
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            fixture = root / runner["SUITE"]
            fixture.parent.mkdir(parents=True)
            (root / "cumulus.tests.json").write_text('{"cases":{"shared":{"path":"AGENTS.md"}}}')
            fixture.with_name("terminal-journey-mutations.json").write_text('{"map":{}}')
            with self.assertRaises(ValueError):
                runner["load_cases"](root)
            key, case = next(iter(cases.items()))
            for invalid in [{}, {**cases, "again": case},
                            {**cases, key: {**case, "path": "AGENTS.md"}}]:
                fixture.write_text(json.dumps({"version": 1, "cases": invalid}))
                with self.assertRaises(ValueError):
                    runner["load_cases"](root)
            fixture.write_bytes(raw)
            fixture.with_name("terminal-journey-mutations.json").write_text(json.dumps({key: {}}))
            with self.assertRaises(ValueError):
                runner["load_cases"](root)

    def test_document_copy_reads_the_worktree_and_refuses_a_symlink(self):
        runner = runpy.run_path(str(self.root / "scripts/check-readme-claims.py"))
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            readme = root / "README.md"
            readme.write_text("current text")
            self.assertEqual(runner["read"](root, "README.md"), b"current text")
            (root / "alias.md").symlink_to(readme)
            with self.assertRaises(ValueError):
                runner["read"](root, "alias.md")


class MacSmokeProfile(unittest.TestCase):
    def test_only_extended_daemon_tests_limit_workers_on_larger_macs(self):
        script = """
        getconf() { test "$1" = _NPROCESSORS_ONLN && echo "$cores"; }
        python3() { echo 0; }  # long-tests.sh reads the clock between steps.
        cargo() { printf 'workers %s\\n' "$(printenv RUST_TEST_THREADS || echo default)"; }
        export -f cargo getconf python3
        bash scripts/long-tests.sh daemon_api vapord_lib pty
        """
        for system, cores, chosen, expected in [
            ("darwin", 16, None, "8"),
            ("darwin24", 9, None, "8"),
            ("darwin24", 8, None, "default"),
            ("darwin24", 4, None, "default"),
            ("darwin24", 16, "2", "2"),
            ("darwin24", 16, "16", "16"),
            ("linux-gnu", 16, None, "default"),
        ]:
            with self.subTest(system=system, cores=cores, chosen=chosen):
                env = dict(os.environ, OSTYPE=system, cores=str(cores))
                env.pop("RUST_TEST_THREADS", None)
                if chosen:
                    env["RUST_TEST_THREADS"] = chosen
                result = subprocess.run(["bash", "-eu", "-c", script], env=env,
                                        cwd=WORKFLOW.parents[2], timeout=10,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                other = chosen or "default"
                self.assertEqual(re.findall(r"^workers (.*)$", result.stdout, re.M),
                                 [other, expected, other])

    def test_same_test_profile_for_all_native_passes(self):
        workflow = WORKFLOW.read_text()
        job = workflow.split("\n  macos-smoke:\n", 1)[1].split("\n  view-macos:\n", 1)[0]
        args = job.split("MACOS_SMOKE_PACKAGES: >-\n", 1)[1].split("    steps:", 1)[0].split()
        flags = [f"--config=profile.test.package.{name}.opt-level=0"
                 for name in ("vapor-store", "vapor-tui", "vapor-app-core")]
        self.assertEqual([arg for arg in args if arg.startswith("--")], flags)
        self.assertIn("VAPOR_LONG_TEST_PACKAGES: ${{ env.MACOS_SMOKE_PACKAGES }}", job)
        self.assertIn("timeout-minutes: 15\n", job)
        ordinary = run_block("      - name: Exercise the native macOS packages")
        stub = 'cargo() { echo "cargo $*"; SECONDS=$duration; return "$result"; }\n'
        stub += "export -f cargo\n"

        def exercise(script, duration=0, result=0):
            env = dict(os.environ, duration=str(duration), result=str(result),
                       MACOS_SMOKE_PACKAGES=" ".join(args), VAPOR_LONG_TEST_PACKAGES=" ".join(args))
            return subprocess.run(["bash", "-eu", "-c", stub + script], env=env, timeout=10,
                                  cwd=WORKFLOW.parents[2], capture_output=True, text=True)

        fast = exercise(ordinary)
        self.assertEqual(fast.returncode, 0, fast.stderr)
        self.assertIn("cargo test " + " ".join(args) + " --lib --bins --tests", fast.stdout)
        self.assertNotIn("::warning", fast.stdout)
        slow = exercise(ordinary, duration=840)
        self.assertEqual(slow.returncode, 0, slow.stderr)
        self.assertIn("::warning", slow.stdout)
        self.assertEqual(exercise(ordinary, result=71).returncode, 71)
        command = job.split("VAPOR_LONG_TEST_PACKAGES:", 1)[1].split("run: ", 1)[1].splitlines()[0]
        self.assertEqual(command, "bash scripts/long-tests.sh pty daemon_api vapord_lib")
        extended = exercise(command)
        self.assertEqual(extended.returncode, 0, extended.stderr)
        self.assertEqual(extended.stdout.count(" ".join(args)), 3)


class IntegrationScopes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Share only the immutable history. Every case still makes its own
        # commit and actual merge, with private refs, index and working files.
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        seed = cls()
        cls.history = seed.root = Path(temp.name)
        seed.git("init", "-q", "-b", "main")
        seed.git("config", "user.name", "Fixture")
        seed.git("config", "user.email", "fixture@example.invalid")
        cls.manifest = '[workspace.package]\nversion = "1.2.3"\nedition = "2024"\nlicense = "MIT"\n'
        seed.add("Cargo.toml", cls.manifest)
        seed.add("docs/note.md", "old")
        seed.add("specs/unchanged.cfg", "stays in this directory")
        seed.add("specs/RemovalFixture.cfg", "model")
        seed.add("proofs/fixture.lean", "proof")
        cls.original = seed.commit()
        seed.git("branch", "topic")
        seed.add("specs/GroupChainOther.cfg", "base-only")
        seed.add("crates/vapor-vt/src/base.rs", "base-only")
        cls.base = seed.commit("independent base")
        seed.git("switch", "-q", "topic")

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        shutil.copytree(self.history, self.root, dirs_exist_ok=True)
        self.output = self.root / ".git/scopes"

    def git(self, *args):
        env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
        return subprocess.check_output(["git", *args], cwd=self.root, env=env, text=True, timeout=15).strip()

    def add(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        self.git("add", "--", name)

    def commit(self, message="fixture"):
        self.git("commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def integrate(self):
        head = self.commit()
        self.git("switch", "-q", "main")
        self.git("merge", "-q", "--no-ff", "--no-edit", "topic")
        return self.base, head

    def scopes(self, base, head, *, event="pull_request", integration=None):
        self.output.write_text("")
        env = {**os.environ, "EVENT": event, "PR_BASE": base, "PR_HEAD": head,
               "GITHUB_SHA": integration or self.git("rev-parse", "HEAD"), "GITHUB_OUTPUT": str(self.output)}
        subprocess.run(["bash", "-eo", "pipefail", "-c", run_block("      - id: filter")], cwd=self.root, env=env, check=True)
        values = dict(s.split("=", 1) for s in self.output.read_text().splitlines())
        self.assertEqual(values.keys(), ALL)
        self.assertTrue(all(v in ("true", "false") for v in values.values()))
        return {scope for scope, value in values.items() if value == "true"}

    def test_required_reads_selected_results_with_the_first_parents_reader(self):
        # The reader in the topic accepts anything. The one on the base records
        # every invocation and insists on receiving the report for its own job.
        self.git("switch", "-q", "main")
        self.add("specs/observe.py", textwrap.dedent("""\
            import sys
            print(*sys.argv[1:])
            if sys.argv[1] == "check" and sys.stdin.read() != sys.argv[3]:
                raise SystemExit("wrong report")
        """))
        base = self.commit()
        self.git("switch", "-q", "topic")
        self.git("merge", "-q", "--ff-only", "main")
        self.add("specs/observe.py", "pass")
        self.integrate()
        commit = self.git("rev-parse", "HEAD")
        temp = self.root / ".git/reports"
        fast = temp / "observations-fast/fast.json"
        formal = temp / "observations-formal-tla/rotation.json"
        for report in (fast, formal):
            report.parent.mkdir(parents=True)
        block = run_block("      - name: Verify the selected observation reports")

        def review(code, tla, sha=commit):
            return subprocess.run(
                ["bash", "-eo", "pipefail", "-c", block], cwd=self.root, text=True,
                env={**os.environ, "GITHUB_SHA": sha, "RUNNER_TEMP": str(temp),
                     "FAST_RESULT": code, "TLA_RESULT": tla},
                timeout=10, capture_output=True,
            )

        self.assertNotEqual(review("success", "skipped").returncode, 0)
        fast.write_text("fast")
        self.assertNotEqual(review("success", "success").returncode, 0)
        formal.write_text("fast")
        self.assertIn("wrong report", review("skipped", "success").stderr)
        formal.write_text("formal-tla")
        self.assertNotEqual(review("success", "success", sha=base).returncode, 0)
        for code, tla in (("success", "skipped"), ("skipped", "success"), ("success", "success")):
            with self.subTest(code=code, tla=tla):
                result = review(code, tla)
                self.assertEqual(result.returncode, 0, result.stderr)
                expected = [f"plan --base {base} --preserve"]
                if code == "success":
                    expected.append("check --job fast --host x86_64-unknown-linux-gnu")
                if tla == "success":
                    expected.append("check --job formal-tla --host x86_64-unknown-linux-gnu")
                self.assertEqual(result.stdout.splitlines(), expected)

    def test_new_workspace_version_checks_official_sizes_on_any_branch(self):
        self.add("Cargo.toml", "[workspace.package]\nversion = '1.2.4'\n")
        base, head = self.integrate()
        # The job measures committed inputs, even if a prior step edits the checkout.
        (self.root / "Cargo.toml").write_text(self.manifest)
        self.assertLessEqual({"release", "release_version"}, self.scopes(base, head))

    def test_dependency_version_alone_keeps_one_build_per_target(self):
        self.add("Cargo.toml", self.manifest + '[workspace.dependencies]\nexample = { version = "1.2.4" }\n')
        selected = self.scopes(*self.integrate())
        self.assertIn("release", selected)
        self.assertNotIn("release_version", selected)

    def test_base_only_version_bump_does_not_mark_a_topic_for_release(self):
        self.add("Cargo.toml", self.manifest + '[workspace.dependencies]\nexample = "2"\n')
        head = self.commit()
        self.git("switch", "-q", "main")
        self.add("Cargo.toml", self.manifest.replace("1.2.3", "1.2.4"))
        self.commit("advance the base version")
        self.git("merge", "-q", "--no-ff", "--no-edit", "topic")
        selected = self.scopes(self.original, head)
        self.assertIn("release", selected)
        self.assertNotIn("release_version", selected)

    def test_release_build_and_mac_timeout_use_the_same_decision(self):
        ci = WORKFLOW.read_text()
        build = WORKFLOW.with_name("release-build.yml").read_text()
        self.assertIn("release_version: ${{ steps.filter.outputs.release_version }}", ci)
        self.assertIn("check_official_size: ${{ startsWith(github.head_ref, 'release/') || "
                      "needs.changes.outputs.release_version == 'true' }}", ci)
        self.assertIn("check_official_size:", build)
        self.assertRegex(build, r"timeout-minutes: .*aarch64-apple-darwin.*inputs\.check_official_size .*40")
        self.assertRegex(build, r"if: .*inputs\.check_official_size .*steps\.archive\.outcome == 'success'")
        self.assertIn("VAPOR_OFFICIAL_BUILD: \"1\"", build)

    def test_base_only_model_and_crate_changes_do_not_expand_a_documentation_pr(self):
        self.add("docs/note.md", "changed on PR")
        self.assertEqual(self.scopes(*self.integrate()), set())

    def test_reviews_alone_keep_the_document_checks(self):
        self.add("cumulus.reviews.json", "renew one review")
        self.assertEqual(self.scopes(*self.integrate()), set())

    def test_guide_and_cumulus_metadata_skip_rust_builds(self):
        self.add("docs/note.md", "revised command")
        self.add("cumulus.json", "selector")
        self.add("cumulus.tests.json", "edit and control")
        self.add("cumulus.reviews.json", "evidence")
        self.assertEqual(self.scopes(*self.integrate()), set())

    def test_schema_and_review_change_checks_the_schema_without_rust(self):
        repo = WORKFLOW.parents[2]
        path = "docs/field-retrieval-feedback.schema.json"
        schema = json.loads((repo / path).read_text())
        self.add("cumulus.reviews.json", "renew one review")
        self.add(path, json.dumps({**schema, "additionalProperties": True}))
        self.assertEqual(self.scopes(*self.integrate()), set())

        for name in ("check-tracked-files.py", "test-field-retrieval-eval.py", "eval-field-retrieval.py"):
            self.add(f"scripts/{name}", (repo / "scripts" / name).read_text())
        run = run_block("        if: steps.filter.outputs.code == 'false'")
        command = ["bash", "-eo", "pipefail", "-c", run]
        result = subprocess.run(command, cwd=self.root, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        (self.root / path).write_text(json.dumps(schema))
        subprocess.run(command, cwd=self.root, capture_output=True, check=True)

    def test_other_paths_alongside_metadata_keep_their_checks(self):
        self.add("cumulus.reviews.json", "renew one review")
        self.add("crates/vapor-vt/src/fixture.rs", "terminal change")
        self.assertTrue({"code", "kani", "windows"} <= self.scopes(*self.integrate()))

    def test_similarly_named_file_is_not_review_metadata(self):
        self.add("cumulus.reviews.json.bak", "other file")
        self.assertEqual(self.scopes(*self.integrate()), {"code"})

    def test_field_example_runs_when_its_guide_changes(self):
        self.add("docs/field-memory.md", "revised writes")
        self.assertEqual(self.scopes(*self.integrate()), {"code"})

    def test_guide_compiled_into_a_linux_test_keeps_the_build(self):
        self.add("docs/programs.md", "changed task")
        self.add("cumulus.tests.json", "document edit")
        self.assertEqual(self.scopes(*self.integrate()), {"code"})

    def test_deletions_and_both_sides_of_renames_retain_their_gates(self):
        self.git("mv", "specs/RemovalFixture.cfg", "docs/model.md")
        self.git("rm", "-q", "proofs/fixture.lean")
        self.add("crates/vapor-providers/src/fixture.rs", "PR code")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla", "tlaheavy", "lean", "release", "windows"})

    def test_wrapper_change_runs_the_rotation_replay(self):
        self.add("crates/vapor/src/swap.rs", "timeout after admission")
        self.assertIn("tla", self.scopes(*self.integrate()))

    def test_kernel_change_runs_the_mission_models(self):
        self.add("crates/vapor-kernel/src/tables.rs", "decision table")
        self.assertIn("tla", self.scopes(*self.integrate()))

    def test_receiver_change_runs_the_mission_models(self):
        self.add("crates/vapor-store/src/mission_effects/tests/recovery.rs", "receiver")
        self.assertIn("tla", self.scopes(*self.integrate()))

    def test_replay_change_runs_the_models_without_heavy_sync(self):
        self.add("specs/rotation-replay.py", "trace comparison")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_observer_change_replays_both_kinds_of_answers(self):
        self.add("specs/observe.py", "report reader")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_expectation_change_replays_both_kinds_of_answers(self):
        self.add("specs/observations/example.json", "expected result")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_proof_runner_change_qualifies_its_own_verification(self):
        self.add("scripts/check-kani.py", "result contract")
        self.assertIn("kani", self.scopes(*self.integrate()))

    def test_checker_pin_selects_every_model_set(self):
        self.add("specs/tla2tools.py", "checker pin")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla", "tlaheavy"})

    def test_mission_case_list_skips_heavy_tla_sets(self):
        self.add("specs/mission-cases.sh", "mission case")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_file_case_list_skips_heavy_tla_sets(self):
        self.add("specs/file-cases.sh", "file retention case")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_sync_recovery_model_selects_heavy_tla_sets(self):
        self.add("specs/GroupRecovery.tla", "recovery model")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla", "tlaheavy"})

    def test_tla_runner_script_selects_heavy_tla_sets(self):
        self.add("specs/check.sh", "runner change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla", "tlaheavy"})

    def test_sealed_journal_schema_selects_the_sync_simulation(self):
        self.add("crates/vapor-store/src/sealed/journal.sql", "journal schema")
        self.assertEqual(self.scopes(*self.integrate()) & {"tla", "tlaheavy", "local_files"}, {"tla", "local_files"})

    def test_sealed_client_selects_the_transport_tests(self):
        self.add("crates/vapor-app-core/src/sealed_files/http.rs", "protocol")
        self.assertIn("local_files", self.scopes(*self.integrate()))

    def test_paired_workspace_selects_the_file_access_tests(self):
        self.add("crates/vapor-app-core/src/mobile_replica.rs", "paired sign-in")
        self.assertIn("local_files", self.scopes(*self.integrate()))

    def test_paired_generation_selects_the_file_access_tests(self):
        self.add("crates/vapor-store/src/replication.rs", "suspension")
        self.assertIn("local_files", self.scopes(*self.integrate()))

    def test_paired_witness_selects_the_file_access_tests(self):
        self.add("crates/vapor-store/src/session_views.rs", "restore")
        self.assertIn("local_files", self.scopes(*self.integrate()))

    def test_paired_scope_stops_at_the_file_boundary(self):
        self.add("crates/vapor-store/src/replication/queue.rs", "icon count")
        self.add("crates/vapor-app-core/src/mobile_replica_view.rs", "presentation")
        self.assertNotIn("local_files", self.scopes(*self.integrate()))

    def test_verifier_selects_the_wasm_build(self):
        self.add("crates/vapor-relay-verifier/src/lib.rs", "profile")
        self.assertIn("local_files", self.scopes(*self.integrate()))

    def test_sealed_scope_stops_at_the_directory_boundary(self):
        self.add("crates/vapor-store/src/sealed_cache.rs", "unrelated store change")
        self.assertFalse(self.scopes(*self.integrate()) & {"tla", "tlaheavy", "local_files"})

    def test_sealed_case_list_skips_heavy_tla_sets(self):
        self.add("specs/sealed-cases.sh", "sealed case")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "tla"})

    def test_routing_guide_runs_the_unix_and_windows_examples_without_release_archives(self):
        self.add("docs/programmable-routing.md", "routing snippet")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "windows"})

    def test_native_workflow_itself_requires_the_windows_job(self):
        self.add(".github/workflows/windows-host-qualification.yml", "qualification")
        self.assertIn("windows", self.scopes(*self.integrate()))

    def test_import_helper_selects_file_qualification(self):
        self.add("crates/vapor-os/src/import_file.rs", "fixture")
        self.assertTrue({"local_files", "paired_preview"} <= self.scopes(*self.integrate()))

    def test_paired_preview_selects_the_host_adapter(self):
        self.add("crates/vapord/src/files/paired_preview.rs", "pairing change")
        self.assertIn("paired_preview", self.scopes(*self.integrate()))

    def test_paired_session_host_selects_the_opt_in_check(self):
        self.add("crates/vapord/src/session_approval/input/phone.rs", "input change")
        self.assertIn("paired_preview", self.scopes(*self.integrate()))

    def test_other_daemon_work_skips_paired_preview(self):
        self.add("crates/vapord/src/command.rs", "help change")
        self.assertNotIn("paired_preview", self.scopes(*self.integrate()))

    def test_follower_uses_its_dedicated_conformance_job(self):
        self.add("crates/vapor-client/src/http.rs", "client change")
        scopes = self.scopes(*self.integrate())
        self.assertIn("client", scopes)
        self.assertNotIn("shadow", scopes)

    def test_apple_dependency_change_qualifies_the_sdk_and_packages(self):
        self.add("crates/vapor-store/Cargo.toml", "[package]")
        self.assertTrue({"apple_sdk", "release"} <= self.scopes(*self.integrate()))

    def test_swift_agent_sources_use_the_existing_mac_job(self):
        self.add("swift/VaporAgents/Client.swift", "agent change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "macos"})

    def test_swift_agent_package_uses_the_existing_mac_job(self):
        self.add("Package.swift", "agent package")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "macos"})

    def test_swift_agent_fixture_uses_the_existing_mac_job(self):
        self.add("scripts/test-agent.py", "agent fixture")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "macos"})

    def test_embedded_history_importer_qualifies_the_release_archives(self):
        self.add("scripts/backfill-prompt-history.py", "importer change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_restart_guard_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-daemon-restart-guard.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_mission_edit_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-mission-edit.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_live_fuel_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-mission-fuel.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_runtime_suite_plan_qualifies_the_release_archives(self):
        self.add("scripts/runtime-suites.py", "runtime suite change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_host_health_record_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-host-health-record.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_nested_host_health_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-passive-host-health.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_automatic_mission_panel_readers_alone_qualify_the_release_archives(self):
        self.add("scripts/test-panel-readers.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_terminal_profile_alone_checks_the_linux_and_windows_packages(self):
        self.add("scripts/test-terminal-profile.py", "restart check")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "windows", "release"})

    def test_selection_disclosure_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-selection-disclosure.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_session_approval_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-session-approval.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_field_feedback_fixture_alone_qualifies_the_release_archives(self):
        self.add("scripts/test-field-feedback-package.py", "fixture change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_field_retrieval_scorer_alone_qualifies_the_release_archives(self):
        self.add("scripts/eval-field-retrieval.py", "scorer change")
        self.assertEqual(self.scopes(*self.integrate()), {"code", "release"})

    def test_no_change_in_the_merged_tree_skips_pr_gates(self):
        self.add("crates/vapor-vt/src/base.rs", "base-only")
        self.add("specs/GroupChainOther.cfg", "base-only")
        self.assertEqual(self.scopes(*self.integrate()), set())

    def test_option_shaped_name_is_literal_input(self):
        self.add("-n", "a filename, independent of shell options")
        self.assertEqual(self.scopes(*self.integrate()), {"code"})

    def test_quoted_paths_choose_full_checks(self):
        self.add("docs/two\nlines.md", "valid Git pathname")
        self.assertEqual(self.scopes(*self.integrate()), ALL)

    def test_fast_forwarded_base_branch_uses_first_merge_parent_without_expanding_scopes(self):
        self.add("docs/note.md", "topic")
        base, head = self.integrate()
        self.assertNotEqual(self.original, base)
        self.assertEqual(self.scopes(self.original, head), set())

    def test_unverified_integration_runs_every_pr_gate(self):
        self.add("docs/note.md", "topic")
        base, head = self.integrate()
        merge = self.git("rev-parse", "HEAD")
        self.git("switch", "-qc", "divergent", self.original)
        self.add("docs/divergent.md", "divergent")
        divergent = self.commit("divergent base")
        self.git("switch", "-q", "--detach", merge)
        for wrong_base, wrong_head, wrong_tree in [
            (divergent, head, None),
            (head, head, None),
            ("--not-a-sha", head, None),
            (base, self.original, None),
            (base, head, self.original),
        ]:
            self.assertEqual(self.scopes(wrong_base, wrong_head, integration=wrong_tree), ALL)
        self.git("switch", "-q", "--detach", head)
        self.assertEqual(self.scopes(base, head), ALL)
        self.assertEqual(self.scopes(self.original, ""), ALL)
        # Like a depth-one Actions checkout, Git cannot traverse either merge parent.
        self.git("switch", "-q", "--detach", merge)
        (self.root / ".git/shallow").write_text(merge + "\n")
        self.assertEqual(self.scopes(base, head), ALL)
        self.assertEqual(self.scopes(base, head, event="push"), ALL - {"release", "release_version", "tlaheavy", "apple_sdk", "windows", "paired_preview"})

class RequiredResults(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        workflow, required = WORKFLOW.read_text().split("\n  required:\n")
        # Read the actual job conditions independently of the aggregate mapping.
        jobs = re.findall(r"^    needs: \[([^]]+)\]", required, re.M)[0].split(", ")
        cls.scopes = {}
        for job in jobs:
            if job == "changes":
                continue
            body = re.split(r"\n  [a-z-]+:\n", workflow.split(f"\n  {job}:\n", 1)[1], maxsplit=1)[0]
            match = re.search(r"^    if: needs\.changes\.outputs\.(\w+) == 'true'$", body, re.M)
            if not match:
                raise AssertionError(f"{job} needs a tested condition")
            cls.scopes[job] = match[1]
        cls.script = run_block("      - name: Check every result")

    def test_required_downloads_each_selected_report_and_rejects_digest_mismatches(self):
        required = WORKFLOW.read_text().split("\n  required:\n", 1)[1]
        downloads = [step.splitlines() for step in required.split("\n      - ")
                     if step.startswith("uses: actions/download-artifact@")]
        self.assertEqual(len(downloads), 2)
        for job in ("fast", "formal-tla"):
            name = f"          name: observations-{job}"
            step, = [lines for lines in downloads if name in lines]
            self.assertIn(f"        if: needs.{job}.result == 'success'", step)
            self.assertIn("          path: ${{ runner.temp }}/observations-" + job, step)
            self.assertIn("          digest-mismatch: error", step)

    def sample(self, selected):
        jobs = {"changes": {"result": "success", "outputs": {}}}
        for job, scope in self.scopes.items():
            jobs["changes"]["outputs"][scope] = "true" if selected else "false"
            jobs[job] = {"result": "success" if selected else "skipped"}
        return jobs

    def check(self, jobs, passes):
        result = subprocess.run(
            ["bash", "-eo", "pipefail", "-c", self.script],
            env={**os.environ, "NEEDS_JSON": json.dumps(jobs)},
            text=True, capture_output=True, timeout=10,
        )
        self.assertEqual(result.returncode == 0, passes, result.stdout + result.stderr)

    def test_selected_jobs_must_succeed_and_excluded_jobs_must_skip(self):
        for selected in (True, False):
            self.check(self.sample(selected), True)
            for job in self.scopes:
                with self.subTest(job=job, selected=selected):
                    jobs = self.sample(selected)
                    jobs[job]["result"] = "skipped" if selected else "success"
                    self.check(jobs, False)

    def test_each_condition_selects_exactly_its_jobs(self):
        for scope in set(self.scopes.values()):
            jobs = self.sample(False)
            jobs["changes"]["outputs"][scope] = "true"
            for name, condition in self.scopes.items():
                if condition == scope:
                    jobs[name]["result"] = "success"
            with self.subTest(scope=scope):
                self.check(jobs, True)

    def test_missing_selection_results_and_failures_are_not_skips(self):
        for job, status in [("changes", "failure"), ("formal-lean", "cancelled"),
                            ("windows", "failure"), ("fast-release", "cancelled"),
                            ("wide-dst", "failure"), ("formal-kani", "")]:
            jobs = self.sample(True)
            jobs[job]["result"] = status
            self.check(jobs, False)
        for value in ("", "unknown"):
            jobs = self.sample(False)
            jobs["changes"]["outputs"]["tla"] = value
            self.check(jobs, False)
        jobs = self.sample(True)
        del jobs["formal-tla"]
        self.check(jobs, False)
        jobs = self.sample(True)
        jobs["extra"] = {"result": "skipped"}
        self.check(jobs, False)


if __name__ == "__main__":
    unittest.main()
