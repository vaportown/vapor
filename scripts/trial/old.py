# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The two releases of an update, as files that `scripts/install.sh` can install.

`fetch` gets a public release that people have, and `pack` makes the same kind of files from the programs under test. Both
put them where `curl.py` finds them."""
import filecmp, hashlib, os, platform, shutil, subprocess, tarfile
from pathlib import Path

PAGE = "github.com/vaportown/vapor/releases/download"
TARGET = {"Darwin-arm64": "aarch64-apple-darwin", "Linux-x86_64": "x86_64-unknown-linux-gnu",
          "Linux-aarch64": "aarch64-unknown-linux-musl"}[f"{platform.system()}-{platform.machine()}"]
# The digests that the release page names, of its list and of each file. A file that differs is never run.
RELEASES = {
    "0.7.85": {"SHA256SUMS": "ddcfee2b1d777c22ae6e77cfd41dc57f9c12a9f8f88929a710fbd6c075ce1be6",
               "aarch64-apple-darwin": "b507d36fcb25f16af50af14c10b9fcd59ce6213b352f13cb6361feee9fca1b48",
               "x86_64-unknown-linux-gnu": "9673b421590b77d15c131d9c34aec210303d790c2532efcf396546f698981a16",
               "aarch64-unknown-linux-musl": "ecd54c664f4bd66b7d149c23dc1d9d07f16c06c40faa5c39d447529226b83eda"},
    "0.8.0": {"SHA256SUMS": "c7e7c2d4bada6d9b07201ae3fff89604d3d2e2f549a9fcfc58f371d3e5a2e09c",
              "aarch64-apple-darwin": "4137c09cf5d3579a5d9be5bf6b5240ce23f8da7846477d2331b3a4b983fc9b44",
              "x86_64-unknown-linux-gnu": "4bd20554fd847610362297742460ea5b32abf5cce1d283abf662b8e6ed46e81f",
              "aarch64-unknown-linux-musl": "cb99e16f670c43ee3412aaee9b52ca903296bbd1049b431f391d4c02a0ae6206"},
    "0.8.1": {"SHA256SUMS": "6eb465c2c7da8d6f61f6427c3d1a510db415ac2e70a87a932fd83b48ff78e2d4",
              "aarch64-apple-darwin": "09544bbd20c5e558c62a019c9385bd796dc85243df193b63e8469d3a4cff42e8",
              "x86_64-unknown-linux-gnu": "fe510679f5c3f0dc342e50bba8c49c8b271af2301fec404117ff9f21c028a76a",
              "aarch64-unknown-linux-musl": "acdf1c8d7b350648d87ce8c9f8c3417d4cf060cdc876d4fb6c5d03b6c4ee541a"},
    "0.8.2": {"SHA256SUMS": "995ecd27bf7347df3160ea0023f561ca9f64355ff985887522105c68ad00aa82",
              "aarch64-apple-darwin": "72b18c00789d7e9e5d0c92c7b5276468039d09c5b7c1ab38535e1f5ffa739e6c",
              "x86_64-unknown-linux-gnu": "ecb210c5e6dbec0cd03d5be0d0e75a6bbdb4a6a323b4f99b9583f7f6cd251715",
              "aarch64-unknown-linux-musl": "780b36f8fff1da12028b0ed1f73bb6c20f08592985484deaa3150e6c2e139ea1"},
}
# The one that most people have when the programs under test come out.
LAST = list(RELEASES)[-1]


def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def fetch(web, cache, version):
    """Gets a public release for this machine. `cache` keeps it for the next journey."""
    cache.mkdir(parents=True, exist_ok=True)
    to, digests = web / PAGE / f"v{version}", RELEASES[version]
    to.mkdir(parents=True)
    for name, right in ((f"vapor-v{version}-{TARGET}.tar.gz", digests[TARGET]), ("SHA256SUMS", digests["SHA256SUMS"])):
        kept = cache / f"{version}-{name}"
        if not kept.exists() or digest(kept) != right:
            new = cache / f"{kept.name}.{os.getpid()}"
            subprocess.run(["/usr/bin/curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "3",
                            "-o", new, f"https://{PAGE}/v{version}/{name}"], check=True)
            if digest(new) != right:
                raise SystemExit(f"{name} isn't the file that the release {version} has")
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
