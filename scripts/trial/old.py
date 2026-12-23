# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The two releases of an update, as files that `scripts/install.sh` can install.

`fetch` gets the public release that people have, and `pack` makes the same kind of files from the programs under test. Both
put them where `curl.py` finds them."""
import filecmp, hashlib, os, platform, shutil, subprocess, tarfile
from pathlib import Path

VERSION = "0.7.85"
PAGE = "github.com/vaportown/vapor/releases/download"
# The digests that the release page names. A file that differs is never run.
SUMS = "ddcfee2b1d777c22ae6e77cfd41dc57f9c12a9f8f88929a710fbd6c075ce1be6"
TARGET, DIGEST = {
    "Darwin-arm64": ("aarch64-apple-darwin", "b507d36fcb25f16af50af14c10b9fcd59ce6213b352f13cb6361feee9fca1b48"),
    "Linux-x86_64": ("x86_64-unknown-linux-gnu", "9673b421590b77d15c131d9c34aec210303d790c2532efcf396546f698981a16"),
    "Linux-aarch64": ("aarch64-unknown-linux-musl", "ecd54c664f4bd66b7d149c23dc1d9d07f16c06c40faa5c39d447529226b83eda"),
}[f"{platform.system()}-{platform.machine()}"]


def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def fetch(web, cache):
    """Gets the public release for this machine. `cache` keeps it for the next journey."""
    cache.mkdir(parents=True, exist_ok=True)
    to = web / PAGE / f"v{VERSION}"
    to.mkdir(parents=True)
    for name, right in ((f"vapor-v{VERSION}-{TARGET}.tar.gz", DIGEST), ("SHA256SUMS", SUMS)):
        kept = cache / f"{VERSION}-{name}"
        if not kept.exists() or digest(kept) != right:
            new = cache / f"{kept.name}.{os.getpid()}"
            subprocess.run(["/usr/bin/curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "3",
                            "-o", new, f"https://{PAGE}/v{VERSION}/{name}"], check=True)
            if digest(new) != right:
                raise SystemExit(f"{name} isn't the file that the release {VERSION} has")
            new.rename(kept)
        shutil.copy2(kept, to / name)


def one_program(folder):
    """A release holds one program under the names `vapor` and `vapord`. The builds of the tests are two."""
    return filecmp.cmp(folder / "vapor", folder / "vapord", shallow=False)


def pack(web, programs):
    """Packs the programs under test as a release, and returns their version."""
    said = subprocess.run([programs / "vapor", "--version"], capture_output=True, text=True, check=True, env={"HOME": "/nowhere"}).stdout
    version = said.split()[1]
    if not one_program(programs):
        raise SystemExit("A release holds one program under the names vapor and vapord. See scripts/stage-runtime.sh")
    name = f"vapor-v{version}-{TARGET}"
    to = web / PAGE / f"v{version}"
    to.mkdir(parents=True)
    # These archives live for a minute, so packing them tightly would only take time.
    with tarfile.open(to / f"{name}.tar.gz", "w:gz", compresslevel=1) as archive:
        for program in sorted(programs.iterdir()):
            member = archive.gettarinfo(program, f"{name}/{program.name}")
            if program.name == "vapord":
                member.type, member.linkname, member.size = tarfile.LNKTYPE, f"{name}/vapor", 0
                archive.addfile(member)
                continue
            member.type, member.size = tarfile.REGTYPE, program.stat().st_size
            with open(program, "rb") as f:
                archive.addfile(member, f)
    (to / "SHA256SUMS").write_text(f"{digest(to / f'{name}.tar.gz')}  {name}.tar.gz\n")
    return version
