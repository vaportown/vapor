#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Use the signed helpers from the desktop release built at this CLI tag's commit."""
import importlib.util
import io
import os
from pathlib import Path
import plistlib
import re
import stat
import subprocess
import sys
import tarfile
import xml.etree.ElementTree as xml
import zipfile

spec = importlib.util.spec_from_file_location("signing", Path(__file__).with_name("sign-mac-archive.py"))
signing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(signing)

MAC = Path(__file__).resolve().parents[1] / "macos"
KEY = (MAC / "desktop-public-key.txt").read_text().strip()
SPARKLE = "{http://www.andymatuschak.org/xml-namespaces/sparkle}"
BUNDLE = "town.vapor.app"
RELEASES = "https://github.com/vaportown/vapor/releases/download"
VERSION = r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
LIMIT = 96 << 20


def require(condition, message):
    if not condition:
        raise ValueError(message)


def pin(tag, path):
    require(re.fullmatch(VERSION, tag), "Expected a CLI release tag")
    if not path.exists():
        return None
    match = re.fullmatch(rf"desktop-({VERSION})-([1-9][0-9]*)\n?", path.read_text())
    require(match, "Expected one desktop release tag")
    return match[2] if match[1] == tag else None


def get(address, limit):
    data = subprocess.check_output(["curl", "-qfsSL", "--max-time", "90", "--max-filesize", str(limit),
                                    "--proto", "=https", "--proto-redir", "=https", "--retry", "2", address],
                                   timeout=300)
    require(0 < len(data) <= limit, "Unexpected download size")
    return data


def verify(data, signature):
    # Use the same Ed25519 verifier as the desktop release job. Only public data reaches Node.
    check = """
      const { createPublicKey, verify } = require("node:crypto");
      const x = Buffer.from(process.argv[1], "base64").toString("base64url");
      const key = createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x }, format: "jwk" });
      const data = require("node:fs").readFileSync(0);
      if (!verify(null, data, key, Buffer.from(process.argv[2], "base64"))) process.exit(1);
    """
    require(re.fullmatch("[A-Za-z0-9+/]{86}==", signature), "Expected a Sparkle signature")
    subprocess.run(["node", "-e", check, KEY, signature], input=data, check=True, timeout=30)


def download(version, build):
    base = f"{RELEASES}/desktop-v{version}-{build}"
    url = f"{base}/Vapor-{version}-macos.zip"
    feed = get(f"{base}/appcast.xml", 1 << 20)
    trailer = re.search(rb"<!-- sparkle-signatures:\s*edSignature: (\S+)\s*length: ([0-9]+)\s*-->\s*\Z", feed)
    require(trailer and int(trailer[2]) == trailer.start(), "Invalid Sparkle feed length")
    body = feed[:trailer.start()]
    verify(body, trailer[1].decode("ascii"))
    channel, = xml.fromstring(body).findall("channel")
    item, = channel.findall("item")
    require(channel.findtext(SPARKLE + "bundleIdentifier") == BUNDLE
            and item.findtext(SPARKLE + "shortVersionString") == version
            and item.findtext(SPARKLE + "version") == build, "Unexpected desktop release")
    enclosure, = item.findall("enclosure")
    size = int(enclosure.attrib["length"])
    require(enclosure.get("url") == url and 0 < size <= LIMIT, "Unexpected update enclosure")
    data = get(url, size)
    require(len(data) == size, "Incomplete desktop update")
    verify(data, enclosure.attrib[SPARKLE + "edSignature"])
    return data


def read(app, name, limit, program=False):
    entries = [i for i in app.infolist() if i.filename == "Vapor.app/Contents/" + name]
    require(len(entries) == 1, f"Expected one {name} in the desktop archive")
    item = entries[0]
    mode = item.external_attr >> 16
    require(stat.S_ISREG(mode) and bool(mode & 0o111) == program and 0 < item.file_size <= limit,
            f"Unexpected desktop file {name}")
    return app.read(item)


def import_runtime(archive, tag, build, commit):
    require(re.fullmatch("[0-9a-f]{40}", commit), "Expected a full commit ID")
    folder = f"vapor-{tag}-aarch64-apple-darwin"
    require(archive.name == folder + ".tar.gz", "Unexpected CLI archive")
    stamp = (commit + "\n").encode()
    with tarfile.open(archive) as cli:
        source, = [i for i in cli if i.name == folder + "/SOURCE_COMMIT"]
        require(source.isfile() and source.size == len(stamp) and cli.extractfile(source).read() == stamp,
                "The CLI came from a different commit")
    version = tag[1:]
    with zipfile.ZipFile(io.BytesIO(download(version, build))) as app:
        require(read(app, "Resources/VaporSource.txt", 41) == stamp, "The desktop came from a different commit")
        info = plistlib.loads(read(app, "Info.plist", 1 << 20))
        require(info["CFBundleIdentifier"] == BUNDLE and info["CFBundleVersion"] == build
                and info["CFBundleShortVersionString"] == version and info["SUPublicEDKey"] == KEY,
                "The app does not match its release")

        def signed_copy(path, identifier):
            path.write_bytes(read(app, "Helpers/" + path.name, 48 << 20, program=True))
            signing.verify(path, identifier)

        programs = signing.each_program(archive, signed_copy)
    # Keep the standalone daemon hard link, Trail, licenses and source record.
    signing.replace(archive, programs)


def main():
    tag = os.environ["GITHUB_REF_NAME"]
    build = pin(tag, MAC / "desktop-release.txt")
    if build:
        import_runtime(Path(sys.argv[1]), tag, build, os.environ["GITHUB_SHA"])
    else:
        print("::warning::No signed Mac package for this tag. This prerelease cannot be promoted.")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print("imported=" + ("true" if build else "false"), file=output)


if __name__ == "__main__":
    main()
