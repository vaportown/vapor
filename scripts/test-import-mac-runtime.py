# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the desktop fallback without a certificate, the network or an installed app."""
import importlib.util
import io
from pathlib import Path
import plistlib
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import call, patch
import warnings
import zipfile

spec = importlib.util.spec_from_file_location("desktop", Path(__file__).with_name("import-mac-runtime.py"))
d = importlib.util.module_from_spec(spec)
spec.loader.exec_module(d)

TAG, BUILD, COMMIT = "v0.8.29", "3", "a" * 40
STAMP = (COMMIT + "\n").encode()
FOLDER = f"vapor-{TAG}-aarch64-apple-darwin"
URL = f"{d.RELEASES}/desktop-{TAG}-{BUILD}/Vapor-{TAG[1:]}-macos.zip"
INFO = dict(CFBundleIdentifier=d.BUNDLE, CFBundleVersion=BUILD, CFBundleShortVersionString=TAG[1:], SUPublicEDKey=d.KEY)
PROGRAMS = {name: b"signed " + name.encode() for name in ("vapor", "vapor-plugin-host")}


def update(changes=None, link=None, duplicate=None):
    files = {"Info.plist": plistlib.dumps(INFO), "Resources/VaporSource.txt": STAMP,
             **{"Helpers/" + name: data for name, data in PROGRAMS.items()}}
    files.update(changes or {})
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as package, warnings.catch_warnings():
        warnings.filterwarnings("ignore", "Duplicate name", UserWarning)
        for name, contents in files.items():
            if contents is None:
                continue
            item = zipfile.ZipInfo("Vapor.app/Contents/" + name)
            mode = 0o100755 if name.startswith("Helpers/") else 0o100644
            item.external_attr = (0o120755 if name == link else mode) << 16
            package.writestr(item, contents)
            if name == duplicate:
                package.writestr(item.filename, contents)
    return data.getvalue()


def appcast(size, url=URL):
    body = f"""<rss xmlns:sparkle="{d.SPARKLE[1:-1]}"><channel>
    <sparkle:bundleIdentifier>{d.BUNDLE}</sparkle:bundleIdentifier>
    <item><sparkle:shortVersionString>{TAG[1:]}</sparkle:shortVersionString>
    <sparkle:version>{BUILD}</sparkle:version>
    <enclosure url="{url}" length="{size}" sparkle:edSignature="archive"/>
    </item></channel></rss>""".encode()
    return body + f"<!-- sparkle-signatures:\nedSignature: feed\nlength: {len(body)}\n-->\n".encode()


