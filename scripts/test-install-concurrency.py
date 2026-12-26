#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise two installers and interrupted publication against a private, running Vapor host."""
import errno
import fcntl
import hashlib
import http.client
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time


def wait_for(path, child):
    deadline = time.monotonic() + 20
    while not path.exists():
        if child.poll() is not None:
            raise RuntimeError(f"{path.name} absent, process exited {child.returncode}: {child.communicate()}")
        if time.monotonic() >= deadline:
            raise TimeoutError(path.name)
        time.sleep(0.02)


def fixture_command(name, args):
    """Serve immutable local archives and pause the real rename at a chosen boundary."""
    root = Path(os.environ["TEST_ROOT"])
    run = os.environ["TEST_RUN"]
    if name == "curl":
        url = next(arg for arg in args if arg.startswith("https://"))
        if url.startswith("https://vapor.town/api/update/check?"):
            Path(args[args.index("-o") + 1]).write_text('{"blocked":[]}')
            return
        version, asset = url.split("/")[-2:]
        shutil.copyfile(root / "releases" / version / asset, args[args.index("-o") + 1])
        return
    real = shutil.which(name, path=os.defpath)
    source, dest = map(Path, args[-2:])
    if name == "cp" and dest.name == "vapor-plugin-host" and dest.parent.name.startswith(".vapor-install."):
        subprocess.run([real, *args], check=True)
        (root / f"{run}.staged").touch()
        return
    when = os.environ.get("TEST_PAUSE", "")
    marker = root / f"{run}.publishing"
    # Publication is the rename of the release folder link `current`, which switches every
    # program at once. The fixture renames it itself, whichever mv flag the installer tries.
    switch = source.name.startswith(".current.") and dest == root / "home/.local/share/vapor/current"
    if name == "mv" and switch and when and not marker.exists():
        if when == "after":
            os.replace(source, dest)
        marker.touch()
        deadline = time.monotonic() + 25
        while not (root / f"{run}.resume").exists():
            if time.monotonic() >= deadline:
                raise TimeoutError(f"{run} publication boundary")
            time.sleep(0.02)
        if when == "after":
            return
    os.execv(real, [real, *args])


def executable(path, content):
    path.write_text(content)
    path.chmod(0o755)


def make_release(root, version, target, pair=None, legacy=False):
    dest = root / "releases" / version
    dest.mkdir(parents=True)
    name = f"vapor-{version}-{target}"
    stage = root / name
    stage.mkdir()
    if pair:
        assert (pair / "vapor").samefile(pair / "vapord")
        shutil.copy2(pair / "vapor", stage / "vapor")
        shutil.copy2(pair / "vapor-plugin-host", stage / "vapor-plugin-host")
    else:
        executable(stage / "vapor", f'#!/bin/sh\nprintf "%s %s\\n" "${{0##*/}}" "{version[1:]}"\n')
        executable(stage / "vapor-plugin-host", f'#!/bin/sh\necho "helper {version}"\n')
    if legacy:
        executable(stage / "vapord", f'#!/bin/sh\necho "vapord {version[1:]}"\n')
    else:
        os.link(stage / "vapor", stage / "vapord")
    (stage / "vapor-trail-0.3.1").write_bytes(b"immutable Trail fixture")
    archive = dest / (name + ".tar.gz")
    with tarfile.open(archive, "w:gz", compresslevel=1) as package:
        package.add(stage, arcname=name)
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    (dest / "SHA256SUMS").write_text(f"{checksum}  {archive.name}\n")
    return stage


def lock_available(directory):
    handle = os.open(directory, os.O_RDONLY)
    try:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            if error.errno not in (errno.EACCES, errno.EAGAIN):
                raise
            return False
        return True
    finally:
        os.close(handle)


def assert_installed(directory, source, version, same_image=True):
    for name in ("vapor", "vapord", "vapor-plugin-host"):
        path = directory / name
        # A link through `current` into the release's own folder.
        assert path.resolve().name == name and path.is_symlink(), path
        assert path.resolve().parent.name.split("+")[0] == version[1:], (path, path.resolve())
        assert path.read_bytes() == (source / name).read_bytes(), (version, name)
        if name != "vapor-plugin-host":
            actual = subprocess.check_output([str(path.resolve()), "--version"], text=True, timeout=5)
            assert actual.strip() == f"{name} {version[1:]}", actual
    assert (directory / "vapor").samefile(directory / "vapord") == same_image
    assert not (directory / "vapor").samefile(directory / "vapor-plugin-host")


def health(endpoint):
    conn = http.client.HTTPConnection("localhost", timeout=3)
    conn.sock = socket.socket(socket.AF_UNIX)
    conn.sock.settimeout(3)
    try:
        conn.sock.connect(str(endpoint))
        conn.request("GET", "/v1/health")
        reply = conn.getresponse()
        assert reply.status == 200 and reply.read()
    finally:
        conn.close()


