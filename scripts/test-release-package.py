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
MAC = "aarch64-apple-darwin"
TAG = "v0.8.0"
PREFIX = f"vapor-{TAG}-{TARGET}"
PAYLOAD = b"fixture helper"
BLOOD_LICENSE = Path("blood/Blood-LICENSE.txt")
MARK_LICENSE = Path("crates/vapor-home/src/marks/LobeHub-LICENSE.txt")


def workflow_jobs(text):
    return dict(re.findall(r"(?ms)^  ([\w-]+):[^\n]*\n(.*?)(?=^  \S|\Z)", text.split("\njobs:\n", 1)[1]))


def check_archive_jobs():
    jobs = workflow_jobs(WORKFLOW)

    def fields(job, **expected):
        for key, value in expected.items():
            actual = re.findall(rf"(?m)^    {key.replace('_', '-')}: *(.*)$", jobs[job])
            assert actual == [value], (job, key, actual, value)

    # Each installation waits for exactly the archives it downloads.
    assert {name for name, body in jobs.items() if re.search(r"(?m)^    needs:", body)} == {
        "consumer_mac", "mac_app", "consumer_linux", "install"}
    fields("consumer_mac", needs="build_mac", runs_on="macos-15", strategy="*mac", steps="&consume")
    fields("mac_app", needs="build_mac", runs_on="macos-latest", strategy="*mac", env="*target")
    assert "      - &download_archive\n        uses: actions/download-artifact@" in jobs["consumer_mac"]
    assert re.findall(r"(?m)^      - (.+)$", jobs["mac_app"]) == [
        "*checkout", "*download_archive", 'run: python3 -IB scripts/test-release-archive.py --mac-app "$TARGET"']
    assert not re.search(r"(?m)^\s+(if|continue-on-error):", jobs["mac_app"])
    fields("consumer_linux", needs="build_gnu", runs_on="ubuntu-26.04", strategy="*gnu", steps="*consume")
    fields("install", needs="[build_gnu, build_musl_x86]", runs_on="ubuntu-24.04")
    assert "name: release-${{ matrix.target }}" in jobs["consumer_mac"]
    assert "pattern: release-x86_64-unknown-linux-*" in jobs["install"]

    # Every size budget needs a build under the name read by release-budget.py.
    targets = {
        "gnu": ("x86_64-unknown-linux-gnu", "ubuntu-24.04"),
        "musl_x86": ("x86_64-unknown-linux-musl", "ubuntu-24.04"),
        "musl_arm": ("aarch64-unknown-linux-musl", "ubuntu-24.04-arm"),
        "mac": (MAC, "macos-latest"),
    }
    limits = json.loads((ROOT / "budgets.json").read_text())["releaseTargets"]
    assert sorted(target for target, _ in targets.values()) == sorted(limits)
    assert {name for name in jobs if name.startswith("build_")} == {"build_" + key for key in targets}
    assert "      TARGET: ${{ matrix.target }}\n" in jobs["build_gnu"]
    for key, (target, runner) in targets.items():
        job = "build_" + key
        anchor = "&" if key == "gnu" else "*"
        fields(job, name="Build (${{ matrix.target }})", runs_on=runner, strategy="&" + key,
               env=anchor + "target", steps=anchor + "archive")
        assert re.findall(r"(?m)^        target: (.+)$", jobs[job]) == [f"[{target}]"]

    # [screen.fast] Run the same serial measurements on both musl runners.
    # Pull requests use independent jobs. Tags and manual builds run them inline.
    assert "continue-on-error" not in WORKFLOW
    assert {job for job, body in jobs.items() if re.search(r"(?m)^    if:", body)} == {"static_x86", "static_arm"}
    for arch in ("x86", "arm"):
        key = "musl_" + arch
        job = "static_" + arch
        fields(job, runs_on=targets[key][1], strategy="*" + key, env="*target",
               steps="&measure" if arch == "x86" else "*measure")
        assert "    if: github.event_name == 'pull_request'\n" in jobs[job]
    assert re.findall(r"(?m)^      - (.+)$", jobs["static_x86"]) == [
        "*checkout", "*revision", "*static_tools", "*rust", "*blood", "*remap", "run: *check_static"]
    assert ("        if: github.event_name != 'pull_request' && endsWith(matrix.target, '-musl')\n"
            '        run: &check_static bash scripts/check-static-perf.sh "$TARGET"\n') in jobs["build_gnu"]

    ci = workflow_jobs((ROOT / ".github/workflows/ci.yml").read_text())
    assert "    uses: ./.github/workflows/release-build.yml\n" in ci["release"]
    assert "    if: github.event_name != 'push'\n" in ci["release"]
    assert re.search(r"(?m)^    needs: .*\brelease\b", ci["required"])


