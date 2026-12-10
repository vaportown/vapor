#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Write vapor-release.json, the manifest `vapor update` verifies, for a folder of archives.

Each `vapor-<tag>-<target>.tar.gz` in DIST becomes one artifact with its target, name,
download URL, SHA-256, and size. The release workflow signs the exact bytes written here.
Usage: release-manifest.py TAG REPOSITORY DIST [PUBLISHED_AT]
"""
import datetime
import hashlib
import json
from pathlib import Path
import re
import sys

PROTOCOL = {"min": 1, "max": 1}


def manifest(tag, repository, dist, published_at):
    match = re.fullmatch(r"v(\d+\.\d+\.\d+)(-[0-9A-Za-z.-]+)?", tag)
    if not match:
        raise SystemExit(f"not a release tag: {tag}")
    version = tag[1:]
    pattern = re.compile(rf"vapor-{re.escape(tag)}-([a-z0-9_]+-[a-z0-9_-]+)\.tar\.gz")
    artifacts = []
    for archive in sorted(Path(dist).glob(f"vapor-{tag}-*.tar.gz")):
        found = pattern.fullmatch(archive.name)
        if not found:
            continue
        data = archive.read_bytes()
        artifacts.append({
            "target": found.group(1),
            "name": archive.name,
            "url": f"https://github.com/{repository}/releases/download/{tag}/{archive.name}",
            "sha256": hashlib.sha256(data).hexdigest(),
            "size": len(data),
        })
    if not artifacts:
        raise SystemExit(f"no vapor-{tag}-*.tar.gz archives in {dist}")
    return {
        "schema": 1,
        "product": "vapor",
        "version": version,
        "tag": tag,
        "channel": "beta" if match.group(2) else "stable",
        "publishedAt": published_at,
        "daemonProtocol": PROTOCOL,
        "artifacts": artifacts,
    }


def main(argv):
    if len(argv) not in (4, 5):
        raise SystemExit(__doc__)
    tag, repository, dist = argv[1:4]
    published_at = argv[4] if len(argv) == 5 else datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    body = json.dumps(manifest(tag, repository, dist, published_at), indent=2) + "\n"
    (Path(dist) / "vapor-release.json").write_text(body)
    print(body, end="")


if __name__ == "__main__":
    main(sys.argv)
