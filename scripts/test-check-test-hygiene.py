#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Unit tests for scripts/check-test-hygiene.py."""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

SCRIPT = Path(__file__).resolve().parent / "check-test-hygiene.py"
SPEC = importlib.util.spec_from_file_location("check_test_hygiene", SCRIPT)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


class TestCheckTestHygiene(unittest.TestCase):
    def test_flags_unbounded_listener_accept(self) -> None:
        src = """
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
        });
        """
        errs = MOD.find_unbounded_accepts(src, "crates/example/src/lib.rs")
        self.assertEqual(len(errs), 1)
        self.assertIn("crates/example/src/lib.rs:3", errs[0])

    def test_allows_timeout_wrapped_accept(self) -> None:
        src = """
        let (mut stream, _) =
            tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
        """
        self.assertEqual(MOD.find_unbounded_accepts(src, "crates/example/src/lib.rs"), [])

    def test_allows_while_let_background_server_loop(self) -> None:
        src = """
        while let Ok((mut sock, _)) = listener.accept().await {
            handle(sock).await;
        }
        """
        self.assertEqual(MOD.find_unbounded_accepts(src, "crates/example/src/lib.rs"), [])

    def test_allows_select_branch(self) -> None:
        src = """
        tokio::select! {
            _ = client_call() => {}
            _ = listener.accept() => panic!("unexpected connection"),
        }
        """
        self.assertEqual(MOD.find_unbounded_accepts(src, "crates/example/src/lib.rs"), [])

    def test_comment_mentioning_timeout_does_not_suppress(self) -> None:
        src = """
        // TODO: wrap with timeout(Duration::from_secs(10), ...)
        let (mut stream, _) = listener.accept().await.unwrap();
        """
        errs = MOD.find_unbounded_accepts(src, "crates/example/src/lib.rs")
        self.assertEqual(len(errs), 1)


if __name__ == "__main__":
    unittest.main()