check_archive_jobs()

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
jobs = workflow_jobs(release)
assert {name: re.findall(r"(?m)^    needs: (.+)$", body) for name, body in jobs.items()} == {
    "build": [], "codesign": ["build"], "signed": ["codesign"], "manifest": ["signed"],
    "sign": ["manifest"], "publish": ["[sign, signed]"],
}
assert [name for name, body in jobs.items() if "secrets.APPLE_" in body] == ["codesign"]
assert [name for name, body in jobs.items() if "\n    environment:" in body] == ["codesign", "sign"]
# With another condition, a release could go on after a failed check.
assert re.findall(r"(?m)^    if:(.*)$", release) == [
    " github.event_name == 'push' && github.repository == 'vaportown/vapor' && github.event.deleted == false"]
assert "continue-on-error" not in release
assert "\n      signed: ${{ steps.sign.outputs.signed }}\n" in jobs["codesign"]
signed = jobs["signed"]
assert "secrets." not in signed and "import-mac-runtime.py" not in jobs["codesign"]
assert "if: needs.codesign.outputs.signed == 'false'\n        run: python3 -I scripts/import-mac-runtime.py " in signed
verified = "needs.codesign.outputs.signed == 'true' || steps.desktop.outputs.imported == 'true'"
for command in ("-I scripts/sign-mac-archive.py --verify ", "-B scripts/test-release-archive.py --recovery "):
    assert f"\n        if: {verified}\n        run: python3 {command}" in signed
assert "if: steps.desktop.outputs.imported == 'true'\n        uses: actions/upload-artifact@" in signed
assert signed.count("name: release-aarch64-apple-darwin\n") == 2
assert (signed.index("import-mac-runtime.py") < signed.index("sign-mac-archive.py --verify")
        < signed.index("overwrite: true") < signed.index("test-release-archive.py --recovery"))


def check_certificate():
    """Without a certificate, try the signed desktop. With half of one, stop immediately."""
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
            assert ("No local Developer ID." in result.stdout) == (not given), result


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
    step, = (body for body in WORKFLOW.split("\n      - ") if body.startswith(f"name: {name}\n")
             or re.match(rf"&[\w-]+\n        name: {re.escape(name)}\n", body))
    return step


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
        subprocess.run(["bash", "-eo", "pipefail", "-c", fetch + command(name)], env=env, check=True, cwd=ROOT)
        prefix = root / "registry/src/index.crates.io-test"
        expected = f"-C\x1fopt-level=z\x1f--remap-path-prefix={prefix}=/cargo"
        assert output.read_text() == f"CARGO_ENCODED_RUSTFLAGS={expected}\n"
        desktop = (ROOT / "scripts/build-mac-app.sh").read_text()
        source = "source scripts/remap-registry.sh aarch64-apple-darwin"
        assert desktop.index(source) < desktop.index("cargo build --locked --release")
        env.update(TARGET="aarch64-apple-darwin", CARGO_ENCODED_RUSTFLAGS="-C\x1fopt-level=z")
        script = fetch + source + '\nprintf %s "$CARGO_ENCODED_RUSTFLAGS"'
        assert subprocess.check_output(["bash", "-eu", "-c", script], cwd=ROOT, env=env, text=True) == expected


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


def check_mac_app(root, env):
    # [settings.first-run] Only the Mac-specific tools are stand-ins. Use the
    # archive, including its hard link and checkout revision, in a fresh folder.
    scripts = root / "scripts"
    (scripts / "build-mac-app.sh").write_text("""set -eu
test "$VAPOR_MAC_BUILD" = 1
test "$(cat "$VAPOR_MAC_RUNTIME/vapor")" = vapor-runtime
test "$VAPOR_MAC_RUNTIME/vapor" -ef "$VAPOR_MAC_RUNTIME/vapord"
echo "$1" > built
mkdir -p "$1/Contents/MacOS"
cat > "$1/Contents/MacOS/Vapor" <<'SH'
#!/bin/sh
test "$1" = --self-test && test -f installed && touch tested
SH
chmod +x "$1/Contents/MacOS/Vapor"
""")
    (scripts / "test-mac-app-install.py").write_text("""import sys
from pathlib import Path
assert sys.argv[1:] == [Path("built").read_text().strip(), "--bundled", "--distribution"]
Path("installed").touch()
""")
    command = [sys.executable, "-IB", ROOT / "scripts/test-release-archive.py", "--mac-app", env["TARGET"]]
    subprocess.run(command, cwd=root, env=env, check=True, timeout=15)
    assert (root / "tested").exists()
    assert not Path((root / "built").read_text().strip()).exists()
    (root / "tested").unlink()
    (scripts / "test-mac-app-install.py").write_text("raise SystemExit(1)\n")
    result = subprocess.run(command, cwd=root, env=env, capture_output=True, timeout=15)
    assert result.returncode and not (root / "tested").exists()
    (root / "built").unlink()
    subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                    "commit", "--allow-empty", "-qm", "later"], cwd=root, env=env, check=True)
    result = subprocess.run(command, cwd=root, env=env, capture_output=True, timeout=15)
    assert result.returncode and not (root / "built").exists()


