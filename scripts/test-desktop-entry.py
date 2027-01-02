# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Exercise the Linux Applications entry with a private data directory."""

import os
from pathlib import Path
import runpy
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
from xml.etree import ElementTree


ROOT = Path(__file__).resolve().parents[1]
host = runpy.run_path(str(ROOT / "crates/vapor/src/command/desktop_entry.py"))
install = host["install"]
APP_ID = host["APP_ID"]
binary = None


class DesktopEntry(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.data = self.home / "My Data"
        self.store = self.home / ".local/share/vapor"
        self.link = self.data / "applications" / f"{APP_ID}.desktop"
        self.icon = self.data / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
        self.program = self.home / "Vapor for Linux 👩🏽‍💻" / "vapor"
        self.program.parent.mkdir()
        self.program.touch(mode=0o700)

    def add(self):
        return install(self.program, self.store, self.data)

    def test_only_the_two_files_and_no_changes_on_repeat(self):
        self.assertEqual(self.add(), self.link)
        self.assertEqual({p for p in self.data.rglob("*") if p.is_file()}, {self.link, self.icon})
        self.assertTrue(ElementTree.parse(self.icon).getroot().tag.endswith("}svg"))
        self.assertIn(f'Exec="{self.program}" desktop\n', self.link.read_text())
        self.assertIn(f'StartupWMClass={APP_ID}\n', self.link.read_text())
        original = [f.stat().st_ino for f in (self.icon, self.link)]
        self.add()
        self.assertEqual(original, [f.stat().st_ino for f in (self.icon, self.link)])

    def test_repair_an_interruption_before_the_entry_appears(self):
        publish = os.link

        def stop(source, dest):
            if dest == self.link:
                raise InterruptedError()
            publish(source, dest)

        with patch("os.link", stop), self.assertRaises(InterruptedError):
            self.add()
        self.assertTrue(self.icon.is_file())
        self.assertEqual(list(self.link.parent.iterdir()), [])
        self.add()
        self.assertTrue(self.link.is_file())

    def test_neither_an_existing_entry_nor_a_link_is_overwritten(self):
        self.link.parent.mkdir(parents=True)
        self.link.write_text("Personal shortcut")
        with self.assertRaises(ValueError):
            self.add()
        self.assertEqual(self.link.read_text(), "Personal shortcut")
        self.assertFalse(self.icon.exists())
        self.link.unlink()
        self.icon.parent.mkdir(parents=True)
        self.icon.symlink_to(self.home / "unknown")
        with self.assertRaises(ValueError):
            self.add()
        self.assertTrue(self.icon.is_symlink())
        self.assertFalse(self.icon.exists())
        self.assertFalse(self.link.exists())

    def test_a_simultaneous_install_cannot_replace_another_entry(self):
        publish = os.link

        def another(source, dest):
            if dest == self.link:
                self.link.write_text("Other")
            publish(source, dest)

        with patch("os.link", another), self.assertRaises(ValueError):
            self.add()
        self.assertEqual(self.link.read_text(), "Other")

    def test_invalid_paths_leave_both_files_untouched(self):
        with self.assertRaises(ValueError):
            install(self.program, self.store, Path("relative"))
        for name in ("vapor%f", "a=b", "line\nbreak"):
            with self.assertRaises(ValueError):
                install(self.program.with_name(name), self.store, self.data)
        self.assertFalse(self.data.exists())

    def test_the_launcher_tracks_the_active_version(self):
        current = self.store / "current"
        first = self.store / "versions/one/vapor"
        first.parent.mkdir(parents=True)
        first.touch()
        current.symlink_to(first.parent)
        install(first, self.store, self.data)
        self.assertIn(f'Exec="{current}/vapor" desktop\n', self.link.read_text())
        second = self.store / "versions/two/vapor"
        second.parent.mkdir()
        second.touch()
        current.unlink()
        current.symlink_to(second.parent)
        install(second, self.store, self.data)
        with self.assertRaises(ValueError):
            install(first, self.store, self.data)

    def test_open_the_installed_entry_in_a_private_linux_profile(self):
        if not binary:
            self.skipTest("Pass the built vapor executable to exercise GTK and the CLI")
        # The real command installs into this private home. It must refuse a
        # session and leave no icon or menu entry until a person requests it.
        env = dict(HOME=str(self.home), XDG_DATA_HOME=str(self.data), PATH="/usr/bin:/bin", DO_NOT_TRACK="1")
        # [screen.restart] Launch the actual resource. With no display it
        # must reach the window's own diagnostic, even above 128 KiB.
        start = subprocess.run([binary, "desktop"], env=env, capture_output=True, timeout=10)
        self.assertNotEqual(start.returncode, 0)
        self.assertIn(b"No graphical display. Run vapor --here", start.stderr)
        self.assertNotIn(b"Traceback", start.stderr)
        self.assertFalse(self.link.exists() or self.icon.exists())

        args = [binary, "desktop", "--install-launcher"]
        refused = subprocess.run(args, env=dict(env, VAPOR_TASK_ID="sample"), capture_output=True, timeout=10)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn(b"own terminal", refused.stderr)
        self.assertFalse(self.link.exists() or self.icon.exists())
        subprocess.run(args, env=env, check=True, timeout=10)
        self.assertIn(f'Exec="{binary}" desktop\n', self.link.read_text())
        self.link.unlink()

        # Activate a fake program through GIO, not a live desktop or daemon.
        self.program = self.program.with_name('A "sample" $HOME ' + chr(96) + 'folder' + chr(96) + ' 茶')
        self.program.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$HOME/arguments"\n')
        self.program.chmod(stat.S_IRWXU)
        self.add()
        with patch.dict(os.environ, env):
            import gi

            gi.require_version("Gtk", "4.0")
            from gi.repository import Gio, Gtk

            desktop = runpy.run_path(str(ROOT / "crates/vapor/src/command/desktop.py"), run_name="desktop")
            app = desktop["Desktop"]([str(self.program)])
            self.assertEqual(app.get_application_id(), APP_ID)
            info = Gio.DesktopAppInfo.new(APP_ID + ".desktop")
            self.assertEqual(Path(info.get_filename()), self.link)
            self.assertEqual(info.get_name(), "Vapor")
            self.assertEqual(info.get_startup_wm_class(), APP_ID)
            self.assertIn(APP_ID, info.get_icon().get_names())
            theme = Gtk.IconTheme.new()
            theme.add_search_path(str(self.data / "icons"))
            theme.set_theme_name("hicolor")
            self.assertTrue(theme.has_icon(APP_ID))
            self.assertTrue(info.launch([], None))
            result = self.home / "arguments"
            for _ in range(100):
                if result.exists() and result.stat().st_size:
                    break
                time.sleep(0.02)
            self.assertEqual(result.read_text(), "desktop\n")


if __name__ == "__main__":
    if len(sys.argv) == 2:
        binary = Path(sys.argv.pop()).resolve(strict=True)
    unittest.main()
