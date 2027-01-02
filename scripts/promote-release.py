#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Check the published CLI prerelease. Only --publish changes the stable channel."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import runpy
import subprocess as sp
import sys
import tempfile

manifest = runpy.run_path(str(Path(__file__).with_name("release-manifest.py")))["manifest"]
REPO = "vaportown/vapor"
WORKFLOW = ".github/workflows/release.yml"
MANIFEST = "vapor-release.json"
TARGETS = ("aarch64-apple-darwin", "aarch64-unknown-linux-musl", "x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl")
TRIALS = {
    **{f"build / Build ({target})": (
        "Test work handoffs and session panes with the packaged programs",
        "Smoke-test the packaged native binaries",
        "Keep the archives for installation tests and releases",
    ) for target in TARGETS},
    "build / Install on Ubuntu, Debian, AlmaLinux, and Alpine": (),
    "build / Run the archive on ubuntu-26.04 (x86_64-unknown-linux-gnu)": (
        "Test installation and rehearse recovery on upgrades",),
    "build / Verify Vapor.app with the Mac archive (aarch64-apple-darwin)": (),
    "Run the signed Mac archive": ("Check who signed the programs", "Test installation and rehearse recovery on upgrades"),
    "Sign the release manifest": ("Upload the signed manifest",),
    "Publish GitHub Release": ("Attest build provenance for the archives", "Publish it as a prerelease"),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def version(tag):
    require(re.fullmatch(r"v(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}", tag, re.ASCII), "Use a CLI tag such as v0.8.28")
    return tuple(map(int, tag[1:].split(".")))


def archives(tag):
    return {f"{product}-{tag}-{target}.tar.gz" for product in ("vapor", "vapor-field") for target in TARGETS}


def url(tag, name):
    return f"https://github.com/{REPO}/releases/download/{tag}/{name}"


def run(*args):
    return sp.check_output(args, timeout=120)


def api(path, *fields):
    return json.loads(run("gh", "api", "--hostname", "github.com", f"repos/{REPO}/{path}", *fields))


def source(commit, path):
    return run("gh", "api", "--hostname", "github.com", "-H", "Accept: application/vnd.github.raw+json",
               f"repos/{REPO}/contents/{path}?ref={commit}").decode()


def get(address, limit):
    return run("curl", "-qfsSL", "--max-time", "90", "--max-filesize", str(limit),
               "--proto", "=https", "--proto-redir", "=https", "-H", "DNT: 1", "-H", "Sec-GPC: 1", address)


def candidate(release, tag, previous):
    require(version(tag) > version(previous), "The CLI version must advance from the specified stable version")
    require(release["tag_name"] == tag and release["immutable"] is True and release["draft"] is False
            and release["prerelease"] is True, f"{tag} must be an immutable, published prerelease")


def trials(jobs, commit):
    for name, steps in TRIALS.items():
        matches = [j for j in jobs if j["name"] == name]
        require(len(matches) == 1 and matches[0]["head_sha"] == commit and matches[0]["conclusion"] == "success",
                f"Missing successful release job on this commit: {name}")
        for step in steps:
            verdicts = [s["conclusion"] for s in matches[0]["steps"] if s["name"] == step]
            require(verdicts == ["success"], f"{name} did not pass: {step}")


def policy(doc, channel, expected, tag):
    rollout, blocked = doc["rolloutPercent"], doc["blocked"]
    require(doc["product"] == "vapor" and doc["channel"] == channel and isinstance(blocked, list)
            and type(rollout) is int and 1 <= rollout <= 100, f"Check the {channel} rollout")
    # Version::parse accepts a tag and ignores build metadata.
    for entry in blocked:
        require(isinstance(entry, str) and entry.strip().removeprefix("v").partition("+")[0] != tag[1:],
                f"Check the {channel} withdrawal list")
    latest = doc["latest"]
    require(latest and latest["tag"] == expected and latest["version"] == expected[1:]
            and latest["manifestUrl"] == url(expected, MANIFEST), f"Expected {expected} on {channel}")


def snapshot(args):
    tag, commit = args.tag, args.commit
    release = api("releases/tags/" + tag)
    candidate(release, tag, args.from_tag)
    require(api("commits/refs/tags/" + tag)["sha"] == commit, "The tag names a different commit")
    require(api(f"compare/{commit}...main")["merge_base_commit"]["sha"] == commit, "Release is outside main")
    checks = api("actions/workflows/ci.yml/runs?branch=main&event=push&head_sha=" + commit)["workflow_runs"]
    require(checks and checks[0]["head_sha"] == commit and checks[0]["conclusion"] == "success",
            "The CI run on main needs to pass")
    workflow = api(f"actions/runs/{args.run}")
    require(workflow["id"] == args.run and workflow["head_sha"] == commit and workflow["head_branch"] == tag
            and workflow["repository"]["full_name"] == REPO and workflow["event"] == "push"
            and workflow["path"] == WORKFLOW and workflow["status"] == "completed"
            and workflow["conclusion"] == "success", "Expected a successful release of this tag and commit")
    jobs = api(f"actions/runs/{args.run}/jobs?per_page=100")
    require(jobs["total_count"] == len(jobs["jobs"]), "Incomplete release job list")
    trials(jobs["jobs"], commit)
    require(f'STABLE = "{args.from_tag[1:]}"' in source(commit, "scripts/trial/old.py").splitlines(),
            "Rehearse recovery from the current stable release before promoting")
    assets = {a["name"]: (a["id"], a["size"], a["digest"]) for a in release["assets"] if a["state"] == "uploaded"}
    require(len(assets) == len(release["assets"]) and set(assets) == archives(tag) | {"SHA256SUMS", MANIFEST, MANIFEST + ".sig"},
            "Expected four runtime archives, four Field archives, checksums, and a signed manifest")
    for channel, expected in (("stable", args.from_tag), ("beta", tag)):
        address = f"https://vapor.town/api/update/check?product=vapor&channel={channel}"
        policy(json.loads(get(address, 1 << 20)), channel, expected, tag)
    # The website can still have a cached release. Compare GitHub too.
    require(api("releases/latest")["tag_name"] == args.from_tag, "The stable GitHub release changed")
    recent = api("releases?per_page=100")
    require(any(r["id"] == release["id"] for r in recent), "Candidate absent from recent GitHub releases")
    for other in recent:
        name = other["tag_name"]
        if not other["draft"] and re.fullmatch(r"v\d+\.\d+\.\d+", name):
            require(version(name) <= version(tag), f"Found a newer CLI release: {name}")
    return dict(id=release["id"], head=commit, assets=assets, attempt=workflow["run_attempt"])


def contents(folder, tag):
    raw = (folder / MANIFEST).read_bytes()
    data = json.loads(raw)
    expected = manifest(tag, REPO, folder, data["publishedAt"])
    require(data == expected and len(expected["artifacts"]) == len(TARGETS), "The signed manifest differs from the four release archives")
    sums = {name: hashlib.sha256((folder / name).read_bytes()).hexdigest() for name in archives(tag)}
    lines = (folder / "SHA256SUMS").read_text().splitlines()
    require(sorted(lines) == sorted(f"{digest}  {name}" for name, digest in sums.items()), "Release checksums differ")
    return sums


def updater_keys(source):
    # Never discard an unknown key. With a mixed ring the updater requires both signatures.
    code = "\n".join(line for line in source.splitlines() if not line.lstrip().startswith("//"))
    ring = re.fullmatch(r"\s*pub const RELEASE_KEYS: &\[&str\] = &\[([^\]]+)\];\s*", code)
    require(ring, "Expected one release key ring")
    keys = []
    for item in ring[1].strip().removesuffix(",").split(","):
        match = re.fullmatch(r'"(?:ed25519:)?([A-Za-z0-9+/]{43}=)"', item.strip())
        require(match, "The promotion check supports only an Ed25519 release key ring")
        key = base64.b64decode(match[1], validate=True)
        require(base64.b64encode(key).decode() == match[1], "Noncanonical public key")
        keys.append(key)
    return keys


def verify_signature(folder, keys):
    # Only the updater's public keys reach this command. OpenSSL 3 verifies the original bytes.
    encoded = (folder / (MANIFEST + ".sig")).read_bytes().strip()
    signature = base64.b64decode(encoded, validate=True)
    require(len(signature) == 64, "Wrong signature length")
    (folder / "signature").write_bytes(signature)
    for key in updater_keys(keys):
        public = folder / "public.der"
        public.write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
        if sp.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER", "-inkey", public,
                   "-in", folder / MANIFEST, "-sigfile", folder / "signature"], capture_output=True, timeout=15).returncode == 0:
            return
    raise ValueError("The updater's release keys did not verify the manifest. Use OpenSSL 3")


