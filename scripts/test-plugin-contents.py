#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the publication boundary with synthetic input and no signing material."""
import importlib.util
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

spec = importlib.util.spec_from_file_location("registry", Path(__file__).with_name("verify-plugin-registry.py"))
registry = importlib.util.module_from_spec(spec)
spec.loader.exec_module(registry)

class PackageBoundary(unittest.TestCase):
    def test_only_declared_source_enters_the_review(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            code = root / "forum-plugin.ts"
            code.write_text("export default {}", encoding="utf-8")
            index = root / "private.json"
            index.write_text('{"local":"private fixture"}', encoding="utf-8")
            def review():
                bundle = registry.authored_package(root, "@vapor/forum", "1.2.3")
                return registry.review(bundle)
            before = review()
            self.assertEqual(before["source_file"], code.name)
            self.assertNotIn("private fixture", json.dumps(before))
            index.write_text("another private value", encoding="utf-8")
            self.assertEqual(review(), before)
            code.write_text("export default { value: 2 }", encoding="utf-8")
            self.assertNotEqual(review()["payload_sha256"], before["payload_sha256"])
            code.unlink()
            code.symlink_to(index)
            with self.assertRaises((ValueError, OSError)):
                review()
            code.unlink()
            os.link(index, code)
            with self.assertRaises(ValueError):
                review()

    def test_reviewed_digest_is_required_before_reading_any_signing_material(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "forum-plugin.ts"
            source.write_text("export default {}", encoding="utf-8")
            review = registry.review(registry.authored_package(root, "@vapor/forum", "1.2.3"))
            source.write_text("export default { value: 3 }", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "differs from the reviewed payload"):
                registry.sign_registry(root, "", "1.2.3", None, root, "@vapor/forum", review["payload_sha256"])

    def test_undeclared_fields_fail_at_each_level(self):
        sample = json.loads(next((registry.REGISTRY / "blobs").glob("*.vpkg")).read_bytes())
        for scope in ["bundle", "permissions"]:
            data = json.loads(json.dumps(sample))
            (data if scope == "bundle" else data[scope])["local_state"] = {"private": 1}
            with self.subTest(scope=scope), self.assertRaises(ValueError):
                registry.message(data)
        with self.assertRaises(ValueError):
            registry.document(b'{"version":"1","version":"2"}')

if __name__ == "__main__":
    unittest.main()
