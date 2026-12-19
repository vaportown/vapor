#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Time the test binaries from one completed Cargo workspace build."""

import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path


CRATES = Path(__file__).resolve().parents[1] / "crates"
PTY = "e2e_pty_rotation"
# Start the longest suites first, pairing CPU-bound suites with the two large
# SQLite unit suites to limit their overlap with daemon_api.
EARLY = (
    ("vapor-store", "lib"), ("vapord", "lib"), ("vapor", "lib"),
    ("vapor-sim", "dst_suite"), ("vapor-app-core", "lib"), ("vapor-core", "lib"),
    ("vapor-providers", "lib"), ("vapord", "daemon_api"), ("vapor-device", "lib"),
    ("vapor-search", "lib"), ("vapor-tui", "lib"), ("vapor-program", "engine"),
    ("vapor-sim", "dst_tui_chaos"),
)
# With a fourth worker the queue reaches daemon_api too soon. Let the
# other long suites run first so the two SQLite suites have time to drain.
FOUR_WORKER_EARLY = tuple(job for job in EARLY if job != ("vapord", "daemon_api")) + (
    ("vapor", "backup"), ("vapor-tui", "session_journey"),
    ("vapor-providers", "onboarding"), ("vapord", "daemon_api"),
)


def run(command, *, cwd=None, label=None, env=None, timing=None):
    binaries = []
    current = label
    mark = time.monotonic()
    if label:
        print(f"     Running {label} ({command[0]})", flush=True)
    with subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    ) as process:
        for raw in process.stdout:
            now = time.monotonic()
            line = raw.decode("utf-8", "replace")
            # Cargo's Running line names a binary, even when CI enables color.
            plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
            if not label and re.match(r"\s+Running ", plain):
                if current is not None:
                    binaries.append((now - mark, current))
                current, mark = plain.strip()[len("Running "):], now
            sys.stdout.buffer.write(raw)
            sys.stdout.buffer.flush()
        if timing is not None and hasattr(os, "wait4"):
            # Wait for this PID only. Process-wide child usage folds in any
            # other suite a worker happens to finish while this one runs.
            _, status, usage = os.wait4(process.pid, 0)
            code = process.returncode = os.waitstatus_to_exitcode(status)
            timing["cpu_ms"] = round((usage.ru_utime + usage.ru_stime) * 1000)
        else:
            code = process.wait()
    if current is not None:
        binaries.append((time.monotonic() - mark, current))
    return code, binaries


def read_targets(lines):
    targets = []
    complete = False
    for line in lines:
        record = json.loads(line)
        if complete:
            raise ValueError("unexpected records after the Cargo build")
        if record["reason"] == "build-finished":
            if record["success"] is not True:
                raise ValueError("Cargo failed to build the workspace tests")
            complete = True
        elif record["reason"] == "compiler-artifact" and (
            record.get("executable") or record["profile"]["test"] or record["target"]["kind"] in (["bin"], ["test"])
        ):
            targets.append(record)
    if not complete or not targets:
        raise ValueError("incomplete Cargo test build")
    return targets


def cargo_configured():
    # Cargo resolves runner and environment settings in these locations.
    # Leave them to Cargo without opening any configuration file.
    cwd = Path.cwd()
    home = os.environ.get("CARGO_HOME")
    roots = [Path(home) if home else Path.home() / ".cargo"]
    roots.extend(path / ".cargo" for path in (cwd, *cwd.parents))
    return any((root / name).exists() for root in roots for name in ("config", "config.toml"))


def target_id(manifest, target):
    # Cargo preserves the caller's spelling, including symlinked worktrees.
    return Path(manifest).resolve(), tuple(target["kind"]), target["name"], Path(target["src_path"]).resolve()


def workspace_targets(cargo):
    # The build report cannot tell us which records went missing. Ask Cargo
    # independently, using the same workspace and exclusions as the build.
    command = [cargo[0], "metadata", "--no-deps", "--frozen", "--format-version", "1",
               "--manifest-path", str(CRATES.parent / "Cargo.toml")]
    result = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL)
    if result.returncode:
        raise ValueError("Cargo could not list the workspace targets")
    metadata = json.loads(result.stdout)
    excluded = {cargo[i + 1] for i, arg in enumerate(cargo) if arg == "--exclude"}
    excluded.update(arg.split("=", 1)[1] for arg in cargo if arg.startswith("--exclude="))
    members = set(metadata["workspace_members"])
    if not members or not members.issubset(p["id"] for p in metadata["packages"]):
        raise ValueError("The Cargo inventory lacks a workspace member")
    # --all-targets includes examples even when their default test flag is false.
    return {
        target_id(package["manifest_path"], target)
        for package in metadata["packages"]
        if package["id"] in members and package["name"] not in excluded
        for target in package["targets"] if target["kind"] != ["custom-build"]
    }