def exercise(version, change="", digest=None, *, target=TARGET):
    prefix = f"vapor-{TAG}-{target}"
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
        (scripts / "trail-release.sha256").write_text(f"{pinned}  trail-{target}\n")
        # Only the download is a stand-in. Run both staging scripts and the workflow's tar command.
        curl = scripts / "curl"
        curl.write_text('#!/bin/bash\nprintf %s "fixture helper" > "${!#}"\n')
        curl.chmod(0o755)
        # A versioned interpreter may have no python3 beside it. Keep the
        # workflow on this interpreter when it imports tomllib.
        (scripts / "python3").symlink_to(sys.executable)
        build = root / "target" / target / "release"
        build.mkdir(parents=True)
        for binary in ("vapor-runtime", "vapor-plugin-host"):
            (build / binary).write_bytes(binary.encode())
        shutil.copy(ROOT / "LICENSE", root)
        (root / BLOOD_LICENSE).parent.mkdir(parents=True)
        shutil.copy(ROOT / BLOOD_LICENSE, root / BLOOD_LICENSE)
        (root / MARK_LICENSE).parent.mkdir(parents=True)
        shutil.copy(ROOT / MARK_LICENSE, root / MARK_LICENSE)
        (root / "README.md").write_text("README.md")
        env = dict(PATH=f"{scripts}:{Path(sys.executable).parent}:{os.defpath}", HOME=directory, GIT_CONFIG_NOSYSTEM="1", TAG=TAG, TARGET=target)
        subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
        for release in ("0.7.0", TAG[1:]):
            (root / "Cargo.toml").write_text(f'[workspace.package]\nversion = "{release}"\n')
            subprocess.run(["git", "add", "Cargo.toml"], cwd=root, env=env, check=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                            "commit", "-qm", "fixture"], cwd=root, env=env, check=True)
        result = subprocess.run(["bash", "-eo", "pipefail", "-c", command("Package release archive")], cwd=root, env=env,
                                capture_output=True, text=True, timeout=15)
        archive = root / "dist" / (prefix + ".tar.gz")
        if change or digest:
            assert result.returncode and not archive.exists(), (change, digest)
            return
        assert result.returncode == 0, result.stderr
        with tarfile.open(archive) as package:
            helper = f"vapor-trail-{version}"
            expected = ["vapor", "vapord", "vapor-plugin-host", helper, "LICENSE", MARK_LICENSE.name, BLOOD_LICENSE.name, "README.md", "SOURCE_COMMIT"]
            assert package.getnames() == [f"{prefix}/{name}" for name in expected]
            notice = package.extractfile(f"{prefix}/LICENSE").read()
            assert notice == (ROOT / "LICENSE").read_bytes()
            assert notice.startswith(b"MIT License\n")
            assert package.extractfile(f"{prefix}/{BLOOD_LICENSE.name}").read() == (ROOT / BLOOD_LICENSE).read_bytes()
            assert package.extractfile(f"{prefix}/{MARK_LICENSE.name}").read() == (ROOT / MARK_LICENSE).read_bytes()
            daemon = package.getmember(f"{prefix}/vapord")
            assert daemon.islnk() and daemon.linkname == f"{prefix}/vapor"
            assert package.extractfile(f"{prefix}/{helper}").read() == PAYLOAD
            receipt = package.extractfile(f"{prefix}/SOURCE_COMMIT").read().decode().strip()
            check_revision(root, env, receipt)
        if target == MAC:
            check_mac_app(root, env)


exercise("0.6.4")
exercise("9.8.7", target=MAC)
exercise("9.8.7")
exercise("9.8.7", digest="0" * 64)
exercise("9.8.7", 'mv "$dest/$name" "$dest/unrelated"')
exercise("9.8.7", 'cp "$dest/$name" "$dest/vapor-trail-1.0.0"')
exercise("9.8.7", 'mv "$dest/$name" "$dest/vapor-trail-unversioned"')
exercise("9.8.7", 'mv "$dest/$name" "$dest/other"; ln -s other "$dest/$name"')
exercise("9.8.7", 'chmod -x "$dest/$name"')