def check(installer, pair):
    version = "v" + subprocess.check_output([str(pair / "vapor"), "--version"], text=True).split()[1]
    major, minor, patch = map(int, version[1:].split("."))
    newer = [f"v{major}.{minor}.{patch + i}" for i in (1, 2)]
    system, machine = os.uname().sysname, os.uname().machine
    target = {("Darwin", "arm64"): "aarch64-apple-darwin",
              ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
              ("Linux", "aarch64"): "aarch64-unknown-linux-musl"}[(system, machine)]
    with tempfile.TemporaryDirectory(prefix="vapor-race-", dir="/tmp") as temp:
        root = Path(temp).resolve()
        for name in ("tools", "home", "tmp", "home/bin"):
            (root / name).mkdir()
        initial = make_release(root, version, target, pair)
        first, second = (make_release(root, v, target) for v in newer)
        rollback = make_release(root, "v0.6.6", target, legacy=True)
        for command in ("curl", "cp", "mv"):
            argv = (sys.executable, str(Path(__file__).resolve()), "--fixture", command)
            executable(root / "tools" / command, "#!/bin/sh\nexec " + shlex.join(argv) + ' "$@"\n')
        environment = dict(HOME=str(root / "home"), TMPDIR=str(root / "tmp"), TEST_ROOT=str(root),
                           PATH=str(root / "tools") + os.pathsep + os.environ["PATH"],
                           VAPOR_INSTALL_DIR=str(root / "home/bin"), VAPOR_TARGET=target)
        children = []
        def install(tag, run, pause=""):
            child = subprocess.Popen(["sh", str(installer)], env=dict(environment, VAPOR_VERSION=tag,
                                     TEST_RUN=run, TEST_PAUSE=pause), start_new_session=True,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            children.append(child)
            return child
        def finish(child):
            output, _ = child.communicate(timeout=30)
            assert child.returncode == 0, output
            return output
        directory = root / "home/bin"
        endpoint = root / "host.sock"
        daemon = None
        try:
            finish(install(version, "initial"))
            assert_installed(directory, initial, version)
            # Keep the installed daemon on its release. After two update checks
            # a moving link can restart it into a version-only stand-in.
            # test-daemon-restart.py exercises the restart with a working daemon.
            daemon = subprocess.Popen([str((directory / "vapord").resolve()), "--socket", str(endpoint),
                                      "--state", str(root / "pool.json"),
                                      "--probe-interval-secs", "0"], env=environment,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
            # bind creates the socket before listen accepts a connection. Only
            # startup may wait. An outage during publication must fail at once.
            deadline = time.monotonic() + 20
            while True:
                try:
                    health(endpoint)
                    break
                except (FileNotFoundError, ConnectionRefusedError):
                    if daemon.poll() is not None or time.monotonic() >= deadline:
                        raise
                    time.sleep(0.02)
            a = install(newer[0], "a", "before")
            wait_for(root / "a.publishing", a)
            assert not lock_available(directory), "publisher does not own the destination lock"
            b = install(newer[1], "b", "before")
            wait_for(root / "b.staged", b)
            assert not (root / "b.publishing").exists(), "both writers entered publication"
            (root / "a.resume").touch()
            assert "Waiting for another Vapor update to finish" not in finish(a)
            wait_for(root / "b.publishing", b)
            assert (directory / "vapor").read_bytes() == (first / "vapor").read_bytes()
            (root / "b.resume").touch()
            assert "Waiting for another Vapor update to finish" in finish(b)
            assert_installed(directory, second, newer[1])
            health(endpoint)

            for sig in (signal.SIGTERM, signal.SIGINT):
                run = sig.name.lower()
                interrupted = install(newer[0], run, "after")
                wait_for(root / (run + ".publishing"), interrupted)
                assert not lock_available(directory)
                # The first replacement happened. Verify rollback rather than a pre-publication failure.
                assert (directory / "vapor").read_bytes() == (first / "vapor").read_bytes()
                os.killpg(interrupted.pid, sig)
                interrupted.communicate(timeout=15)
                assert interrupted.returncode != 0
                assert lock_available(directory), "interrupted publisher retained the lock"
                assert_installed(directory, second, newer[1])
                health(endpoint)
                finish(install(newer[0], run + "-retry"))
                assert_installed(directory, first, newer[0])
                finish(install(newer[1], run + "-restore"))

            # An abrupt death cannot run shell traps. A full retry must repair the generation.
            crashed = install(newer[0], "crash", "after")
            wait_for(root / "crash.publishing", crashed)
            os.killpg(crashed.pid, signal.SIGKILL)
            crashed.communicate(timeout=15)
            assert crashed.returncode != 0 and lock_available(directory)
            health(endpoint)
            finish(install(newer[0], "crash-retry"))
            assert_installed(directory, first, newer[0])
            finish(install("v0.6.6", "downgrade"))
            assert_installed(directory, rollback, "v0.6.6", same_image=False)
            assert lock_available(directory)
            health(endpoint)
        finally:
            for child in children:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGTERM)
                    child.wait(timeout=10)
            if daemon is not None and daemon.poll() is None:
                daemon.terminate()
                daemon.wait(timeout=10)
            if daemon is not None:
                daemon.stderr.close()


if __name__ == "__main__":
    if sys.argv[1] == "--fixture":
        fixture_command(sys.argv[2], sys.argv[3:])
    else:
        check(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
        print("PASS: serialized upgrades, interrupted publication rollback, retry, legacy downgrade and live host")