def warm_suites(cargo, targets, *, workers=3):
    # A configured runner must launch its own binaries. An explicit target
    # also changes the artifact layout, even for a build on the same host.
    host, target = os.environ.get("HOST"), os.environ.get("TARGET")
    if (
        cargo_configured()
        or (host and target and host != target)
        or "CARGO_BUILD_TARGET" in os.environ
        or any(k.startswith("CARGO_") and k.endswith("_RUNNER") for k in os.environ)
        or any((k == "RUSTFLAGS" or k.startswith("CARGO_") and k.endswith("_RUSTFLAGS"))
               and "prefer-dynamic" in v for k, v in os.environ.items())
        or any(arg.split("=")[0] in ("--target", "--config") for arg in cargo)
    ):
        return None
    debug = Path(os.environ.get("CARGO_TARGET_DIR", CRATES.parent / "target")).resolve() / "debug"
    suites = {}
    helpers = set()
    executables = set()
    for record in targets:
        target = record["target"]
        kind = target["kind"]
        if kind not in (["lib"], ["rlib", "staticlib"], ["test"], ["bin"], ["example"]):
            return None
        manifest = Path(record["manifest_path"]).resolve()
        crate = manifest.parent
        name = target["name"]
        role = "lib" if kind[0] == "rlib" else kind[0]
        key = crate.name, role, name
        if manifest.name != "Cargo.toml" or crate.parent != CRATES or not name:
            return None
        if not record.get("executable"):
            return None
        binary = Path(record["executable"])
        try:
            resolved = binary.resolve(strict=True)
            stat = resolved.stat()
        except (OSError, RuntimeError):
            return None
        # A helper, even under another path or hard link, is never a test.
        identity = stat.st_dev, stat.st_ino
        if (
            not binary.is_absolute() or debug not in resolved.parents
            or not resolved.is_file() or not os.access(resolved, os.X_OK)
            or identity in executables
        ):
            return None
        executables.add(identity)
        if role == "bin" and record["profile"]["test"] is False:
            helpers.add(key)
            continue
        if record["profile"]["test"] is not True or key in suites:
            return None
        if role == "test" and name == PTY and crate.name != "vapor":
            return None
        label = "unit tests" if role == "lib" else f"{role} {name}"
        suites[key] = ([str(binary), "--quiet"], crate, f"{crate.name} {label}")
    pty = suites.pop(("vapor", "test", PTY), None)
    if not pty or not helpers <= suites.keys():
        return None

    early = FOUR_WORKER_EARLY if workers == 4 else EARLY

    def priority(key):
        package, role, name = key
        task = package, role if role == "lib" else name
        return early.index(task) if task in early else len(early)

    return [suites[key] for key in sorted(suites, key=priority)], pty


def plan_suites(cargo, targets, expected, *, workers=3):
    built = {target_id(r["manifest_path"], r["target"]) for r in targets if r["profile"]["test"]}
    if not built.issubset(expected):
        # Falling back to a list of integrations derived from incomplete
        # metadata would silently skip a binary Cargo actually built.
        raise ValueError("A built test is missing from the Cargo inventory")
    if expected == built:
        warm = warm_suites(cargo, targets, workers=workers)
        if warm is not None:
            return warm

    # Rebuild every group through Cargo. Select integrations from metadata,
    # even if their entire artifact record was absent from the build report.
    names = {name for _, kind, name, _ in expected if kind == ("test",)} - {PTY}
    units = cargo + ["--lib", "--bins", "--examples", "--benches"]
    groups = [(units + ["--", "--quiet"], None, None)]
    if names:
        selectors = [arg for name in sorted(names) for arg in ("--test", name)]
        groups.append((cargo + selectors + ["--", "--quiet"], None, None))
    return groups, (cargo + ["--test", PTY, "--", "--quiet"], None, None)


def hosted_scratch():
    # The SQLite fixtures compete with the hosted runner's build volume.
    # Only use the runner's disposable RAM filesystem when it is large
    # enough and can also run the script fixtures. Respect an explicit root.
    if (sys.platform != "linux" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or any(os.environ.get(k) for k in ("TMPDIR", "TEMP", "TMP"))):
        return None
    path = "/dev/shm"
    try:
        space = os.statvfs(path)
        if (space.f_bavail * space.f_frsize >= 2 * 1024**3
                and not space.f_flag & os.ST_NOEXEC and os.access(path, os.W_OK | os.X_OK)):
            return path
    except OSError:
        pass
    return None


