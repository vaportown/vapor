#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise the cold install and cache checks without a network connection."""

import hashlib
import io
import tempfile
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

import tla2tools


class InstallTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.jar = Path(directory.name) / "cache" / "tla2tools.jar"
        self.approved = b"approved model checker"
        data = io.BytesIO()
        with ZipFile(data, "w") as archive:
            archive.writestr("extension/tools/tla2tools.jar", self.approved)
            archive.writestr("extension/other.txt", b"unused")
        self.package = data.getvalue()
        patches = ExitStack()
        self.addCleanup(patches.close)
        for name, value in (
            ("VSIX_SHA256", hashlib.sha256(self.package).hexdigest()),
            ("JAR_SHA256", hashlib.sha256(self.approved).hexdigest()),
        ):
            patches.enter_context(patch.object(tla2tools, name, value))
        self.download = patches.enter_context(patch.object(tla2tools, "urlopen"))
        self.download.return_value = io.BytesIO(self.package)

    def test_cold_then_cached(self):
        tla2tools.install(self.jar)
        self.assertEqual(self.jar.read_bytes(), self.approved)
        self.assertEqual(list(self.jar.parent.iterdir()), [self.jar])
        tla2tools.install(self.jar)
        self.download.assert_called_once()

    def test_damaged_cache_fails_without_fetching(self):
        self.jar.parent.mkdir()
        self.jar.write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "tla2tools.jar SHA-256"):
            tla2tools.install(self.jar)
        self.download.assert_not_called()

    def test_changed_archive_rejected_before_extraction(self):
        self.download.return_value = io.BytesIO(b"not even a zip")
        with self.assertRaisesRegex(ValueError, "VSIX SHA-256"):
            tla2tools.install(self.jar)
        self.assertFalse(self.jar.exists())

    def test_wrong_member_rejected_before_install(self):
        with patch.object(tla2tools, "JAR_SHA256", "0" * 64):
            with self.assertRaisesRegex(ValueError, "tla2tools.jar SHA-256"):
                tla2tools.install(self.jar)
        self.assertFalse(self.jar.exists())


if __name__ == "__main__":
    unittest.main()
