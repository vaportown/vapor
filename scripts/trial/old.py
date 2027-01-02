# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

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
    "0.7.35": {"SHA256SUMS": "efa3820e34b4192a8a8dd53d51c0decb27cf0f10fe00b9183ab353bb1a2696d9",
               "aarch64-apple-darwin": "aafaa366d69c1be59686ecf83bbd251b206532fc1ccd38ccf6e0dd0a1128733a",
               "x86_64-unknown-linux-gnu": "fa743513e1b3baf61e31f80737ddc9222f350e6e9588e18e708a85523fe69ca2",
               "aarch64-unknown-linux-musl": "bf110665576dd9774548026e9f29d12a9982c00edc9123750be7810fd09fcf81"},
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
    "0.8.20": {"SHA256SUMS": "a4578d881fd0c76b46e093216168b326a7b75fcb18784058ed8c7be829164d2e",
               "aarch64-apple-darwin": "02546d699b13fad5a8e5610d18b9dacd8164b5e070d0c52cfa97af6b2be14ce8",
               "x86_64-unknown-linux-gnu": "6710b9041a9b85a06fd2b6e5a31b017de0ca3759728af61bcf40851daf2ed39a",
               "aarch64-unknown-linux-musl": "46b54f25f3077137bbd9ade8c2ce22d0646de714f9ed6da37270899cdeee5734"},
    "0.8.7": {"SHA256SUMS": "fe099004aaae4f7b0ffd3d860393cd32afb3d190c80673544efa09ce92e33ce0",
              "aarch64-apple-darwin": "96c2e44b2bd46b5fe3e25bbe9097dd82d4b40d04e992237374f5ace56835735a",
              "x86_64-unknown-linux-gnu": "db88961ad116abc15a1779042f59350af1bbcaa7aba766c9dd7d90629c4e2831",
              "aarch64-unknown-linux-musl": "c61eb369429e4148f245d0a65d3c7c24b72f7a46432a2d2317432497abbc05ca"},
    "0.8.14": {"SHA256SUMS": "92d6d606cf5e22e44c1b675a1217b7237219e18543e1a3c5f1ce7c6c482a8c9f",
               "aarch64-apple-darwin": "87b5198b73f9028575ec176e6a0dc1ab2e2dd089d7239fb964b0f76c0788fffd",
               "x86_64-unknown-linux-gnu": "704191548358c3888388705ff10729628975b209f5c4203048b865c64dd853eb",
               "aarch64-unknown-linux-musl": "aff8cba1712b4faa75709937907b43afb1dc6b2b1fcf00ee7ef1155d41d8b26f"},
    "0.8.28": {"SHA256SUMS": "185eda4ab408dba620386d0be064f3c4ee10f7544f5584aa6b3a25b0a740f320",
               "aarch64-apple-darwin": "565e6a4d6a4d34cb4f7392e1a9fd8cb618d9da1b8891138eb4823b03ac571ae1",
               "x86_64-unknown-linux-gnu": "50faaa1a25e58f31480989fd78abb15c048a7bc6e790e7a8f4fe32bbc2f84c2c",
               "aarch64-unknown-linux-musl": "3e92258b008c3a076e4b9998814775f6fd05725fc93dc004609a77f139d07b6e"},
}
# Rex can replace a release with a candidate of the same version. The updater
# requires a version increase, so keep its journeys on the earlier 0.8 release.
STABLE = "0.8.28"
LAST = "0.8.2"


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
