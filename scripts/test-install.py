#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Black-box installer upgrades against an isolated running daemon; no network."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading

installer, daemon_binary = map(lambda value: Path(value).resolve(), sys.argv[1:3])
cli_binary = Path(sys.argv[3]).resolve() if len(sys.argv) > 3 else None
version = subprocess.check_output([str(daemon_binary), "--version"], text=True, timeout=10).split()[1]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def executable(path, body):
    path.write_text(body)
    path.chmod(0o755)


def request(sock, method, path, payload=None):
    connection = http.client.HTTPConnection("localhost", timeout=5)
    connection.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    connection.sock.settimeout(5)
    connection.sock.connect(str(sock))
    try:
        body = json.dumps(payload) if payload is not None else None
        # The daemon keeps the person's token beside its state.
        token = (Path(sock).parent / "local-token").read_text()
        headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        data = response.read()
        assert response.status == 200, (response.status, data)
        return json.loads(data)
    finally:
        connection.close()


with tempfile.TemporaryDirectory(prefix="vapor-install-test-") as temporary:
    root = Path(temporary)
    installed, tools, payload = (root / name for name in ("installed", "tools", "payload"))
    for directory in (installed, tools, payload):
        directory.mkdir()
    # Release archives ship stripped binaries. Exercise the real executable and
    # its leases while avoiding repeated packaging of test-only symbol tables.
    shipped_daemon = payload / "vapord"
    if sys.platform.startswith("linux") and cli_binary is None:
        # Strip straight into the payload: a copy of the debug binary first cost a
        # read and a write of all its symbol tables.
        subprocess.run(["strip", "--strip-all", "-o", str(shipped_daemon), str(daemon_binary)], check=True)
        shipped_daemon.chmod(0o755)
    else:
        shutil.copy2(daemon_binary, shipped_daemon)
    shutil.copy2(shipped_daemon, installed / "vapord")
    executable(installed / "vapor", "#!/bin/sh\nprintf 'previous CLI\\n'\n")
    if cli_binary:
        assert cli_binary.samefile(daemon_binary), "release installer fixture must use the shipped hardlink"
        os.link(shipped_daemon, payload / "vapor")
        shutil.copy2(cli_binary.with_name("vapor-plugin-host"), payload / "vapor-plugin-host")
    else:
        executable(payload / "vapor", f"#!/bin/sh\nprintf 'vapor {version}\\n'\n")
    companion = "vapor-trail-0.6.17"
    (payload / companion).write_bytes(b"fixture companion")
    expected_names = {"vapor", "vapord", companion, ".vapor-install.user-owned"}
    if cli_binary:
        expected_names.add("vapor-plugin-host")
    sentinel = installed / ".vapor-install.user-owned"
    sentinel.write_text("foreign file must survive installer cleanup")
    # The installer downloads three times per run. A Python curl costs an interpreter start
    # per download, so curl is a shell copy from the payload, and only a missing
    # archive starts Python to pack it. The test removes the packed archive whenever it
    # changes the payload, so every install verifies and extracts the current bytes.
    executable(tools / "package", r"""#!/usr/bin/env python3
import hashlib, pathlib, sys, tarfile
payload, name = pathlib.Path(sys.argv[1]), sys.argv[2]
directory = name.removesuffix(".tar.gz")
archive = payload / name
# Stored gzip still exercises real extraction and checksums; release
# compression ratio is not part of this inode/state regression.
with tarfile.open(archive, "w:gz", compresslevel=0) as package:
    for binary in ("vapor", "vapord", "vapor-plugin-host", next(payload.glob("vapor-trail-*")).name):
        if (payload / binary).exists():
            package.add(payload / binary, arcname=f"{directory}/{binary}")
checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
(payload / "SHA256SUMS").write_text(f"{checksum}  {name}\n")
""")
    executable(tools / "curl", r"""#!/bin/sh
url=""
out=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out="$2"; shift ;;
        https://*) url="$1" ;;
    esac
    shift
done
[ -n "$url" ] && [ -n "$out" ] || exit 2
name="${url##*/}"
case "$name" in
    check\?product=vapor\&*) printf '%s\n' '{"blocked":[]}' > "$out"; exit 0 ;;
    *.tar.gz)
        [ -f "$TEST_INSTALL_PAYLOAD/$name" ] || "$TEST_INSTALL_TOOLS/package" "$TEST_INSTALL_PAYLOAD" "$name" || exit 22 ;;
    SHA256SUMS)
        # The installer reads SHA256SUMS first, so it packs the archive it will ask for.
        name="vapor-$VAPOR_VERSION-$VAPOR_TARGET.tar.gz"
        [ -f "$TEST_INSTALL_PAYLOAD/SHA256SUMS" ] || "$TEST_INSTALL_TOOLS/package" "$TEST_INSTALL_PAYLOAD" "$name" || exit 22
        name=SHA256SUMS ;;
    *) exit 22 ;;
esac
exec /bin/cp "$TEST_INSTALL_PAYLOAD/$name" "$out"
""")

    def repack():
        """Drops packed archives so the next download packs the current payload."""
        for packed in payload.glob("*.tar.gz"):
            packed.unlink()
        (payload / "SHA256SUMS").unlink(missing_ok=True)

    # HOME is this test's folder, so the install folder is under HOME and gets the linked
    # layout: each release in the data folder under HOME and the receipt in the
    # configuration folder, both inside this test's folder.
    home = root
    environment = dict({k: v for k, v in os.environ.items() if not k.startswith("XDG_")},
                       HOME=str(home), PATH=f"{tools}{os.pathsep}{os.environ['PATH']}",
                       VAPOR_VERSION=f"v{version}" if cli_binary else "v0.6.6", VAPOR_INSTALL_DIR=str(installed),
                       TEST_INSTALL_PAYLOAD=str(payload), TEST_INSTALL_TOOLS=str(tools),
                       VAPOR_TARGET={("Darwin", "arm64"): "aarch64-apple-darwin",
                                     ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
                                     ("Linux", "aarch64"): "aarch64-unknown-linux-musl"}[(os.uname().sysname, os.uname().machine)])

    def install(expect_success=True, destination=installed):
        env = dict(environment, VAPOR_INSTALL_DIR=str(destination))
        result = subprocess.run(["sh", str(installer)], env=env, capture_output=True, text=True, timeout=30)
        assert (result.returncode == 0) == expect_success, (result.stdout, result.stderr)

    releases = home / ".local/share/vapor/versions"
    fixture_env = {"HOME": str(home), "PATH": os.environ["PATH"], "TMPDIR": str(root),
                   "XDG_CONFIG_HOME": str(home / ".config"), "XDG_STATE_HOME": str(home / ".local/state")}
    # The parts run together by default. The daemon tests run each part in its own
    # process at once: they share no state but the payload, which each builds.
    part = os.environ.get("TEST_INSTALL_PART", "all")
    assert part in ("all", "running", "blocked"), part
    fail_stage = "ln" if cli_binary else "cp"
    if part in ("all", "running"):
        sock, state = root / "daemon.sock", root / "pool.json"
        with (installed / "vapor").open("rb") as old_cli, (installed / "vapord").open("rb") as old_daemon:
            original_inodes = {"vapor": os.fstat(old_cli.fileno()).st_ino,
                               "vapord": os.fstat(old_daemon.fileno()).st_ino}
            original_bytes = {"vapor": old_cli.read(), "vapord": old_daemon.read()}
            daemon = subprocess.Popen([str(installed / "vapord"), "--socket", str(sock),
                                       "--state", str(state),
                                       "--probe-interval-secs", "0"],
                                      stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=fixture_env)
            try:
                ready = queue.Queue()
                threading.Thread(target=lambda: ready.put(daemon.stderr.readline()), daemon=True).start()
                assert "listening on unix://" in ready.get(timeout=10)
                account = {"id": "claude:fixture", "label": "Installer fixture", "provider": "claude",
                           "pinned_host": None, "config_dir": None, "readiness": "ready", "usage": None,
                           "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": True}
                request(sock, "POST", "/v1/accounts", account)
                lease = request(sock, "POST", "/v1/leases/acquire", {
                    "session_id": "fixture-session", "host_id": "fixture-host", "provider": "claude",
                    "tier": "standard", "exclude_accounts": [], "allow_model_fallback": False,
                    "allow_cross_provider": False, "has_queued_images": False, "ttl_secs": 3600})
                assert lease and lease["account_id"] == account["id"]
                snapshot = request(sock, "GET", "/v1/snapshot")
                state_bytes = state.read_bytes()

                for attempt in range(2):
                    before = {name: (installed / name).stat().st_ino for name in ("vapor", "vapord")}
                    install()
                    for name in before:
                        assert (installed / name).stat().st_ino != before[name], (name, "inode overwritten")
                        assert digest(installed / name) == digest(payload / name)
                    assert (installed / "vapor").samefile(installed / "vapord") == bool(cli_binary)
                    # Each command is a link through `current` into the release's folder.
                    for name in ("vapor", "vapord"):
                        assert os.readlink(installed / name) == str(home / ".local/share/vapor/current" / name)
                    # A reinstall of the same version gets a folder of its own.
                    switched = os.readlink(home / ".local/share/vapor/current")
                    assert switched.split("+")[0] == f"versions/{environment['VAPOR_VERSION'][1:]}", switched
                    assert (attempt == 0) == ("+" not in switched), switched
                    receipt = json.loads((home / ".config/vapor/install.json").read_text())
                    assert receipt["install_method"] == "script" and receipt["install_dir"] == str(installed), receipt
                    assert receipt["version"] == environment["VAPOR_VERSION"][1:], receipt
                    assert receipt["layout"] == "linked", receipt
                    assert not [p for p in releases.iterdir() if p.name.startswith(".")], "staging left behind"
                    if cli_binary:
                        assert not (installed / "vapor").samefile(installed / "vapor-plugin-host")
                        for name in ("vapor", "vapord"):
                            observed = subprocess.check_output([str(installed / name), "--version"], env=fixture_env, text=True, timeout=10)
                            assert observed.strip() == f"{name} {version}"
                    assert daemon.poll() is None, "installer stopped the existing daemon"
                    for name, stream in (("vapor", old_cli), ("vapord", old_daemon)):
                        assert os.fstat(stream.fileno()).st_ino == original_inodes[name]
                        stream.seek(0)
                        assert stream.read() == original_bytes[name], (name, "old inode changed")
                    live = request(sock, "GET", "/v1/snapshot")
                    assert live["leases"] == snapshot["leases"] and live["accounts"] == snapshot["accounts"]
                    assert state.read_bytes() == state_bytes, "installer modified daemon state"
                    assert {item.name for item in installed.iterdir()} == expected_names
                    # The native Trail companion must stay executable for vapor and vapord to run it.
                    assert (installed / companion).stat().st_mode & 0o777 == 0o755
                    assert digest(installed / companion) == digest(payload / companion)

                # A failed second staging copy must publish neither binary and clean only owned stages.
                current = {name: ((installed / name).stat().st_ino, digest(installed / name))
                           for name in ("vapor", "vapord")}
                if cli_binary:
                    executable(tools / "ln", "#!/bin/sh\nexit 23\n")
                else:
                    executable(payload / "vapor", "#!/bin/sh\nprintf 'must not publish\\n'\n")
                    repack()
                    # A shell cp, like curl above: a Python one started an interpreter per copy.
                    executable(tools / "cp", r'''#!/bin/sh
    source=""
    destination=""
    for argument; do source="$destination"; destination="$argument"; done
    [ "${source##*/}" = vapord ] && exit 23
    exec /bin/cp "$source" "$destination"
    ''')
                install(expect_success=False)
                assert current == {name: ((installed / name).stat().st_ino, digest(installed / name))
                                   for name in current}, "failed staging partially published an upgrade"
                assert {item.name for item in installed.iterdir()} == expected_names
                assert sentinel.read_text() == "foreign file must survive installer cleanup"
                assert daemon.poll() is None and state.read_bytes() == state_bytes
                if cli_binary:
                    # Roll back to the separate-image layout while the first process holds its lease.
                    (tools / fail_stage).unlink()
                    (payload / "vapor").unlink()
                    executable(payload / "vapor", "#!/bin/sh\nprintf 'legacy CLI\\n'\n")
                    repack()
                    environment["VAPOR_VERSION"] = "v0.6.6"
                    install()
                    assert not (installed / "vapor").samefile(installed / "vapord")
                    assert digest(installed / "vapord") == digest(shipped_daemon)
                    assert request(sock, "GET", "/v1/snapshot")["leases"] == snapshot["leases"]
                    assert state.read_bytes() == state_bytes
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                daemon.wait(timeout=10)
                daemon.stderr.close()
            assert daemon.returncode == 0

    if part in ("all", "blocked"):
        (tools / fail_stage).unlink(missing_ok=True)
        # A directory (including a symlink to one) must never turn rename into a move-inside.
        blocked = root / "blocked"
        blocked.mkdir()
        executable(blocked / "vapor", "#!/bin/sh\nprintf 'preserve me\\n'\n")
        old_hash = digest(blocked / "vapor")
        foreign = root / "foreign-directory"
        foreign.mkdir()
        (foreign / "keep").write_text("preserve directory contents")
        (blocked / "vapord").symlink_to(foreign, target_is_directory=True)
        install(expect_success=False, destination=blocked)
        assert digest(blocked / "vapor") == old_hash
        assert (blocked / "vapord").is_symlink()
        assert {item.name for item in foreign.iterdir()} == {"keep"}
        assert {item.name for item in blocked.iterdir()} == {"vapor", "vapord"}

        # A folder outside HOME keeps plain files: nothing in it leads into a home folder.
        with tempfile.TemporaryDirectory(prefix="vapor-shared-") as shared:
            shared = Path(shared).resolve()
            install(destination=shared)
            for name in ("vapor", "vapord"):
                assert not (shared / name).is_symlink() and (shared / name).is_file(), name
                assert digest(shared / name) == digest(payload / name)
            assert not [p for p in shared.iterdir() if p.name.startswith(".")], "staging left behind"
            receipt = json.loads((home / ".config/vapor/install.json").read_text())
            assert receipt["layout"] == "plain" and receipt["install_dir"] == str(shared), receipt
print(f"PASS ({part}): " + {
    "running": "atomic replacement preserves running inode + active lease/state; same-version repeat and failed staging cleanly preserve owned paths",
    "blocked": "an install over a linked directory fails and moves nothing into it; a folder outside HOME keeps plain files",
    "all": "atomic replacement preserves running inode + active lease/state; same-version repeat, failed staging, and a linked directory cleanly preserve owned paths",
}[part])
