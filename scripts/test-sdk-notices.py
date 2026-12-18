#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Offline checks for public and paired Apple SDK notice inventories."""
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SDK = runpy.run_path(str(Path(__file__).with_name("sdk-notices.py")))
PINS = json.loads((SDK["UPSTREAM"] / "paired-watch.json").read_text())


def package(name, key=None):
    return dict(id=key or name, name=name, version="1.0.0", source=None, license="MIT")


class Notices(unittest.TestCase):
    def test_private_graph_adds_only_the_selected_normal_dependencies(self):
        names = ["vapor-app-core", "public", "vapor-view", "backend", "build", "unrelated"]
        packages = [package(name) for name in names]
        graph = [dict(id=name, deps=[]) for name in names]
        graph[0]["deps"] = [dict(pkg="public", dep_kinds=[dict(kind=None)]),
                            dict(pkg="build", dep_kinds=[dict(kind="build")])]
        graph[2]["deps"] = [dict(pkg="unrelated", dep_kinds=[dict(kind=None)])]
        targets = []

        def cargo(args, **kwargs):
            self.assertIn("--locked", args)
            if args[1] == "metadata":
                self.assertEqual(args[args.index("--features") + 1], "vapor-app-core/native-session")
                return json.dumps(dict(packages=packages, resolve=dict(nodes=graph)))
            self.assertEqual(args[1], "tree")
            self.assertEqual(args[args.index("-p") + 1], "vapor-app-core")
            self.assertEqual(args[args.index("--features") + 1], "native-session,paired-watch")
            self.assertEqual(args[args.index("--edges") + 1], "normal")
            target = args[args.index("--target") + 1]
            targets.append(target)
            extra = "backend v1.0.0\n" if target == SDK["TARGETS"][-1] else ""
            return "vapor-app-core v1.0.0 (local)\nvapor-view v1.0.0\nvapor-view v1.0.0 (*)\n" + extra

        with tempfile.TemporaryDirectory() as directory, patch.object(subprocess, "check_output", cargo):
            output = Path(directory) / "notices"
            SDK["main"]([str(output)])
            public = output.read_bytes()
            self.assertEqual(targets, [])
            self.assertIn(b"public 1.0.0", public)
            self.assertNotIn(b"vapor-view", public)
            SDK["main"](["--private-paired-watch", str(output)])
            private = output.read_bytes()
            self.assertEqual(targets, list(SDK["TARGETS"]))
            for name in names[:4]:
                self.assertEqual(private.count(f"{name} 1.0.0".encode()), 1)
            for name in names[4:]:
                self.assertNotIn(f"{name} 1.0.0".encode(), private)
            SDK["main"]([str(output)])
            self.assertEqual(public, output.read_bytes())

    def test_missing_and_ambiguous_sources_fail_closed(self):
        index = {"app": package("vapor-app-core"), "watch": package("vapor-view")}
        rows = "vapor-app-core v1.0.0\nvapor-view v1.0.0\n"
        for text, packages in [
            ("vapor-app-core v1.0.0\n", index),
            (rows + "absent v1.0.0\n", index),
            (rows, dict(index, second=package("vapor-view", "second"))),
        ]:
            with patch.object(subprocess, "check_output", return_value=text), self.assertRaises(ValueError):
                SDK["paired_packages"]("fixture", packages)

    def test_exact_license_bytes_and_source_names(self):
        for key, files in PINS.items():
            repo, revision = key.split("@")
            self.assertRegex(revision, r"^[a-f0-9]{40}$")
            entries = SDK["paired_licenses"](repo, revision, files)
            self.assertEqual(len(entries), len(files))
            for (source, path), name in zip(entries, files):
                self.assertTrue(path.is_file())
                self.assertEqual(source, f"https://github.com/{repo}/blob/{revision}/{name}")
                with self.assertRaises(ValueError):
                    SDK["paired_licenses"](repo, revision, {name: "0" * 64})
                for bad in (str(path), f"../{path.parent.name}/{name}"):
                    with self.assertRaises(ValueError):
                        SDK["paired_licenses"](repo, revision, {bad: files[name]})
            with self.assertRaises(ValueError):
                SDK["paired_licenses"](repo, revision, {})

    def test_shared_repository_still_requires_the_exact_commit(self):
        repo = "algesten/str0m"
        commits = [key.split("@")[1] for key in PINS if key.startswith(repo + "@")]
        self.assertEqual(len(commits), 2)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            item = dict(name="str0m-proto", manifest_path=str(path / "Cargo.toml"), license_file=None,
                        source="registry", repository=f"https://github.com/{repo}.git")
            version = path / ".cargo_vcs_info.json"
            for revision in commits:
                version.write_text(json.dumps({"git": {"sha1": revision}}))
                source, _ = SDK["license_files"](item, {}, PINS)[0]
                self.assertIn(revision, source)
                with self.assertRaises(ValueError):
                    SDK["license_files"](item, {})
                with self.assertRaises(ValueError):
                    SDK["license_files"](dict(item, repository=f"https://example.invalid/{repo}"), {}, PINS)
            version.write_text(json.dumps({"git": {"sha1": "0" * 40}}))
            with self.assertRaises(ValueError):
                SDK["license_files"](item, {}, PINS)


if __name__ == "__main__":
    unittest.main()