def provenance(records, sums, number, attempt):
    # The release attests all eight subjects together. Attribute them to this exact run.
    for record in records:
        statement = record["verificationResult"]["statement"]
        invocation = statement["predicate"]["runDetails"]["metadata"]["invocationId"]
        subjects = statement["subject"]
        if (invocation == f"https://github.com/{REPO}/actions/runs/{number}/attempts/{attempt}"
                and len(subjects) == len(sums) and {s["name"]: s["digest"]["sha256"] for s in subjects} == sums):
            return
    raise ValueError("No verified attestation covers all eight archives in this release attempt")


def packages(args, state):
    with tempfile.TemporaryDirectory(prefix="vapor-promotion-") as work:
        folder = Path(work)
        for name, (_, size, digest) in sorted(state["assets"].items()):
            require(0 < size <= (64 << 20), f"Unexpected size for {name}")
            body = get(url(args.tag, name), size)
            require(len(body) == size and "sha256:" + hashlib.sha256(body).hexdigest() == digest, f"Download differs: {name}")
            (folder / name).write_bytes(body)
        for ref in (args.from_tag, args.commit):
            verify_signature(folder, source(ref, "crates/vapor-update/src/keys.rs"))
        sums = contents(folder, args.tag)
        path = folder / f"vapor-{args.tag}-{TARGETS[0]}.tar.gz"
        records = run("gh", "attestation", "verify", path, "--repo", REPO,
                      "--source-digest", args.commit, "--source-ref", "refs/tags/" + args.tag,
                      "--signer-workflow", REPO + "/" + WORKFLOW, "--deny-self-hosted-runners", "--format", "json")
        provenance(json.loads(records), sums, args.run, state["attempt"])


