#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Package a pull request's Trail pin under a different workflow revision, offline."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = (ROOT / ".github/workflows/release-build.yml").read_text()
TARGET = "x86_64-unknown-linux-gnu"
TAG = "v0.8.0"
PREFIX = f"vapor-{TAG}-{TARGET}"
PAYLOAD = b"fixture helper"
MARK_LICENSE = Path("crates/vapor-home/src/marks/LobeHub-LICENSE.txt")

# Every size budget needs a build, and every build needs limits.
build = WORKFLOW.split("\n  build:\n", 1)[1].split("\n    steps:", 1)[0]
targets = re.findall(r"^ +- target: (\S+)$", build, re.M)
limits = json.loads((ROOT / "budgets.json").read_text())["releaseTargets"]
assert sorted(targets) == sorted(limits), (targets, sorted(limits))

# A manual CI run can reach the reusable build, but must never reach the signer.
release = (ROOT / ".github/workflows/release.yml").read_text()
assert "workflow_dispatch:" not in release and "workflow_call:" not in release
assert "environment:" not in WORKFLOW and not re.search(r"(?m)^\s*[\w-]+: write\s*$", WORKFLOW)

# A pushed tag must not reach everybody: Vapor updates itself to the highest release that is
# neither a draft nor a prerelease. A draft first, because a published release takes no files here.
create = release.split("      - name: Create GitHub Release\n", 1)[1].split("\n      - name:", 1)[0]
assert "\n          draft: true\n" in create and "\n          prerelease: true\n" in create
commands = [line.strip() for line in release.splitlines() if re.match(r"(?!\s*#).*(?<![\w-])gh\s", line)]
assert commands == ['run: gh release edit "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" --draft=false --prerelease']
assert "make_latest" not in release

# The certificate stays away from the build, which runs the code of every dependency. The archive
# gets its signature before the manifest names its digest, and its tests before anybody gets it.
jobs = dict(re.findall(r"(?ms)^  ([\w-]+):[^\n]*\n(.*?)(?=^  \S|\Z)", release.split("\njobs:\n", 1)[1]))
assert {name: re.findall(r"(?m)^    needs: (.+)$", body) for name, body in jobs.items()} == {
    "build": [], "codesign": ["build"], "signed": ["codesign"], "manifest": ["codesign"],
    "sign": ["manifest"], "publish": ["[sign, signed]"],
}
assert [name for name, body in jobs.items() if "secrets.APPLE_" in body] == ["codesign"]
assert [name for name, body in jobs.items() if "\n    environment:" in body] == ["codesign", "sign"]
# With another condition, a release could go on after a failed check.
assert re.findall(r"(?m)^    if:(.*)$", release) == [
    " github.event_name == 'push' && github.repository == 'vaportown/vapor' && github.event.deleted == false"]
assert "continue-on-error" not in release
assert "\n      signed: ${{ steps.sign.outputs.signed }}\n" in jobs["codesign"]
for command in ("-I scripts/sign-mac-archive.py --verify ", "-B scripts/test-release-archive.py --recovery "):
    assert f"\n        if: needs.codesign.outputs.signed == 'true'\n        run: python3 {command}" in jobs["signed"]


def check_certificate():
    """Without a certificate, a release goes on and warns. With half of one, it stops."""
    step = jobs["codesign"].split("\n        id: sign\n", 1)[1].split("\n      - name:", 1)[0]
    command = textwrap.dedent(step.split("        run: |\n", 1)[1])
    names = ("APPLE_DEVELOPER_ID_P12_BASE64", "APPLE_DEVELOPER_ID_P12_PASSWORD")
    for given in (), names[:1], names[1:]:
        with tempfile.TemporaryDirectory(prefix="certificate-") as tmp:
            output = Path(tmp, "output")
            output.touch()
            env = {name: "value" if name in given else "" for name in names}
            env |= {"PATH": os.environ["PATH"], "GITHUB_REF_NAME": TAG, "GITHUB_OUTPUT": str(output)}
            result = subprocess.run(["bash", "-eo", "pipefail", "-c", command], env=env, cwd=ROOT,
                                    capture_output=True, text=True)
            assert (result.returncode == 0) == (not given), (given, result)
            assert output.read_text() == ("" if given else "signed=false\n"), given
            assert ("::warning title=No Developer ID signature::" in result.stdout) == (not given), result


