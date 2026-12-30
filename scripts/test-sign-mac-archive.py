#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Signing changes the two Mac programs in a release archive and nothing else.

With --certificate, sign the given archive with a throwaway certificate, the way a release signs
it with Vapor's. The Mac has to trust that certificate first, so this part runs only on a runner
that GitHub discards.
"""
import argparse
import base64
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import tarfile
import tempfile

SCRIPT = Path(__file__).resolve().with_name("sign-mac-archive.py")
spec = importlib.util.spec_from_file_location("signing", SCRIPT)
signing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(signing)

FOLDER = "vapor-v1.2.3-aarch64-apple-darwin"
PLUGINS = f"{FOLDER}/vapor-plugin-host"


def refused(action, *arguments):
    try:
        action(*arguments)
    except SystemExit as error:
        return str(error)
    raise AssertionError(f"{action.__name__} accepted {arguments}")


def listing(archive):
    with tarfile.open(archive) as package:
        return [(m.name, m.type, m.linkname, m.mode, m.uid, m.gid, m.uname, m.gname, m.mtime,
                 package.extractfile(m).read() if m.isfile() else None) for m in package]


def write(archive, change=lambda members: members):
    """A small release archive, with its members in the order that a release has."""
    members = [(f"{FOLDER}/{name}", mode, link, data) for name, mode, link, data in (
        ("vapor", 0o755, "", b"runtime"), ("vapord", 0o755, f"{FOLDER}/vapor", b""),
        ("vapor-plugin-host", 0o755, "", b"plugin host"), ("vapor-trail-1.2.3", 0o755, "", b"reader"),
        ("LICENSE", 0o644, "", b"license"), ("SOURCE_COMMIT", 0o644, "", b"0" * 40),
    )]
    with tarfile.open(archive, "w:gz", format=tarfile.GNU_FORMAT) as package:
        for name, mode, link, data in change(members):
            member = tarfile.TarInfo(name)
            member.mode, member.size, member.mtime = mode, len(data), 1767225600
            member.uid, member.gid, member.uname, member.gname = 501, 20, "runner", "staff"
            if link:
                member.type, member.linkname = tarfile.LNKTYPE, link
            package.addfile(member, io.BytesIO(data))


def check_archive(root):
    archive = root / f"{FOLDER}.tar.gz"

    def sign(path, name):
        path.write_bytes(path.read_bytes() + b" signed as " + name.encode())

    write(archive)
    before = listing(archive)
    signing.replace(archive, signing.each_program(archive, sign))
    expected = {f"{FOLDER}/vapor": b"runtime signed as town.vapor.vapor",
                PLUGINS: b"plugin host signed as town.vapor.vapor-plugin-host"}
    assert listing(archive) == [(*rest, expected.get(rest[0], data)) for *rest, data in before]
    assert [item.name for item in root.iterdir()] == [archive.name]

    for change in (
        lambda members: [m for m in members if m[0] != PLUGINS],
        lambda members: [*members, members[2]],
        lambda members: [(n, mode, f"{FOLDER}/vapor" if n == PLUGINS else link, b"" if n == PLUGINS else data)
                         for n, mode, link, data in members],
    ):
        write(archive, change)
        original = archive.read_bytes()
        assert PLUGINS in refused(signing.each_program, archive, sign)
        assert archive.read_bytes() == original


def check_credentials(root):
    """A release that lacks one of them stops, without printing the other."""
    archive = root / f"{FOLDER}.tar.gz"
    write(archive)
    original = archive.read_bytes()
    for name in signing.CREDENTIALS:
        result = subprocess.run([sys.executable, "-I", SCRIPT, archive], capture_output=True, text=True,
                                env={"PATH": os.environ["PATH"], name: "private value"})
        assert result.returncode and " and ".join(signing.CREDENTIALS) in result.stderr, result
        assert "private value" not in result.stdout + result.stderr
        assert archive.read_bytes() == original


def rehearse(archive):
    if sys.platform != "darwin" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This changes which certificates the Mac trusts, so it runs only on a GitHub-hosted Mac.")

    def openssl(*arguments):
        subprocess.run(["/usr/bin/openssl", *arguments], check=True, stderr=subprocess.DEVNULL)

    def release(*arguments, password):
        """Run the script as the release does, with this certificate in place of Apple's."""
        os.environ.update(zip(signing.CREDENTIALS, (certificate, password)))
        sys.argv = [str(SCRIPT), *arguments, str(archive)]
        try:
            signing.main()
        finally:
            for name in signing.CREDENTIALS:
                os.environ.pop(name, None)

    def keychains():
        return subprocess.check_output(["security", "list-keychains", "-d", "user"], text=True)

    with tempfile.TemporaryDirectory(prefix="vapor-throwaway-") as temporary:
        key, public, p12 = (Path(temporary, name) for name in ("key.pem", "certificate.pem", "identity.p12"))
        password = secrets.token_urlsafe(24)
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-keyout", key, "-out", public,
                "-subj", f"/CN=Developer ID Application: Throwaway ({signing.TEAM})/OU={signing.TEAM}",
                "-addext", "keyUsage=critical,digitalSignature", "-addext", "extendedKeyUsage=critical,codeSigning")
        openssl("pkcs12", "-export", "-inkey", key, "-in", public, "-out", p12, "-passout", f"pass:{password}")
        certificate = base64.b64encode(p12.read_bytes()).decode()
        fingerprint = hashlib.sha1(ssl.PEM_cert_to_DER_cert(public.read_text())).hexdigest()
        before = keychains()

        # Nobody trusts this certificate yet, so it is no identity to sign with.
        assert "found 0" in refused(lambda: release(password=password))
        subprocess.run(["sudo", "security", "add-trusted-cert", "-d", "-r", "trustRoot", "-p", "codeSign",
                        "-k", "/Library/Keychains/System.keychain", public], check=True)
        assert refused(lambda: release(password="another password")).startswith("security import failed")

        # Apple didn't issue it. The name and the team in the requirement stay the release's.
        apple, signing.ISSUER = signing.ISSUER, f'certificate leaf = H"{fingerprint}"'
        refused(lambda: release("--verify", password=password))
        unsigned = listing(archive)
        release(password=password)
        release("--verify", password=password)
        assert keychains() == before, "the list of keychains changed"
        issuer, signing.ISSUER = signing.ISSUER, apple
        refused(lambda: release("--verify", password=password))
        signing.ISSUER = issuer

    signed = listing(archive)
    changed = {old[0] for old, new in zip(unsigned, signed, strict=True) if old != new}
    folder = archive.name.removesuffix(".tar.gz")
    assert changed == {f"{folder}/{program}" for program in signing.PROGRAMS}, changed
    assert [member[:-1] for member in unsigned] == [member[:-1] for member in signed]
    with tempfile.TemporaryDirectory(prefix="vapor-signed-") as temporary:
        with tarfile.open(archive) as package:
            package.extractall(temporary, filter="data")
        programs = Path(temporary, folder)
        assert (programs / "vapor").samefile(programs / "vapord")
        refused(signing.verify, programs / "vapor", signing.PROGRAMS["vapor-plugin-host"])
        for program in ("vapor", "vapord"):
            print(subprocess.check_output([programs / program, "--version"], text=True, timeout=30).strip())
        for program in signing.PROGRAMS:
            subprocess.run(["codesign", "-dvv", programs / program], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--certificate", type=Path, metavar="ARCHIVE")
    args = parser.parse_args()
    if args.certificate:
        rehearse(args.certificate)
    else:
        with tempfile.TemporaryDirectory(prefix="vapor-signing-test-") as folder:
            check_archive(Path(folder))
            check_credentials(Path(folder))
