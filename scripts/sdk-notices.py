#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Collect source notices for the locked normal dependency graph of the Apple SDK."""
import argparse
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import re
import subprocess
from urllib.parse import urlparse

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM = ROOT / "licenses/sdk"
TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-apple-ios",
           "aarch64-apple-ios-sim", "x86_64-apple-ios")
LICENSE_NAME = re.compile(r"^(license|licence|copying|notice|copyright)([._-].+)?$", re.I)


def paired_packages(target, index):
    # Workspace metadata also activates WebRTC backends from other members.
    # Ask Cargo which normal dependencies the individual Apple SDK selects.
    rows = subprocess.check_output(
        ["cargo", "tree", "--locked", "-p", "vapor-app-core", "--target", target,
         "--features", "native-session,paired-watch", "--edges", "normal", "--prefix", "none",
         "--format", "{p}"], cwd=ROOT, text=True, timeout=60)
    by_version = defaultdict(list)
    for key, package in index.items():
        by_version[package["name"], "v" + package["version"]].append(key)
    selected = set()
    for line in rows.splitlines():
        name, version, *_ = line.split()
        matches = by_version[name, version]
        if len(matches) != 1:
            raise ValueError(f"Expected one locked SDK dependency for {name} {version}")
        selected.add(matches[0])
    if not {"vapor-app-core", "vapor-view"} <= {index[key]["name"] for key in selected}:
        raise ValueError(f"Missing paired Watch dependencies for {target}")
    return selected


def dependencies(paired=False):
    packages = {}
    for target in TARGETS:
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--features", "vapor-app-core/native-session", "--filter-platform", target], cwd=ROOT))
        index = {p["id"]: p for p in metadata["packages"]}
        if paired:
            # Retain every public notice, including the existing metadata traversal below.
            for key in paired_packages(target, index):
                packages[key] = index[key]
        graph = {n["id"]: n for n in metadata["resolve"]["nodes"]}
        pending = [next(key for key, p in index.items() if p["name"] == "vapor-app-core")]
        seen = set()
        while pending:
            key = pending.pop()
            if key in seen:
                continue
            seen.add(key)
            packages[key] = index[key]
            pending.extend(d["pkg"] for d in graph[key]["deps"]
                           if any(k["kind"] is None for k in d["dep_kinds"]))
    return sorted(packages.values(), key=lambda p: (p["name"], p["version"]))


def paired_licenses(repo, revision, files):
    root = UPSTREAM / "paired-watch" / repo.replace("/", "--")
    result = []
    for name, digest in files.items():
        path = root / name
        if (not name or Path(name).is_absolute() or ".." in Path(name).parts
                or not path.is_file() or path.resolve() != path
                or hashlib.sha256(path.read_bytes()).hexdigest() != digest):
            raise ValueError(f"Invalid private SDK notice {repo}@{revision}/{name}")
        result.append((f"https://github.com/{repo}/blob/{revision}/{name}", path))
    if not result:
        raise ValueError(f"Missing private SDK notice for {repo}@{revision}")
    return result


def license_files(package, sources, paired=None):
    if package["source"] is None:
        return [("LICENSE", ROOT / "LICENSE")]
    root = Path(package["manifest_path"]).parent
    files = {p for p in root.rglob("*") if LICENSE_NAME.fullmatch(p.name) and p.is_file() and not p.is_symlink()}
    if package["license_file"]:
        files.add(root / package["license_file"])
    items = [(str(p.relative_to(root)), p) for p in sorted(files)]
    if any(p.parent == root for p in files):
        return items
    # Some crates only ship the license in the enclosing source repository. Keep its
    # exact release revision in-tree so packaging does not depend on a mutable web URL.
    origin = urlparse(package["repository"])
    repo = "/".join(origin.path.strip("/").split("/")[:2]).removesuffix(".git")
    pinned = sources.get(repo)
    revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
    # Two crates from the same repository can pin different commits.
    if paired and origin.scheme == "https" and origin.netloc == "github.com":
        private_files = paired.get(f"{repo}@{revision}")
        if private_files is not None:
            return items + paired_licenses(repo, revision, private_files)
    if not pinned or pinned["revision"] != revision:
        raise ValueError(f"Missing license for {package['name']} at {revision}")
    return items + [(f"{repo}@{revision}/{name}", UPSTREAM / repo.replace("/", "--") / name)
                    for name in pinned["licenses"]]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("output", type=Path)
    parser.add_argument("--private-paired-watch", action="store_true",
                        help="Include notices for the private native-session,paired-watch build.")
    args = parser.parse_args(argv)
    sources = json.loads((UPSTREAM / "sources.json").read_text())
    paired = None
    if args.private_paired_watch:
        paired = json.loads((UPSTREAM / "paired-watch.json").read_text())
    texts = {}
    entries = []
    for package in dependencies(args.private_paired_watch):
        component = f"{package['name']} {package['version']}"
        docs = defaultdict(list)
        for name, path in license_files(package, sources, paired):
            content = path.read_text(encoding="utf-8").strip()
            digest = hashlib.sha256(content.encode()).hexdigest()
            docs[digest].append(name)
            texts[digest] = content
        entries.append(f"{component} — {package['license']}\n" +
                       "\n".join(f"  {', '.join(names)} [{key}]" for key, names in docs.items()))
    result = ["VaporAppCore SDK licenses and notices", *entries]
    result.extend(f"[{key}]\n{value}" for key, value in sorted(texts.items()))
    args.output.write_text("\n\n".join(result) + "\n")


if __name__ == "__main__":
    main()