def check_field_downloads():
    step = release.split("      - name: Compute SHA256SUMS\n", 1)[1].split("\n      - name:", 1)[0]
    generate = textwrap.dedent(step.split("        run: |\n", 1)[1])
    with tempfile.TemporaryDirectory(prefix="field-pair-") as tmp:
        root = Path(tmp)
        runtime = root / (PREFIX + ".tar.gz")
        field = root / f"vapor-field-{TAG}-{TARGET}.tar.gz"
        runtime.write_bytes(b"runtime")
        # Use a local checksum utility on both BSD and GNU systems.
        shell = 'sha256sum() { shasum -a 256 "$@"; }\n' if not shutil.which("sha256sum") else ""
        def compute():
            return subprocess.run(["bash", "-eo", "pipefail", "-c", shell + generate],
                                  env={"GITHUB_REF_NAME": TAG, "PATH": os.environ["PATH"]}, cwd=root).returncode
        assert compute() != 0 and not (root / "SHA256SUMS").exists()
        field.write_bytes(b"")
        assert compute() != 0 and not (root / "SHA256SUMS").exists()
        field.write_bytes(b"standalone")
        assert compute() == 0
        assert set((root / "SHA256SUMS").read_text().splitlines()) == {
            f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f.name}" for f in (runtime, field)
        }


check_certificate()
check_field_downloads()


def named_step(name):
    return WORKFLOW.split(f"      - name: {name}\n", 1)[1].split("\n      - name:", 1)[0]


def command(name):
    step = named_step(name)
    return textwrap.dedent(step.split("        run: |\n", 1)[1])


def check_registry_paths():
    name = "Shorten crates.io source paths in release binaries"
    assert WORKFLOW.index(name) < WORKFLOW.index("Build the release programs")
    with tempfile.TemporaryDirectory(prefix="cargo home ") as tmp:
        root = Path(tmp)
        output = root / "env"
        # Mimic a fresh runner. The registry directory appears only after the fetch.
        fetch = """
        cargo() {
          [[ "$*" == "fetch --locked --target $TARGET" ]] || exit 1
          mkdir -p "$CARGO_HOME/registry/src/index.crates.io-test"
        }
        """
        env = dict(PATH=os.environ["PATH"], TARGET=TARGET, CARGO_HOME=root, GITHUB_ENV=output,
                   RUSTFLAGS="-C opt-level=z")
        subprocess.run(["bash", "-eo", "pipefail", "-c", fetch + command(name)], env=env, check=True)
        prefix = root / "registry/src/index.crates.io-test"
        assert output.read_text() == f"CARGO_ENCODED_RUSTFLAGS=-C\x1fopt-level=z\x1f--remap-path-prefix={prefix}=/cargo\n"


check_registry_paths()


def check_arm_candidate():
    # A fork must not publish a candidate. Keep the existing verified
    # package for one day without adding an artifact to release runs.
    name = "Keep the Linux ARM64 pull request archive"
    assert WORKFLOW.count(f"      - name: {name}\n") == 1
    step = named_step(name)
    assert WORKFLOW.index("Smoke-test the packaged native binaries") < WORKFLOW.index(name)
    guard, = re.findall(r"^        if: (.+)$", step, re.M)
    assert set(guard.split(" && ")) == {
        "github.event_name == 'pull_request'",
        "github.repository == 'vaportown/vapor'",
        "github.event.pull_request.head.repo.full_name == github.repository",
        "matrix.target == 'aarch64-unknown-linux-musl'",
    }
    assert re.search(r"^        uses: actions/upload-artifact@[0-9a-f]{40}\b", step, re.M)
    assert dict(re.findall(r"^          ([a-z-]+): (.+)$", step, re.M)) == {
        "name": "candidate-aarch64-unknown-linux-musl",
        "path": "dist/vapor-${{ steps.tag.outputs.value }}-aarch64-unknown-linux-musl.tar.gz",
        "if-no-files-found": "error",
        "retention-days": "1",
    }


