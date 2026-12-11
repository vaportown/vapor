#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Install the approved TLC jar from the TLA+ project's dated Open VSX package."""

import argparse
import hashlib
import io
import sys
import tempfile
from pathlib import Path
from urllib.request import urlopen
from zipfile import ZipFile

VERSION = "2026.12.60542"
URL = f"https://open-vsx.org/api/tlaplus/vscode-ide/{VERSION}/file/tlaplus.vscode-ide-{VERSION}.vsix"
VSIX_SHA256 = "4db62f329e797d2ac266e0af573187cc1f1025bf440bc373c6597d66b7c4d3a4"
JAR_SHA256 = "28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b"


def verify(data, digest, label):
    actual = hashlib.sha256(data).hexdigest()
    if actual != digest:
        raise ValueError(f"{label} SHA-256 mismatch: expected {digest}, got {actual}")


def verify_jar(path):
    with path.open("rb") as stream:
        verify(stream.read(4_515_616 + 1), JAR_SHA256, "tla2tools.jar")


def install(path):
    if path.exists():
        verify_jar(path)
        return
    with urlopen(URL, timeout=60) as response:
        package = response.read(18_585_045 + 1)
    verify(package, VSIX_SHA256, "VSIX")
    with ZipFile(io.BytesIO(package)) as archive:
        jar = archive.read("extension/tools/tla2tools.jar")
    verify(jar, JAR_SHA256, "tla2tools.jar")
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as stage:
        temporary = Path(stage) / "tla2tools.jar"
        temporary.write_bytes(jar)
        temporary.replace(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--sha256", action="store_true", help="print the approved jar digest")
    mode.add_argument("--verify", type=Path, metavar="JAR", help="verify an existing jar")
    mode.add_argument("--install", type=Path, metavar="JAR", help="install to a specific cache path")
    args = parser.parse_args()
    try:
        if args.sha256:
            print(JAR_SHA256)
        else:
            path = args.verify or args.install or Path.home() / ".local/share/tla2tools.jar"
            if args.verify:
                verify_jar(path)
            else:
                install(path)
            print(path.resolve())
    except (OSError, ValueError) as error:
        sys.exit(str(error))
