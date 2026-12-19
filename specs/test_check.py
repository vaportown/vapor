# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the checker protocol without starting a JVM or downloading the jar."""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
COMPLETE = "Model checking completed. No error has been found."
COUNTS = "17 states generated, 12 distinct states found, 0 states left on queue."
FINISHED = "Finished in 00s at (2026-12-01 00:00:00)"
VIOLATION = "Error: Invariant RejudgeConverges is violated.\n<Tick <GetRemoval <Apply"


class Checker(unittest.TestCase):
    def batch(self, broken="", workers=4):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for name in ("check.sh", "file-cases.sh", "sealed-cases.sh"):
                shutil.copyfile(HERE / name, root / name)
            (root / "validate_trace.py").write_text("")
            (root / "mission-cases.sh").write_text("".join(
                f"expect_violation Sample Sample{i}.cfg MustFail{' full' if i in (7, 16) else ''}\n"
                for i in range(19)
            ))
            java = r"""
                getconf() { echo "$WORKERS"; }
                java() {
                    if [[ $1 == -version ]]; then return 0; fi
                    local mode=full
                    if [[ "$*" == *TieredStopAtLevel=1* ]]; then mode=short; fi
                    while [[ $1 != -config && $# -gt 1 ]]; do shift; done
                    printf '%s %s\n' "$2" "$mode" >> "$CALLS"
                    if [[ $2 == "$BROKEN" ]]; then return 0; fi
                    echo 'Error: Invariant MustFail is violated.'
                    if [[ $BROKEN == mixed && $2 == Sample4.cfg ]]; then echo 'Error: Another failure'; fi
                    echo 'Finished in 00s at (2026-12-01 00:00:00)'
                    return 12
                }
                mktemp() {
                    local path
                    path=$(command mktemp "$@") || return 1
                    if [[ $path == */queue.* ]]; then
                        case $BROKEN in
                            claim) mkdir "$path/5" ;;
                            interrupted) : > "$path/5" ;;
                            duplicate) printf 'extra run\n' > "$path/5.7" ;;
                        esac
                    fi
                    printf '%s\n' "$path"
                }
                export -f java getconf mktemp
                bash check.sh
            """
            calls = root / "calls"
            result = subprocess.run(
                ["bash", "-c", java], cwd=root, text=True, capture_output=True, timeout=30,
                env=dict(os.environ, TLA_SET="main-mission", TLA2TOOLS_JAR=str(root / "check.sh"),
                         CI="false", GITHUB_ACTIONS="true", CALLS=str(calls), BROKEN=broken,
                         WORKERS=str(workers)),
            )
            return result, calls.read_text().splitlines()

    def test_one_checker_per_control_including_slow_cases_and_after_a_failure(self):
        for workers, broken in ((1, ""), (4, ""), (4, "Sample7.cfg")):
            with self.subTest(workers=workers, broken=broken):
                result, calls = self.batch(broken, workers)
                self.assertEqual(result.returncode == 0, not broken, result.stderr)
                self.assertCountEqual(calls, [
                    f"Sample{i}.cfg {'full' if i in (7, 16) else 'short'}" for i in range(19)
                ])
                if workers == 1:
                    self.assertEqual(calls[:2], ["Sample16.cfg full", "Sample7.cfg full"])
                self.assertEqual(result.stdout.count("model-search "), len(calls))
                if broken:
                    self.assertIn("Sample7.cfg", result.stdout)

    def test_blocked_or_interrupted_claim_fails_without_repeating_other_cases(self):
        for broken in ("claim", "interrupted"):
            with self.subTest(broken=broken):
                result, calls = self.batch(broken)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Missing TLC result for", result.stderr)
                self.assertEqual(len(calls), 18, calls)
                self.assertEqual(len(set(calls)), 18, calls)
                self.assertEqual(result.stdout.count("model-search "), 18)

    def test_mission_control_with_another_error_fails_the_batch(self):
        result, calls = self.batch("mixed")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Sample4.cfg", result.stdout)
        self.assertEqual(len(calls), 19, calls)
        self.assertEqual(len(set(calls)), 19, calls)

    def test_second_worker_result_cannot_overwrite_or_hide_the_first(self):
        result, calls = self.batch("duplicate")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Duplicate TLC results for", result.stderr)
        self.assertEqual(len(calls), 19, calls)
        self.assertIn("Sample18.cfg", result.stdout)

    def check(self, output, status=0, name="group"):
        java = """
            java() {
              if [[ $1 == -version ]]; then return 0; fi
              printf '%s\\n' "$TRANSCRIPT"
              return "$STATUS"
            }
            export -f java
            bash check.sh
        """
        return subprocess.run(
            ["bash", "-c", java], cwd=HERE, text=True, capture_output=True, timeout=20,
            env=dict(os.environ, STATUS=str(status), TRANSCRIPT=output, TLA_SET=name,
                     TLA2TOOLS_JAR=str(HERE / "check.sh"), CI="false", GITHUB_ACTIONS="true"),
        )

    def test_timings_escape_control_capture_without_changing_the_verdict(self):
        cases = [
            (self.check(COMPLETE + "\n" + COUNTS), ["GroupChain.cfg"], 0),
            (self.check(VIOLATION + "\n" + FINISHED,
                        12, "removal-keep0-ask"),
             ["RemovalKeep0NoAsk.cfg", "RemovalKeep0AskEmpty.cfg"], 12),
        ]
        for result, configs, code in cases:
            self.assertEqual(result.returncode, 0, result.stderr)
            records = [json.loads(line.removeprefix("model-search ")) for line in result.stdout.splitlines()
                       if line.startswith("model-search ")]
            self.assertEqual([r["config"] for r in records], configs)
            for r in records:
                self.assertEqual(r["tlc_exit"], code)
                self.assertGreaterEqual(r["elapsed_s"], 0)
                self.assertGreaterEqual(r["start_s"], 0)

    def test_buffered_counts_identify_searches_of_the_same_module(self):
        # Every simulated search succeeds, so the negative controls must fail.
        result = self.check(COMPLETE + "\n" + COUNTS, name="files")
        self.assertNotEqual(result.returncode, 0)
        for config in ("FileGc.cfg", "FileGcCopies.cfg"):
            block = f"==> Running TLC on FileGc.tla with {config}...\n{COMPLETE}\n{COUNTS}"
            self.assertEqual(result.stdout.count(block), 1, config)

    def test_zero_exit_needs_a_completed_nonempty_search(self):
        for bad in ("", COMPLETE, COUNTS, COMPLETE + "\n" + COUNTS.replace("0 states left", "1 states left"),
                    COMPLETE + "\n" + COUNTS.replace("12 distinct", "0 distinct")):
            with self.subTest(output=bad):
                result = self.check(bad)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("GroupChain.cfg", result.stderr)
        ok = COMPLETE + "\n" + COUNTS
        self.assertEqual(self.check(ok).returncode, 0)
        self.assertNotEqual(self.check(ok, 13).returncode, 0)

    def test_wrong_invariant_and_unexpected_success_both_fail(self):
        for status in (12, 0):
            result = self.check("Error: Invariant NotTheRightOne is violated.", status, "removal-keep0-ask")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("RemovalKeep0NoAsk.cfg", result.stderr)

    def test_control_requires_one_finished_counterexample_and_no_other_errors(self):
        ok = VIOLATION + "\n" + FINISHED
        self.assertEqual(self.check(ok, 12, "removal-keep0-ask").returncode, 0)
        for bad in (
            VIOLATION, FINISHED + "\n" + VIOLATION, ok + "\n" + ok,
            ok + "\nError: Unexpected exception", COMPLETE + "\n" + ok,
            "Error: Invariant Unexpected is violated.\n" + ok,
        ):
            with self.subTest(output=bad):
                result = self.check(bad, 12, "removal-keep0-ask")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("RemovalKeep0NoAsk.cfg", result.stderr)

    def test_require_one_consistent_final_summary(self):
        ok = COMPLETE + "\n" + COUNTS
        for bad in (
            ok.replace("17 states", "1,,7 states"),
            ok.replace("17 states", "11 states"),
            COUNTS + "\n" + COMPLETE,
            ok + "\n" + COUNTS,
            ok + "\n" + ok,
            ok + "\nError: Invariant Safety is violated.",
        ):
            with self.subTest(output=bad):
                result = self.check(bad)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("GroupChain.cfg", result.stderr)
        self.assertEqual(self.check(ok.replace("17 states", "1,017 states")).returncode, 0)


class SearchEvidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.search = runpy.run_path(str(HERE / "check_search.py"))

    def test_same_states_different_edges(self):
        graph = self.search["graph"]
        a = b'1 [label="zero",style = filled]'
        b = b'-2 [label="one"];'
        step = b'1 -> -2 [label=""];'
        reset = b'-2 -> 1 [label=""];'
        nodes = [a, b, step]
        expected = graph(nodes)
        self.assertEqual(expected[:2], (2, 1))
        # Ignore only duplicate edges, stuttering, line order, and TLC's IDs.
        same = [step, b, a, step, b'1 -> 1 [label=""];']
        self.assertEqual(expected, graph([line.replace(b"-2", b"3") for line in same]))
        for changed in (nodes + [reset], [a, b, reset], [a, b.replace(b"one", b"two"), step],
                        [a.replace(b",style = filled", b""), b.replace(b'"]', b'",style = filled]'), step]):
            self.assertNotEqual(graph(changed)[2], expected[2])
        for bad in ([a, step], nodes + [a], nodes + [b'2 -> ?'], [b, step], [a, b]):
            with self.assertRaises(ValueError):
                graph(bad)

    def test_bounded_search_keeps_coverage_and_records_lower_work(self):
        check = self.search["check_counts"]
        cases = {"One.cfg": (101, 71), "Two.cfg": (22, 19)}
        rows = ["One.cfg 101 71", "Two.cfg 22 19"]
        check(rows, cases)
        for changed in (rows[1:], rows * 2, ["One.cfg 101 70", rows[1]],
                        ["One.cfg 102 71", rows[1]], ["One.cfg 100 71", rows[1]]):
            with self.assertRaises(ValueError):
                check(changed, cases)


if __name__ == "__main__":
    unittest.main()