def publish(number, tag):
    # Address the reviewed release ID once. Do not retry an uncertain write.
    print(f"Changing release {number}. If interrupted, inspect {tag} and Latest before running again.", flush=True)
    result = api(f"releases/{number}", "--method", "PATCH", "-F", "prerelease=false", "-f", "make_latest=true")
    require(result["id"] == number and result["tag_name"] == tag and result["prerelease"] is False
            and api("releases/latest")["id"] == number, "Read back GitHub Latest before continuing")
    print(f"GitHub Latest is {tag}. Check the stable update response after the site cache refreshes.")


def promote(args):
    state = snapshot(args)
    packages(args, state)
    print(f"{args.tag} passed artifact, policy, and upgrade checks from {args.from_tag}.")
    if args.publish:
        require(state == snapshot(args), "Release changed during verification")
        publish(state["id"], args.tag)
    else:
        print("Dry run. The stable channel has not changed.")


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("tag")
    parser.add_argument("--commit", required=True, help="full reviewed commit on main")
    parser.add_argument("--run", required=True, type=int, help="Release workflow run ID")
    parser.add_argument("--from-tag", required=True, help="current stable CLI tag")
    parser.add_argument("--publish", action="store_true", help="repeat the checks and make this release Latest")
    args = parser.parse_args(argv)
    if not re.fullmatch("[0-9a-f]{40}", args.commit) or args.run <= 0:
        parser.error("Provide the full commit and a positive workflow run ID")
    version(args.tag)
    version(args.from_tag)
    return args


if __name__ == "__main__":
    try:
        promote(arguments(sys.argv[1:]))
    except (ValueError, TypeError, KeyError, OSError, sp.SubprocessError) as error:
        sys.exit(f"Could not confirm promotion: {error}")