check_arm_candidate()


def check_revision(root, env, receipt):
    # Only a tag push can select a release. A branch name is never a version.
    build_env = root / "build.env"
    outputs = root / "outputs"
    for event, ref, allowed in [
        ("pull_request", "refs/pull/1/merge", True),
        ("workflow_dispatch", "refs/heads/v9.9.9", True),
        ("push", f"refs/tags/{TAG}", True),
        ("push", "refs/tags/v9.9.9", False),
        ("push", f"refs/heads/{TAG}", False),
    ]:
        outputs.write_text("")
        build_env.write_text("")
        settings = dict(env, GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_SHA="0" * 40,
                        GITHUB_OUTPUT=outputs, GITHUB_ENV=build_env)
        result = subprocess.run(["bash", "-eo", "pipefail", "-c", command("Resolve source version")],
                                cwd=root, env=settings, capture_output=True, timeout=15)
        assert (result.returncode == 0) == allowed, (event, ref, result.stderr)
        expected = [f"value={TAG}"] if allowed else []
        if event == "pull_request":
            expected.append("measure_official=true")
        assert outputs.read_text().splitlines() == expected
        assert build_env.read_text().splitlines() == ([f"VAPOR_BUILD_COMMIT={receipt}"] if allowed else [])
    assert not re.search(r"(?m)^\s*VAPOR_BUILD_COMMIT:", WORKFLOW), "step overrides checkout revision"


def windows_reader():
    with tempfile.TemporaryDirectory(prefix="Vapor terminal ") as root:
        folder = Path(root)
        stage = folder / "stage-trail.sh"
        shutil.copy(ROOT / "scripts/stage-trail.sh", stage)
        version, = re.findall(r"(?m)^version=([0-9.]+)$", stage.read_text())
        target = "x86_64-pc-windows-msvc"
        asset = f"trail-{target}.exe"
        installed = folder / f"vapor-trail-{version}.exe"
        installed.write_bytes(b"previous verified file")
        manifest = folder / "trail-release.sha256"
        digest = hashlib.sha256(PAYLOAD).hexdigest()
        curl = folder / "curl"
        curl.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > request\nprintf %s "fixture helper" > "${!#}"\n')
        curl.chmod(0o755)
        env = dict(PATH=f"{folder}:{os.defpath}", HOME=root)
        for pins, success in [("", False), ("0" * 64, False), (digest, True)]:
            manifest.write_text(f"{pins}  {asset}\n" if pins else "")
            result = subprocess.run(["sh", stage, folder, target], env=env, cwd=root,
                                    capture_output=True, timeout=12)
            assert (result.returncode == 0) == success, result.stderr
            assert installed.read_bytes() == (PAYLOAD if success else b"previous verified file")
            assert not list(folder.glob(".trail-stage.*"))
            assert not installed.with_suffix("").exists()
            if not pins:
                assert not (folder / "request").exists()
        args = (folder / "request").read_text().splitlines()
        assert f"https://github.com/vaportown/vapor-trail/releases/download/v{version}/{asset}" in args


windows_reader()