def test_temp_dir():
    # macOS sets TMPDIR to a ~49-byte /var/folders/... path, leaving little room
    # under the 104-byte Unix socket sun_path limit once a subfolder is added.
    parent = tempfile.gettempdir()
    base = (
        "/tmp"
        if os.name == "posix" and len(parent) > 40 and os.access("/tmp", os.W_OK | os.X_OK)
        else hosted_scratch()
    )
    workers = 3
    if base == "/dev/shm":
        print("Using the hosted runner's RAM filesystem for temporary test files.")
        if os.cpu_count() == 4 and "RUST_TEST_THREADS" not in os.environ:
            workers = 4
    return tempfile.TemporaryDirectory(prefix="vws-", dir=base), workers


def temp_env(temp_dir):
    env = dict(os.environ)
    env["TMPDIR"] = temp_dir
    env["TEMP"] = temp_dir
    env["TMP"] = temp_dir
    return env


def run_suites(groups, pty, *, env=None, timeline=None, workers=3):
    def invoke(job):
        command, cwd, label = job
        # libtest defaults to one worker per CPU *per binary*. Let the
        # SQLite suites share those CPUs during the warm run. Leave
        # Cargo, explicit counts and PTYs alone.
        child_env = env
        if env is not None and "RUST_TEST_THREADS" not in env and label in (
            "vapor-store unit tests", "vapord unit tests", "vapord test daemon_api",
        ):
            child_env = dict(env, RUST_TEST_THREADS=str(max(1, (os.cpu_count() or 2) // 2)))
        timing = dict(suite=label or "Cargo tests", started=time.monotonic(), cpu_ms=None)
        try:
            result = run(command, cwd=cwd, label=label, env=child_env, timing=timing)
        except OSError as exc:
            # Cargo arguments can contain private inline configuration.
            reason = os.strerror(exc.errno) if exc.errno else "launch failed"
            print(f"Could not start {label or 'Cargo tests'} ({reason})", file=sys.stderr)
            result = 1, []
        if timeline is not None:
            timing.update(exit=result[0], elapsed_ms=round((time.monotonic() - timing["started"]) * 1000))
            timeline.append(timing)
        return result

    # Cargo fallback jobs have no binary label. Keep their pool unchanged.
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers if pty[2] else 3) as pool:
        results = list(pool.map(invoke, groups))
    # The PTY tests already schedule their own workers. Run them alone,
    # inside the timer, even when an earlier suite failed.
    results.append(invoke(pty))
    return results


def main():
    out_path, targets_path, *cargo = sys.argv[1:]
    cargo.append("--no-fail-fast")
    with open(targets_path) as reports:
        targets = read_targets(reports)
    expected = workspace_targets(cargo)
    tmp, workers = test_temp_dir()
    timeline = []
    leaks = []
    cleanup_error = None
    try:
        env = temp_env(tmp.name)
        before = os.times()
        start = time.monotonic()
        groups, pty = plan_suites(cargo, targets, expected, workers=workers)
        results = run_suites(groups, pty, env=env, timeline=timeline, workers=workers)
        elapsed = time.monotonic() - start
        after = os.times()
        print(f"Test processes: {after.children_user - before.children_user:.2f}s user CPU, "
              f"{after.children_system - before.children_system:.2f}s system CPU")
        leaks = sorted(os.listdir(tmp.name))
    finally:
        try:
            tmp.cleanup()
        except OSError as exc:
            cleanup_error = exc
    # Emit observations after the timed region, including failed attempts.
    for row in sorted(timeline, key=lambda t: t["started"]):
        row["start_ms"] = round((row.pop("started") - start) * 1000)
        print("workspace-suite", json.dumps(row, sort_keys=True))
    binaries = [entry for _, group in results for entry in group]
    print("Slowest test binaries in this run:")
    for seconds, name in sorted(binaries, reverse=True)[:10]:
        print(f"  {seconds * 1000:6.0f} ms  {name}")
    if leaks:
        shown = leaks[:20]
        extra = f" (and {len(leaks) - len(shown)} more)" if len(leaks) > len(shown) else ""
        print(
            f"FAIL: workspace tests left {len(leaks)} entries in temporary directory{extra}:",
            file=sys.stderr,
        )
        for name in shown:
            print(f"  {name}", file=sys.stderr)
    if cleanup_error is not None:
        print(
            f"FAIL: could not remove temporary test directory: {cleanup_error}",
            file=sys.stderr,
        )
    if any(code for code, _ in results) or leaks or cleanup_error is not None:
        return 1
    Path(out_path).write_text(str(int(elapsed * 1000)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