class Import(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.archive = Path(root.name, FOLDER + ".tar.gz")
        self.other = {"LICENSE": b"license", "vapor-trail-1.2.3": b"trail", "SOURCE_COMMIT": STAMP}
        with tarfile.open(self.archive, "w:gz") as package:
            for name, data in {**self.other, **dict.fromkeys(PROGRAMS, b"old")}.items():
                item = tarfile.TarInfo(f"{FOLDER}/{name}")
                item.size, item.mode = len(data), 0o755
                package.addfile(item, io.BytesIO(data))
            link = tarfile.TarInfo(FOLDER + "/vapord")
            link.type, link.linkname = tarfile.LNKTYPE, FOLDER + "/vapor"
            package.addfile(link)
        self.before = self.archive.read_bytes()

    def test_exact_pin_or_no_import(self):
        pin = self.archive.with_name("pin")
        self.assertIsNone(d.pin(TAG, pin))
        pin.write_text(f"desktop-{TAG}-{BUILD}\n")
        self.assertEqual(d.pin(TAG, pin), BUILD)
        self.assertIsNone(d.pin("v0.8.28", pin))
        for text in ("", TAG, "desktop-v0.8.29-0", "desktop-v0.8.29-03", "desktop-v0.8.29-3\nother"):
            pin.write_text(text)
            with self.assertRaises(ValueError):
                d.pin(TAG, pin)

    def test_two_public_signatures_before_using_the_zip(self):
        data = update()
        feed = appcast(len(data))
        with patch.object(d, "get", side_effect=[feed, data]) as fetch, patch.object(d, "verify") as verify:
            self.assertEqual(d.download(TAG[1:], BUILD), data)
            self.assertEqual(fetch.call_args_list, [call(URL.rsplit("/", 1)[0] + "/appcast.xml", 1 << 20),
                                                   call(URL, len(data))])
            self.assertEqual(verify.call_args_list, [call(feed.split(b"<!--")[0], "feed"), call(data, "archive")])
        for fail in (0, 1):
            with patch.object(d, "get", side_effect=[feed, data]) as fetch, \
                    patch.object(d, "verify", side_effect=[None] * fail + [subprocess.CalledProcessError(1, "node")]), \
                    self.assertRaises(subprocess.CalledProcessError):
                d.import_runtime(self.archive, TAG, BUILD, COMMIT)
            self.assertEqual(fetch.call_count, fail + 1)
            self.assertEqual(self.archive.read_bytes(), self.before)

    def test_feed_is_bound_to_this_release(self):
        feed = appcast(5)
        for wrong in (feed + b"x", b" " + feed, appcast(6), appcast(d.LIMIT + 1), appcast(5, "https://example.org"),
                      feed.replace(b"town.vapor.app", b"town.vapor.mac"), feed.replace(b">3<", b">1<"),
                      feed.replace(b">0.8.29<", b">0.8.28<")):
            with patch.object(d, "get", side_effect=[wrong, b"12345"]), patch.object(d, "verify"), \
                    self.assertRaises(ValueError):
                d.download(TAG[1:], BUILD)

    def test_programs_are_verified_separately_and_the_daemon_stays_a_hard_link(self):
        with patch.object(d, "download", return_value=update()), patch.object(d.signing, "verify") as verify:
            d.import_runtime(self.archive, TAG, BUILD, COMMIT)
            self.assertEqual([(x.args[0].name, x.args[1]) for x in verify.call_args_list],
                             [("vapor", "town.vapor.vapor"), ("vapor-plugin-host", "town.vapor.vapor-plugin-host")])
        with tarfile.open(self.archive) as package:
            link = package.getmember(FOLDER + "/vapord")
            self.assertTrue(link.islnk())
            self.assertEqual(link.linkname, FOLDER + "/vapor")
            for name, data in {**self.other, **PROGRAMS}.items():
                self.assertEqual(package.extractfile(FOLDER + "/" + name).read(), data)

    def test_both_source_ids_app_and_helpers_are_required(self):
        with patch.object(d, "download") as fetch, self.assertRaisesRegex(ValueError, "CLI"):
            d.import_runtime(self.archive, TAG, BUILD, "b" * 40)
        fetch.assert_not_called()
        for data in (update({"Resources/VaporSource.txt": None}), update({"Resources/VaporSource.txt": b"b" * 40 + b"\n"}),
                     update({"Helpers/vapor-plugin-host": None}), update(duplicate="Helpers/vapor"),
                     update(link="Resources/VaporSource.txt"), update(link="Helpers/vapor"),
                     *(update({"Info.plist": plistlib.dumps(INFO | {key: "other"})}) for key in INFO)):
            with patch.object(d, "download", return_value=data), patch.object(d.signing, "verify"), \
                    self.assertRaises(ValueError):
                d.import_runtime(self.archive, TAG, BUILD, COMMIT)
            self.assertEqual(self.archive.read_bytes(), self.before)

    def test_rejecting_the_second_signature_preserves_the_original(self):
        with patch.object(d, "download", return_value=update()), \
                patch.object(d.signing, "verify", side_effect=[None, SystemExit(1)]), self.assertRaises(SystemExit):
            d.import_runtime(self.archive, TAG, BUILD, COMMIT)
        self.assertEqual(self.archive.read_bytes(), self.before)


if __name__ == "__main__":
    unittest.main()