def exercise(version, change="", digest=None):
    with tempfile.TemporaryDirectory(prefix="vapor-package-") as directory:
        root = Path(directory)
        scripts = root / "scripts"
        scripts.mkdir()
        shutil.copy(ROOT / "scripts/stage-runtime.sh", scripts)
        stage = (ROOT / "scripts/stage-trail.sh").read_text()
        stage, count = re.subn(r"(?m)^version=[0-9.]+$", f"version={version}", stage)
        assert count == 1
        (scripts / "stage-trail.sh").write_text(stage + "\n" + change + "\n")
        pinned = digest or hashlib.sha256(PAYLOAD).hexdigest()
        (scripts / "trail-release.sha256").write_text(f"{pinned}  trail-{TARGET}\n")
        # Only the download is a stand-in. Run both staging scripts and the workflow's tar command.
        curl = scripts / "curl"
        curl.write_text('#!/bin/bash\nprintf %s "fixture helper" > "${!#}"\n')
        curl.chmod(0o755)
        # A versioned interpreter may have no python3 beside it. Keep the
        # workflow on this interpreter when it imports tomllib.
        (scripts / "python3").symlink_to(sys.executable)
        build = root / "target" / TARGET / "release"
        build.mkdir(parents=True)
        for binary in ("vapor-runtime", "vapor-plugin-host"):
            (build / binary).write_bytes(binary.encode())
        shutil.copy(ROOT / "LICENSE", root)
        (root / MARK_LICENSE).parent.mkdir(parents=True)
        shutil.copy(ROOT / MARK_LICENSE, root / MARK_LICENSE)
        (root / "README.md").write_text("README.md")
        env = dict(PATH=f"{scripts}:{Path(sys.executable).parent}:{os.defpath}", HOME=directory, GIT_CONFIG_NOSYSTEM="1", TAG=TAG, TARGET=TARGET)
        subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
        for release in ("0.7.0", TAG[1:]):
            (root / "Cargo.toml").write_text(f'[workspace.package]\nversion = "{release}"\n')
            subprocess.run(["git", "add", "Cargo.toml"], cwd=root, env=env, check=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                            "commit", "-qm", "fixture"], cwd=root, env=env, check=True)
        result = subprocess.run(["bash", "-eo", "pipefail", "-c", command("Package release archive")], cwd=root, env=env,
                                capture_output=True, text=True, timeout=15)
        archive = root / "dist" / (PREFIX + ".tar.gz")
        if change or digest:
            assert result.returncode and not archive.exists(), (change, digest)
            return
        assert result.returncode == 0, result.stderr
        with tarfile.open(archive) as package:
            helper = f"vapor-trail-{version}"
            expected = ["vapor", "vapord", "vapor-plugin-host", helper, "LICENSE", MARK_LICENSE.name, "README.md", "SOURCE_COMMIT"]
            assert package.getnames() == [f"{PREFIX}/{name}" for name in expected]
            notice = package.extractfile(f"{PREFIX}/LICENSE").read()
            assert notice == (ROOT / "LICENSE").read_bytes()
            assert notice.startswith(b"MIT License\n")
            assert package.extractfile(f"{PREFIX}/{MARK_LICENSE.name}").read() == (ROOT / MARK_LICENSE).read_bytes()
            daemon = package.getmember(f"{PREFIX}/vapord")
            assert daemon.islnk() and daemon.linkname == f"{PREFIX}/vapor"
            assert package.extractfile(f"{PREFIX}/{helper}").read() == PAYLOAD
            receipt = package.extractfile(f"{PREFIX}/SOURCE_COMMIT").read().decode().strip()
            check_revision(root, env, receipt)


exercise("0.6.4")
exercise("9.8.7")
exercise("9.8.7", digest="0" * 64)
exercise("9.8.7", 'mv "$dest/$name" "$dest/unrelated"')
exercise("9.8.7", 'cp "$dest/$name" "$dest/vapor-trail-1.0.0"')
exercise("9.8.7", 'mv "$dest/$name" "$dest/vapor-trail-unversioned"')
exercise("9.8.7", 'mv "$dest/$name" "$dest/other"; ln -s other "$dest/$name"')
exercise("9.8.7", 'chmod -x "$dest/$name"')
