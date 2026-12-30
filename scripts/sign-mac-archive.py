#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Sign the Mac programs in a release archive with Vapor's Developer ID.

macOS holds a background job to the signature of the program that it starts. The linker's
signature fits one exact file, so macOS can refuse the first start after an update. A Developer
ID signature names the program and its team, so every later version fits too.

Nothing from the archive runs here, and everything else in it stays as it is.
"""
import argparse
import base64
import contextlib
import io
import os
from pathlib import Path
import re
import secrets
import shlex
import subprocess
import tarfile
import tempfile
import time

TEAM = "8AAP53VTW3"
# macOS recognizes an updated program by this name and the team. Never change one.
PROGRAMS = {"vapor": "town.vapor.vapor", "vapor-plugin-host": "town.vapor.vapor-plugin-host"}
# Apple issued the certificate, and it is one for a Developer ID application.
ISSUER = ("anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] "
          "and certificate leaf[field.1.2.840.113635.100.6.1.13]")
CREDENTIALS = ("APPLE_DEVELOPER_ID_P12_BASE64", "APPLE_DEVELOPER_ID_P12_PASSWORD")


def run(*command):
    """Return what a command prints. Its arguments can hold a password, so an error leaves them out."""
    name = " ".join(command[:2])
    try:
        result = subprocess.run(command, stdout=subprocess.PIPE, text=True, timeout=90)
    except subprocess.TimeoutExpired:
        raise SystemExit(f"{name} took too long.") from None
    if result.returncode:
        raise SystemExit(f"{name} failed with exit code {result.returncode}.")
    return result.stdout


@contextlib.contextmanager
def signing_identity(certificate, password):
    """Hold the certificate in a keychain of its own, and yield its fingerprint."""
    search = ("security", "list-keychains", "-d", "user")
    before = shlex.split(run(*search))
    with tempfile.TemporaryDirectory(prefix="vapor-signing-") as private:
        p12 = Path(private, "identity.p12")
        p12.write_bytes(base64.b64decode(certificate))
        keychain = str(Path(private, "signing.keychain-db"))
        secret = secrets.token_urlsafe(32)
        run("security", "create-keychain", "-p", secret, keychain)
        try:
            run("security", "set-keychain-settings", "-lut", "3600", keychain)
            run("security", "unlock-keychain", "-p", secret, keychain)
            run("security", "import", str(p12), "-f", "pkcs12", "-P", password,
                "-T", "/usr/bin/codesign", "-k", keychain)
            p12.unlink()
            # Without this, macOS asks a person whether codesign may use the key.
            run("security", "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:",
                "-s", "-k", secret, keychain)
            # codesign finds an identity only in a keychain on this list.
            run(*search, "-s", keychain, *before)
            valid = run("security", "find-identity", "-v", "-p", "codesigning", keychain)
            found = set(re.findall(rf'([0-9A-F]{{40}}) "Developer ID Application: [^"]+ \({TEAM}\)"', valid))
            if len(found) != 1:
                raise SystemExit(f"Expected one valid Developer ID Application certificate of team {TEAM}, "
                                 f"and found {len(found)}.")
            yield found.pop()
        finally:
            # This also takes it off the list.
            run("security", "delete-keychain", keychain)


def verify(path, name):
    """Check the signature the way macOS does for a background job: by its name, issuer, and team."""
    requirement = f'identifier "{name}" and {ISSUER} and certificate leaf[subject.OU] = "{TEAM}"'
    run("codesign", "--verify", "--strict", f"-R={requirement}", str(path))
    print(f"{path.name} has the Developer ID signature of {name}.")


def sign(path, name, identity):
    # Apple silicon loads pages of 16 KiB. An older codesign hashes each 4 KiB, which needs more room.
    # The timestamp keeps the signature valid after the certificate expires. Apple's server for it
    # sometimes doesn't answer.
    for wait in (5, 20, 60, None):
        try:
            run("codesign", "--force", "--timestamp", "--pagesize", "16384",
                "--identifier", name, "--sign", identity, str(path))
            break
        except SystemExit:
            if wait is None:
                raise
            print(f"Trying again in {wait} seconds.", flush=True)
            time.sleep(wait)
    verify(path, name)


def each_program(archive, action):
    """Run `action` on a copy of each program, and return their contents after it."""
    folder = archive.name.removesuffix(".tar.gz")
    after = {}
    with tarfile.open(archive) as package, tempfile.TemporaryDirectory(prefix="vapor-programs-") as copies:
        for program, name in PROGRAMS.items():
            found = [member for member in package if member.name == f"{folder}/{program}"]
            if len(found) != 1 or not found[0].isfile():
                raise SystemExit(f"Expected one regular file {folder}/{program} in {archive.name}.")
            path = Path(copies, program)
            path.write_bytes(package.extractfile(found[0]).read())
            action(path, name)
            after[found[0].name] = path.read_bytes()
    return after


def replace(archive, programs):
    """Write the archive again with other contents for `programs`."""
    fresh = archive.with_name(archive.name + ".signed")
    with tarfile.open(archive) as before, tarfile.open(fresh, "w:gz", format=tarfile.GNU_FORMAT) as after:
        for member in before:
            if not member.isfile():  # vapord is a link to vapor.
                after.addfile(member)
                continue
            data = programs.get(member.name) or before.extractfile(member).read()
            member.size = len(data)
            after.addfile(member, io.BytesIO(data))
    fresh.replace(archive)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--verify", action="store_true", help="only check the signatures")
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()
    if args.verify:
        each_program(args.archive, verify)
        return
    # Take the credentials out of the environment, so no other program gets them.
    certificate, password = (os.environ.pop(name, "") for name in CREDENTIALS)
    if not certificate or not password:
        raise SystemExit(f"Set {' and '.join(CREDENTIALS)}.")
    with signing_identity(certificate, password) as identity:
        signed = each_program(args.archive, lambda path, name: sign(path, name, identity))
    replace(args.archive, signed)


if __name__ == "__main__":
    main()
