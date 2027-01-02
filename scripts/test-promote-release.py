# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Offline rehearsal of promotion, including a skipped signed trial on a green release."""
from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("promotion", Path(__file__).with_name("promote-release.py"))
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)

TAG, OLD, SHA = "v0.8.29", "v0.8.28", "1" * 40
SIGNED = "Run the signed Mac archive"


def jobs():
    return [{"name": name, "head_sha": SHA, "conclusion": "success",
             "steps": [{"name": step, "conclusion": "success"} for step in required]}
            for name, required in p.TRIALS.items()]


class Trial(unittest.TestCase):
    def setUp(self):
        messages = redirect_stdout(io.StringIO())
        messages.__enter__()
        self.addCleanup(messages.__exit__, None, None, None)

    # [update.signed] A skipped step leaves a successful job with no trial.
    def test_indispensable_steps(self):
        checks = jobs()
        p.trials(checks, SHA)
        mac = next(j for j in checks if j["name"] == SIGNED)
        self.assertIn("Check who signed the programs", p.TRIALS[SIGNED])
        self.assertIn("Test installation and rehearse recovery on upgrades", p.TRIALS[SIGNED])
        for step in mac["steps"]:
            step["conclusion"] = "skipped"
        with self.assertRaisesRegex(ValueError, "signed Mac archive"):
            p.trials(checks, SHA)
        for n, job in enumerate(jobs()):
            for step in job["steps"]:
                with self.subTest(job=job["name"], step=step["name"]):
                    altered = jobs()
                    altered[n]["steps"] = [s for s in job["steps"] if s["name"] != step["name"]]
                    with self.assertRaises(ValueError):
                        p.trials(altered, SHA)
        with self.assertRaises(ValueError):
            p.trials(jobs(), "2" * 40)

    def test_candidate(self):
        snapshot = dict(id=7, tag_name=TAG, immutable=True, prerelease=True, draft=False)
        p.candidate(snapshot, TAG, OLD)
        for edit in ({"draft": True}, {"prerelease": False}, {"immutable": False}, {"tag_name": "v0.8.30"}):
            with self.assertRaises(ValueError):
                p.candidate(snapshot | edit, TAG, OLD)
        for prior in ("v0.8.30", TAG, "v0.8.29-beta", "desktop-v0.8.10-1", "v0.8.01"):
            with self.assertRaises(ValueError):
                p.candidate(snapshot, TAG, prior)

    def test_policy(self):
        for channel, expected in (("stable", OLD), ("beta", TAG)):
            doc = dict(product="vapor", channel=channel, blocked=[], minSupported=None, rolloutPercent=100,
                       latest={"tag": expected, "version": expected[1:], "manifestUrl": p.url(expected, p.MANIFEST)})
            p.policy(doc, channel, expected, TAG)
            p.policy(doc | {"blocked": ["0.8.14"], "rolloutPercent": 1}, channel, expected, TAG)
            for blocked in (TAG, TAG[1:], TAG[1:] + "+test", "  " + TAG + " ", {"version": TAG}):
                with self.subTest(blocked=blocked), self.assertRaises(ValueError):
                    p.policy(doc | {"blocked": [blocked]}, channel, expected, TAG)
            for rollout in (0, -1, 101, None, True, 25.5, "100"):
                with self.subTest(rollout=rollout), self.assertRaises(ValueError):
                    p.policy(doc | {"rolloutPercent": rollout}, channel, expected, TAG)
            for edit in ({"product": "vapor-ios"}, {"latest": None},
                         {"latest": doc["latest"] | {"tag": "v0.9.0"}},
                         {"latest": doc["latest"] | {"manifestUrl": None}}):
                with self.assertRaises(ValueError):
                    p.policy(doc | edit, channel, expected, TAG)

    def test_every_key_family_must_be_understood_before_verification(self):
        entry = '"' + 'A' * 43 + '="'
        declaration = "pub const RELEASE_KEYS: &[&str] = &["
        valid = declaration + "\n// public keys\n" + entry + ', "ed25519:' + entry[1:] + ",\n];"
        self.assertEqual(p.updater_keys(valid), [bytes(32), bytes(32)])
        for wrong in (entry, "", "// " + valid, declaration + "];", valid + valid,
                      valid.replace("ed25519:", "mldsa65:"), valid.replace("ed25519:", "unknown:"),
                      valid.replace("ed25519:", "ed25519:x"), valid.replace("RELEASE_KEYS", "OLD")):
            with self.subTest(ring=wrong), self.assertRaises(ValueError):
                p.updater_keys(wrong)

    def test_manifest_and_provenance(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            sums = {}
            for name in p.archives(TAG):
                data = name.encode()
                (folder / name).write_bytes(data)
                sums[name] = hashlib.sha256(data).hexdigest()
            invocation = f"https://github.com/{p.REPO}/actions/runs/42/attempts/1"
            subjects = [{"name": name, "digest": {"sha256": digest}} for name, digest in sums.items()]
            verified = [{"verificationResult": {"statement": {
                "subject": subjects, "predicate": {"runDetails": {"metadata": {"invocationId": invocation}}}
            }}}]
            p.provenance(verified, sums, 42, 1)
            with self.assertRaises(ValueError):
                p.provenance(verified, sums, 42, 2)
            subjects.pop()
            with self.assertRaises(ValueError):
                p.provenance(verified, sums, 42, 1)
            lines = [f"{digest}  {name}\n" for name, digest in sums.items()]
            (folder / "SHA256SUMS").write_text("".join(lines))
            generated = p.manifest(TAG, p.REPO, folder, "2027-01-01T00:00:00Z")
            raw = (folder / p.MANIFEST).write_text(json.dumps(generated))
            self.assertGreater(raw, 0)
            self.assertEqual(p.contents(folder, TAG), sums)
            for key, wrong in (("artifacts", []), ("channel", "beta"), ("product", "vapor-field")):
                (folder / p.MANIFEST).write_text(json.dumps(generated | {key: wrong}))
                with self.assertRaises(ValueError):
                    p.contents(folder, TAG)
            (folder / p.MANIFEST).write_text(json.dumps(generated))
            (folder / "SHA256SUMS").write_text("".join(lines[:-1] + [lines[0]]))
            with self.assertRaises(ValueError):
                p.contents(folder, TAG)
            (folder / "SHA256SUMS").write_text("".join(lines))
            (folder / next(iter(sums))).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                p.contents(folder, TAG)

    def test_snapshot(self):
        # No network or GitHub credentials. The aggregate run stays green in every case.
        args = p.arguments([TAG, "--from-tag", OLD, "--commit", SHA, "--run", "42"])
        release = dict(id=7, tag_name=TAG, immutable=True, prerelease=True, draft=False,
                       assets=[dict(name=n, state="uploaded", id=i, size=1, digest="sha256:" + "a" * 64)
                               for i, n in enumerate(p.archives(TAG) | {"SHA256SUMS", p.MANIFEST, p.MANIFEST + ".sig"})])
        rows = jobs()
        run = dict(id=42, path=p.WORKFLOW, event="push", head_sha=SHA, head_branch=TAG, run_attempt=2,
                   repository={"full_name": p.REPO}, conclusion="success", status="completed")
        checks = f"actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={SHA}"
        values = {"releases/tags/" + TAG: release, "commits/refs/tags/" + TAG: {"sha": SHA},
                  f"compare/{SHA}...main": {"merge_base_commit": {"sha": SHA}},
                  checks: {"workflow_runs": [{"head_sha": SHA, "conclusion": "success"}]},
                  "actions/runs/42": run, "actions/runs/42/jobs?per_page=100": {"total_count": len(rows), "jobs": rows},
                  "releases/latest": {"tag_name": OLD}, "releases?per_page=100": [release]}

        def updates(address, limit):
            channel = address.split("=")[-1]
            expected = OLD if channel == "stable" else TAG
            return json.dumps(dict(product="vapor", channel=channel, blocked=[], minSupported=None, rolloutPercent=100,
                                   latest={"tag": expected, "version": expected[1:], "manifestUrl": p.url(expected, p.MANIFEST)}))

        with patch.object(p, "api", side_effect=lambda key: values[key]), patch.object(p, "get", updates), \
                patch.object(p, "source", return_value='STABLE = "0.8.28"') as pinned:
            self.assertEqual(p.snapshot(args)["attempt"], 2)
            for key, wrong in (("releases/latest", {"tag_name": TAG}), ("commits/refs/tags/" + TAG, {"sha": "0" * 40}),
                               ("actions/runs/42", run | {"head_branch": OLD}), (checks, {"workflow_runs": []}),
                               ("actions/runs/42", run | {"event": "workflow_dispatch"}),
                               ("releases/tags/" + TAG, release | {"assets": release["assets"][1:]}),
                               ("releases?per_page=100", [release, release | {"id": 8, "tag_name": "v0.8.30"}])):
                original, values[key] = values[key], wrong
                with self.assertRaises(ValueError):
                    p.snapshot(args)
                values[key] = original
            pinned.return_value = 'STABLE = "0.8.7"'
            with self.assertRaisesRegex(ValueError, "recovery"):
                p.snapshot(args)

    def test_only_full_publish_flag_can_request_a_write(self):
        args = [TAG, "--from-tag", OLD, "--commit", SHA, "--run", "42"]
        self.assertFalse(p.arguments(args).publish)
        self.assertTrue(p.arguments([*args, "--publish"]).publish)
        for size in range(3, len("--publish")):
            flag = "--publish"[:size]
            with self.subTest(flag=flag), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                p.arguments([*args, flag])

    def test_one_write_and_read_back(self):
        receipt = {"tag_name": TAG, "id": 7, "prerelease": False}
        with patch.object(p, "api", side_effect=[receipt, receipt]) as gh:
            p.publish(7, TAG)
            self.assertEqual(len(gh.mock_calls), 2)
            self.assertEqual(gh.call_args_list[0].args,
                             ("releases/7", "--method", "PATCH", "-F", "prerelease=false", "-f", "make_latest=true"))
            self.assertEqual(gh.call_args_list[1].args, ("releases/latest",))
        with patch.object(p, "api", side_effect=InterruptedError) as gh:
            with self.assertRaises(InterruptedError):
                p.publish(7, TAG)
            gh.assert_called_once()

    def test_dry_run_interruption_and_concurrent_release(self):
        options = p.arguments([TAG, "--from-tag", OLD, "--commit", SHA, "--run", "42"])
        state = {"id": 7, "head": SHA, "assets": {"digest": "one"}}
        for publish in (False, True):
            options.publish = publish
            with patch.object(p, "snapshot", return_value=state), patch.object(p, "packages"), \
                    patch.object(p, "publish") as edit:
                p.promote(options)
                self.assertEqual(edit.call_count, int(publish))
        with patch.object(p, "snapshot", return_value=state), \
                patch.object(p, "packages", side_effect=InterruptedError), patch.object(p, "publish") as edit:
            with self.assertRaises(InterruptedError):
                p.promote(options)
            edit.assert_not_called()
        for key, value in (("id", 8), ("head", "2" * 40), ("assets", {})):
            changed = copy.deepcopy(state)
            changed[key] = value
            with patch.object(p, "snapshot", side_effect=[state, changed]), patch.object(p, "packages"), \
                    patch.object(p, "publish") as edit:
                with self.assertRaises(ValueError):
                    p.promote(options)
                edit.assert_not_called()


if __name__ == "__main__":
    unittest.main()
