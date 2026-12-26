# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Measure process-cold startup and high-water resident memory on Linux and macOS.

Each sample starts a new process. Each daemon opens a new database. Filesystem and
OS code-signing caches follow their normal behavior. No system caches are reset.
"""
import argparse
from contextlib import chdir, contextmanager
import filecmp
import http.client
import json
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import socket
from statistics import median
import subprocess
import sys
import tempfile
import time
import tomllib


SAMPLES = 5
MIB = 1024 * 1024
# These are interactive startup limits, with separate ceilings for CLI metadata
# and booting a new database. Every sample has a deadline and an RSS limit.
# Use medians for wall time so one interrupted CI process cannot distort it.
LIMITS = {
    "version": (100, 16),
    "help": (100, 16),
    "health": (250, 32),
}
DEADLINE_SECONDS = 3
NATIVE_METER = None


@contextmanager
def native_channel():
    control, peer = socket.socketpair()
    with control, peer:
        yield control, peer


class Child:
    """wait4 returns the peak for this PID alone, including short-lived CLI processes."""

    def __init__(self, executable, args, home, log, devnull):
        self.report = None
        self.pid = None
        self.exit_code = None
        self.peak_mib = None
        env = {"HOME": str(home), "TMPDIR": str(home), "PATH": os.defpath, "LC_ALL": "C"}
        if (home / "rex").is_file():
            env["PATH"] = str(home) + os.pathsep + os.defpath
        argv = [str(executable), *args]
        actions = [
            (os.POSIX_SPAWN_DUP2, devnull.fileno(), 0),
            (os.POSIX_SPAWN_DUP2, log.fileno(), 1),
            (os.POSIX_SPAWN_DUP2, log.fileno(), 2),
        ]
        self.start = time.monotonic()
        if NATIVE_METER is None:
            self.pid = self.wait_pid = os.posix_spawn(executable, argv, env, setpgroup=0, file_actions=actions)
            return
        with native_channel() as (control, peer):
            self.wait_pid = os.posix_spawn(
                NATIVE_METER, [str(NATIVE_METER), *argv], env, setpgroup=0,
                file_actions=[*actions, (os.POSIX_SPAWN_DUP2, peer.fileno(), 3)],
            )
            peer.close()
            control.settimeout(DEADLINE_SECONDS)
            self.report = control.makefile("rb")
            try:
                self.pid = int(self.report.readline(32))
                if self.pid < 2 or os.getpgid(self.pid) != self.pid:
                    raise RuntimeError("native sampler did not establish the target process group")
                control.sendall(b"+")
            except BaseException:
                # No acknowledgement means the target is waiting on this socket.
                try:
                    control.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                self.report.close()
                # The sampler will reap a child that saw EOF instead of an
                # acknowledgement. A failed sampler itself must also be bounded.
                for sig, grace in ((None, 0.3), (signal.SIGKILL, 1)):
                    if sig:
                        os.kill(self.wait_pid, sig)
                    until = time.monotonic() + grace
                    while time.monotonic() < until:
                        if os.waitpid(self.wait_pid, os.WNOHANG)[0]:
                            raise
                        time.sleep(0.01)
                raise RuntimeError("failed native RSS sampler did not exit")

    def poll(self):
        if self.exit_code is None:
            child, status, usage = os.wait4(self.wait_pid, os.WNOHANG)
            if child:
                self.exit_code = os.waitstatus_to_exitcode(status)
                rss = usage.ru_maxrss
                if self.report is not None:
                    with self.report as reply:
                        if self.exit_code != 0:
                            raise RuntimeError("native RSS sampler failed")
                        target_status, rss = map(int, reply.readline(96).split())
                        self.exit_code = os.waitstatus_to_exitcode(target_status)
                self.peak_mib = rss * (1024 if sys.platform == "linux" else 1) / MIB
        return self.exit_code

    def wait(self, deadline):
        while self.poll() is None:
            if time.monotonic() >= deadline:
                raise RuntimeError("process exceeded its deadline")
            time.sleep(0.001)
        return (time.monotonic() - self.start) * 1000


def signal_group(pid, sig):
    try:
        os.killpg(pid, sig)
        return True
    except ProcessLookupError:
        return False


def stop_group(child):
    """Include descendants left by a fixture that has already exited."""
    for sig, grace in ((signal.SIGTERM, 0.3), (signal.SIGKILL, 1.0)):
        if not signal_group(child.pid, sig):
            child.wait(time.monotonic() + 1)
            return
        end = time.monotonic() + grace
        while time.monotonic() < end:
            child.poll()
            if not signal_group(child.pid, 0):
                child.wait(time.monotonic() + 1)
                return
            time.sleep(0.01)
    raise RuntimeError(f"fixture process group {child.pid} did not exit")


@contextmanager
def launch(executable, args, home):
    with tempfile.TemporaryFile() as log, open(os.devnull, "rb") as devnull:
        # A source checkout or an installed helper in the working directory must
        # never rescue a supposedly stand-alone release executable.
        with chdir(home):
            child = Child(executable, args, home, log, devnull)
        try:
            yield child, log
        except BaseException:
            stop_group(child)
            raise
        if signal_group(child.pid, 0):
            stop_group(child)
            raise RuntimeError(f"{executable.name} left active fixture processes")


@contextmanager
def health_deadline(deadline):
    # The socket timeout bounds a single system call. This independent timer
    # also bounds an HTTP peer that keeps sending a header or body one byte at a time.
    def expired(signum, frame):
        raise TimeoutError("daemon health exceeded the startup deadline")

    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, max(0.001, deadline - time.monotonic()))
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def output(log):
    log.seek(0)
    data = log.read(64 * 1024)
    if len(data) == 64 * 1024:
        raise RuntimeError("unexpectedly large command output")
    return data.decode(errors="replace").strip()


def command(binary, home, *args, expected_code=0):
    with launch(binary, args, home) as (child, log):
        elapsed = child.wait(child.start + DEADLINE_SECONDS)
        message = output(log)
        if child.exit_code != expected_code:
            raise RuntimeError(f"{binary.name} exited {child.exit_code}: {message[:300]}")
        return message, elapsed, child.peak_mib


def daemon(binary, home, version):
    sock_path = home / "api.sock"
    with launch(binary, [
        "--socket", str(sock_path), "--state", str(home / "pool.json"),
        "--probe-interval-secs", "0",
    ], home) as (child, log):
        deadline = child.start + DEADLINE_SECONDS
        with health_deadline(deadline), socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or child.poll() is not None:
                    raise RuntimeError(f"daemon failed to listen: {output(log)[:300]}")
                sock.settimeout(remaining)
                try:
                    sock.connect(str(sock_path))
                    break
                except (FileNotFoundError, ConnectionRefusedError):
                    time.sleep(0.001)
            sock.sendall(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            with http.client.HTTPResponse(sock) as response:
                response.begin()
                body = response.read(8193)
                if (response.status != 200 or len(body) > 8192
                        or json.loads(body) != {"status": "ok", "version": version}):
                    raise RuntimeError(f"unexpected daemon health response: {response.status} {body[:300]!r}")
        elapsed = (time.monotonic() - child.start) * 1000
        os.kill(child.pid, signal.SIGTERM)
        child.wait(time.monotonic() + DEADLINE_SECONDS)
        if child.exit_code != 0:
            raise RuntimeError(f"daemon did not shut down cleanly: {output(log)[:300]}")
        return elapsed, child.peak_mib


def stop_during_rex_startup(binary, home):
    """A slow reader of the initial Rex script must not outlive the daemon."""
    home.mkdir()
    os.mkfifo(home / "blocked")
    rex = home / "rex"
    rex.write_text('#!/bin/sh\n: > "$HOME/ready"\nread -r line < "$HOME/blocked"\n')
    rex.chmod(0o700)
    args = ["--socket", str(home / "api.sock"), "--state", str(home / "pool.json"),
            "--probe-interval-secs", "0"]
    with launch(binary, args, home) as (child, _):
        while not (home / "ready").exists():
            if child.poll() is not None or time.monotonic() > child.start + DEADLINE_SECONDS:
                raise RuntimeError("the daemon did not start its Rex helper")
            time.sleep(0.01)
        os.kill(child.pid, signal.SIGTERM)
        child.wait(time.monotonic() + DEADLINE_SECONDS)
        assert child.exit_code == 0


class LimitExceeded(RuntimeError):
    pass


def enforce(operation, startup, rss):
    time_cap, rss_cap = LIMITS[operation]
    if startup > time_cap or rss > rss_cap:
        raise LimitExceeded(f"{operation} exceeds {time_cap} ms median startup or {rss_cap} MiB peak RSS")


def calibrate(root):
    home = root / "calibration"
    home.mkdir()
    # Make launcher contamination unmistakable even in a small Python build.
    ballast = bytearray(32 * MIB)
    ballast[::4096] = b"x" * (len(ballast) // 4096)
    launcher_peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    launcher_peak *= (1024 if sys.platform == "linux" else 1) / MIB
    true = Path(shutil.which("true", path=os.defpath))
    _, _, tiny = command(true, home)
    del ballast
    if not 0 <= tiny < min(8, launcher_peak / 2):
        raise RuntimeError(f"tiny process reported {tiny:.2f} MiB against a {launcher_peak:.2f} MiB launcher")
    # Touch each page, then immediately exit. A polling sampler could miss this peak.
    _, _, large = command(Path(sys.executable), home, "-c",
                         "b=bytearray(48*1024*1024); b[::4096]=b'x'*(len(b)//4096)")
    if not 47 <= large < 128:
        raise RuntimeError(f"48 MiB allocation reported {large:.2f} MiB")
    try:
        enforce("health", 0, large)
    except LimitExceeded:
        print(f"RSS calibration: launcher={launcher_peak:.2f} MiB tiny={tiny:.2f} MiB "
              f"48 MiB allocation={large:.2f} MiB (rejected)")
    else:
        raise RuntimeError("footprint gate accepted the oversized calibration process")


def exercise(package, root, label, expected_version=None):
    root.mkdir()
    binaries = {}
    for name in ("vapor", "vapord"):
        isolated = root / name
        isolated.mkdir()
        binaries[name] = isolated / name
        # A real, independent copy proves the role can start without any siblings.
        shutil.copy2(package / name, binaries[name])
    combined = expected_version is not None
    if combined and not filecmp.cmp(binaries["vapor"], binaries["vapord"], shallow=False):
        raise RuntimeError("the two packaged names must contain the same release executable")
    rows = {command_name: [] for command_name in LIMITS}
    for index in range(SAMPLES):
        home = root / f"h{index}"
        home.mkdir()
        version_text, elapsed, rss = command(binaries["vapor"], home, "--version")
        match = re.fullmatch(r"vapor (\d+\.\d+\.\d+)", version_text)
        if not match or (expected_version and expected_version != match[1]):
            raise RuntimeError(f"unexpected CLI version: {version_text!r}")
        version = match[1]
        rows["version"].append((elapsed, rss))
        help_text, elapsed, rss = command(binaries["vapor"], home, "--help")
        if not help_text.startswith(f"vapor {version} ") or "vapor guide" not in help_text:
            raise RuntimeError("vapor --help did not open the CLI")
        rows["help"].append((elapsed, rss))
        rows["health"].append(daemon(binaries["vapord"], home, version))
        if index == 0:
            name, _, _ = command(binaries["vapord"], home, "--version")
            help_text, _, _ = command(binaries["vapord"], home, "--help")
            if (name != f"vapord {version}" or "--socket" not in help_text
                    or "--probe-interval-secs" not in help_text):
                raise RuntimeError("vapord did not select the matching daemon")
        for operation, samples in rows.items():
            elapsed, rss = samples[-1]
            print(f"{label} {operation} sample={index + 1} startup={elapsed:.2f} ms peak_rss={rss:.2f} MiB")
            if rss <= 0:
                raise RuntimeError(f"OS did not report peak memory for {operation}")
    if combined:
        unknown = root / "unknown-applet"
        os.link(binaries["vapor"], unknown)
        message, _, _ = command(unknown, home, "--version", expected_code=2)
        if ("vapor" not in message or "vapord" not in message
                or version_text in message or f"vapord {version}" in message):
            raise RuntimeError("unknown executable name did not identify the supported roles")
    summary = {}
    for operation, samples in rows.items():
        startup = median(t for t, _ in samples)
        rss = max(m for _, m in samples)
        summary[operation] = (startup, rss)
        print(f"{label} {operation} median={startup:.2f} ms max_rss={rss:.2f} MiB")
        if combined:
            enforce(operation, startup, rss)
    return summary


def main():
    global NATIVE_METER
    if sys.platform not in {"linux", "darwin"}:
        raise SystemExit("runtime footprint requires Linux or macOS wait4 accounting")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("--baseline", type=Path, help="previous installed artifact for an identical workload")
    args = parser.parse_args()
    workspace = Path(__file__).resolve().parents[1] / "Cargo.toml"
    with workspace.open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    # Short private paths also fit Darwin's 104-byte sockaddr_un.sun_path.
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="vapor-rss-") as temporary:
        root = Path(temporary)
        if sys.platform == "linux":
            NATIVE_METER = root / "rss-meter"
            subprocess.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                            str(Path(__file__).with_name("runtime-footprint-child.c").resolve()),
                            "-o", str(NATIVE_METER)], check=True, timeout=30)
        calibrate(root)
        stop_during_rex_startup(args.package.resolve() / "vapord", root / "slow")
        candidate = exercise(args.package.resolve(), root / "candidate", "candidate", version)
        if args.baseline:
            baseline = exercise(args.baseline.resolve(), root / "baseline", "baseline")
            for name in LIMITS:
                print(f"change {name} median={candidate[name][0] - baseline[name][0]:+.2f} ms "
                      f"peak_rss={candidate[name][1] - baseline[name][1]:+.2f} MiB")


if __name__ == "__main__":
    main()
