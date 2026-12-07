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
import shutil
import signal
import socket
from statistics import median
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


class Child:
    """wait4 returns the peak for this PID alone, including short-lived CLI processes."""

    def __init__(self, executable, args, home, log, devnull):
        self.start = time.monotonic()
        self.pid = os.posix_spawn(
            executable, [str(executable), *args],
            {"HOME": str(home), "TMPDIR": str(home), "PATH": os.defpath, "LC_ALL": "C"},
            setpgroup=0,
            file_actions=[
                (os.POSIX_SPAWN_DUP2, devnull.fileno(), 0),
                (os.POSIX_SPAWN_DUP2, log.fileno(), 1),
                (os.POSIX_SPAWN_DUP2, log.fileno(), 2),
            ],
        )
        self.exit_code = None
        self.peak_mib = None

    def poll(self):
        if self.exit_code is None:
            child, status, usage = os.wait4(self.pid, os.WNOHANG)
            if child:
                self.exit_code = os.waitstatus_to_exitcode(status)
                rss = usage.ru_maxrss * (1024 if sys.platform == "linux" else 1)
                self.peak_mib = rss / MIB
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
            child.poll()
            return
        end = time.monotonic() + grace
        while time.monotonic() < end:
            child.poll()
            if not signal_group(child.pid, 0):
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


def command(binary, arg, home, expected_code=0):
    with launch(binary, [arg], home) as (child, log):
        elapsed = child.wait(child.start + DEADLINE_SECONDS)
        message = output(log)
        if child.exit_code != expected_code:
            raise RuntimeError(f"{binary.name} {arg} exited {child.exit_code}: {message[:300]}")
        return message, elapsed, child.peak_mib


def daemon(binary, home, version):
    sock_path = home / "api.sock"
    with launch(binary, [
        "--socket", str(sock_path), "--state", str(home / "pool.json"),
        "--plugins-dir", str(home / "plugins"), "--probe-interval-secs", "0",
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
        (home / "plugins").mkdir()
        version_text, elapsed, rss = command(binaries["vapor"], "--version", home)
        match = re.fullmatch(r"vapor (\d+\.\d+\.\d+)", version_text)
        if not match or (expected_version and expected_version != match[1]):
            raise RuntimeError(f"unexpected CLI version: {version_text!r}")
        version = match[1]
        rows["version"].append((elapsed, rss))
        help_text, elapsed, rss = command(binaries["vapor"], "--help", home)
        if not help_text.startswith(f"vapor {version} ") or "vapor tui" not in help_text:
            raise RuntimeError("vapor --help did not open the CLI")
        rows["help"].append((elapsed, rss))
        rows["health"].append(daemon(binaries["vapord"], home, version))
        if index == 0:
            name, _, _ = command(binaries["vapord"], "--version", home)
            help_text, _, _ = command(binaries["vapord"], "--help", home)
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
        message, _, _ = command(unknown, "--version", home, expected_code=2)
        if ("vapor" not in message or "vapord" not in message
                or version_text in message or f"vapord {version}" in message):
            raise RuntimeError("unknown executable name did not identify the supported roles")
    summary = {}
    for operation, samples in rows.items():
        startup = median(t for t, _ in samples)
        rss = max(m for _, m in samples)
        summary[operation] = (startup, rss)
        print(f"{label} {operation} median={startup:.2f} ms max_rss={rss:.2f} MiB")
        time_cap, rss_cap = LIMITS[operation]
        if combined and (startup > time_cap or rss > rss_cap):
            raise RuntimeError(f"{operation} exceeds {time_cap} ms median startup or {rss_cap} MiB peak RSS")
    return summary


def main():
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
        candidate = exercise(args.package.resolve(), root / "candidate", "candidate", version)
        if args.baseline:
            baseline = exercise(args.baseline.resolve(), root / "baseline", "baseline")
            for name in LIMITS:
                print(f"change {name} median={candidate[name][0] - baseline[name][0]:+.2f} ms "
                      f"peak_rss={candidate[name][1] - baseline[name][1]:+.2f} MiB")


if __name__ == "__main__":
    main()
