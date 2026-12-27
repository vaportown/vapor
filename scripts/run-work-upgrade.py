# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

r"""Run one authorized upgrade with a trusted local driver.

  python3 -IB run-work-upgrade.py 7 --project "$project" --job "$job" \
    --runner test-mac --vapor /opt/bin/vapor --openssl /opt/bin/openssl \
    --key /opt/operator/runner.pem --plan /opt/operator/qualify \
    --previous /opt/builds/old.pkg --candidate /opt/builds/new.pkg \
    --image /opt/operator/guest.json

Install a reviewed copy outside the checkout. Run python3 -IB run-work-upgrade.py
from a personal terminal in the single operator account for this host. Use
a trusted Vapor CLI connected to the local daemon that owns this request.
Never give agents shell access to the operator account or access to its home,
executables, or Ed25519 key. The driver runs with that account's authority.
This adapter provides no sandbox.

Select the ID, project fingerprint, job, and runner independently from Work.
Give absolute paths to Vapor, OpenSSL 3+, a private key file for OpenSSL,
two signed build artifacts, a pinned image manifest, and an executable plan.
Keep all inputs outside worktrees. Only OpenSSL reads the key. No path, host,
or command comes from the request. Only the driver manages disposable guests.

The staged plan runs once with positional arguments JOB CLONE PREVIOUS
CANDIDATE IMAGE. The last three are read-only copies. Use a self-contained
driver with fixed trusted tools and host. Verify the manifest against the
guest image, check Gatekeeper before staging, verify both signatures, and
observe the previous and candidate artifacts in the same disposable guest.
Remove only that clone. Exit zero and write one JSON object to stdout.

  {"job":"JOB","clone":"CLONE","outcome":"passed","cleaned_up":true,
   "old_sha256":"...","new_sha256":"...","image_sha256":"...",
   "clean_guest":true,"gatekeeper":"known_developers",
   "signatures_verified":true,"in_place":true,"opened_project":true}

The image digest identifies the verified manifest. A failed test needs
only the first line's fields with outcome "failed" and confirmed cleanup.
Work receives a signed outcome and clone. The ledger under
~/.local/state/vapor/upgrade-runner keeps the report.

An interruption, a two-hour driver timeout, or a missing reply blocks
further starts. Inspect the host, the clone, and vapor work show ID.
Use ID --project HASH --job JOB --vapor PATH with
--resume-receipt to deliver the saved signed result after a lost reply or
handoff. This never starts the driver. If there is no signed result, resolve
the job in Work first. Only use --confirm-idle after verifying that the
driver has stopped and the clone is gone. The original job stays spent.
"""

import argparse
from contextlib import closing
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "Duplicate JSON field.")
    return result


def trusted_input(source, project):
    require(source.is_absolute() and not source.is_symlink(), "Use absolute input files.")
    source = source.resolve(strict=True)
    for parent in source.parents:
        require(not os.path.lexists(parent / ".git") and
                hashlib.sha256(f"dir:{parent}".encode()).hexdigest() != project,
                "Keep all operator inputs outside project folders.")
    require(source.is_file(), "Select a regular input file.")
    return source


def stage(source, target, project, key):
    source = trusted_input(source, project)
    executable = target.name == "plan"
    digest = hashlib.sha256()
    with source.open("rb") as src, target.open("xb") as dst:
        info = os.fstat(src.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_uid in (0, os.getuid())
                and not info.st_mode & 0o022 and not os.path.samestat(info, key),
                "Use trusted inputs separate from the signing key.")
        require(not executable or info.st_mode & 0o100, "Make the trusted plan executable.")
        while chunk := src.read(1024 * 1024):
            digest.update(chunk)
            dst.write(chunk)
    target.chmod(0o500 if executable else 0o400)
    return digest.hexdigest()


def observation(raw, job, clone, plan):
    require(len(raw) <= 8192, "The driver report exceeds 8 KiB.")
    report = json.loads(raw, object_pairs_hook=unique)
    require(isinstance(report, dict) and report.get("job") == job and report.get("clone") == clone
            and report.get("cleaned_up") is True and report.get("outcome") in ("passed", "failed"),
            "Check the driver result, job, clone, and cleanup.")
    fields = {"job", "clone", "outcome", "cleaned_up"}
    if report["outcome"] == "passed":
        observations = {"old_sha256": plan["from"], "new_sha256": plan["to"],
                        "image_sha256": plan["image"], "gatekeeper": "known_developers"}
        checks = {"clean_guest", "signatures_verified", "in_place", "opened_project"}
        require(all(report.get(k) == v for k, v in observations.items())
                and all(report.get(k) is True for k in checks),
                "The driver did not confirm the approved in-place upgrade.")
        fields.update(observations, checks)
    require(report.keys() == fields, "Use only the documented driver fields.")
    return report


def command(argv, cwd, env=None, timeout=30, limit=8 * 1024 * 1024):
    with tempfile.TemporaryFile(dir=cwd) as output:
        proc = subprocess.run(argv, cwd=cwd, env=env, timeout=timeout, stdin=subprocess.DEVNULL,
                              stdout=output, stderr=subprocess.DEVNULL)
        require(proc.returncode == 0, "A local command failed. Inspect the runner and Work.")
        output.seek(0)
        return output.read(limit + 1)


def run(args, db, work):
    env = dict(PATH="/usr/bin:/bin:/usr/sbin:/sbin", HOME=str(work), TMPDIR=str(work))

    def vapor(*words):
        return command([args.vapor, "work", *map(str, words)], work)

    def record(verb, *words):
        item, = json.loads(vapor(verb, args.id, *words, "--json"), object_pairs_hook=unique)["items"]
        r = item["record"]
        require(r["id"] == args.id and r["project"] == args.project, "Check the request and project.")
        return r

    def binding(u):
        return {k: u[k] for k in ("job", "owner", "proposer", "plan", "public_key", "expires")}

    def verify(r, approved, phase):
        u = r["upgrade"]
        require(u["job"] == args.job and u["phase"] == phase and binding(u) == approved,
                "The job changed. Check the request.")

    def released(r):
        # The owner may have started an unrelated action since the runner lost its reply.
        pending = r["pending"]
        return pending is None or (isinstance(pending, list) and len(pending) == 2
                                   and isinstance(pending[0], str) and pending[0] != args.job)

    def deliver(approved, report, signature):
        outcome, clone = report["outcome"], report["clone"]
        latest = record("show")
        if latest["upgrade"]["phase"] == "claimed":
            verify(latest, approved, "claimed")
            require(latest["pending"][0] == args.job, "Check the outstanding claim.")
            latest = record("receipt", latest["revision"], outcome, clone, signature)
        verify(latest, approved, {"settled": outcome})
        require(released(latest) and latest["upgrade"]["clone_id"] == clone,
                "Check the receipt response.")
        with db:
            db.execute("UPDATE runs SET state = 'done' WHERE job = ?", (args.job,))
        print(f"Upgrade {args.job} {outcome} on {clone}.")
        return 0 if outcome == "passed" else 1

    unresolved = db.execute("SELECT id, project, job, clone FROM runs WHERE state != 'done'").fetchone()
    if args.confirm_idle or args.resume_receipt:
        require(unresolved and unresolved[:3] == (args.id, args.project, args.job),
                "Choose the outstanding local job.")
        if args.resume_receipt:
            saved = db.execute("SELECT approval, report, signature FROM runs WHERE job = ?"
                               " AND state = 'reporting'", (args.job,)).fetchone()
            require(saved, "This job has no signed result.")
            approved = json.loads(saved[0])
            report = observation(saved[1], args.job, unresolved[3], approved["plan"])
            return deliver(approved, report, saved[2])
        r = record("show")
        u = r["upgrade"]
        require(released(r) and
                (u["job"] != args.job or u["phase"] not in ("authorized", "claimed")),
                "Resolve the original approval in Work first.")
        with db:
            db.execute("UPDATE runs SET state = 'done' WHERE job = ?", (args.job,))
        print("Released the host. The original job stays spent.")
        return 0
    if unresolved:
        raise RuntimeError(f"Inspect request {unresolved[0]}, job {unresolved[2]}, clone {unresolved[3]}.")
    require(not db.execute("SELECT 1 FROM runs WHERE job = ?", (args.job,)).fetchone(),
            "This host already recorded the job.")
    current = record("show")
    approval = current["upgrade"]
    require(approval["phase"] == "authorized" and approval["job"] == args.job and
            approval["plan"]["runner"] == args.runner and time.time() < approval["expires"],
            "Check the job, runner, and start window.")
    args.key = trusted_input(args.key, args.project)
    key = args.key.lstat()
    require(stat.S_ISREG(key.st_mode) and key.st_uid == os.getuid() and not key.st_mode & 0o077,
            "Use a private Ed25519 key file owned by the operator.")
    public = command([args.openssl, "pkey", "-in", args.key, "-pubout", "-outform", "DER"], work, env)
    require(public == bytes.fromhex("302a300506032b6570032100" + approval["public_key"]),
            "Select the authorized Ed25519 key.")
    inputs = {"from": args.previous, "to": args.candidate, "image": args.image, "plan": args.plan}
    plan = {"runner": args.runner}
    for name, source in inputs.items():
        plan[name] = stage(source, work / name, args.project, key)
    require(plan == approval["plan"] and plan["from"] != plan["to"],
            "The staged artifacts, manifest, or driver differ from the approval.")

    # The original owner stays in the signed data across a mission transfer. [work.request]
    approved = binding({**approval, "plan": plan})

    def sign(kind, *result):
        message = vapor("statement", args.id, kind, *result)
        expected = [f"vapor.work.upgrade.{kind}.v1", args.id, args.project,
                    *approved.values(), result or None]
        require(message == json.dumps(expected, ensure_ascii=False, separators=(",", ":")).encode(),
                "The runner statement differs from the approval.")
        path = work / kind
        with path.open("xb") as out:
            out.write(message)
        signed = command([args.openssl, "pkeyutl", "-sign", "-rawin", "-inkey", args.key,
                          "-in", path], work, env)
        require(len(signed) == 64, "OpenSSL did not produce an Ed25519 signature.")
        return signed.hex()

    clone = "vapor-" + secrets.token_hex(10)
    signature = sign("claim")
    require(time.time() < approval["expires"], "The approval expired while staging the inputs.")
    # Commit intent before sending anything that can spend the approval.
    with db:
        db.execute("INSERT INTO runs (id, project, job, clone, state, approval)"
                   " VALUES (?, ?, ?, ?, 'claiming', ?)",
                   (args.id, args.project, args.job, clone, json.dumps(approved)))
    claimed = record("claim", current["revision"], signature)
    verify(claimed, approved, "claimed")
    require(claimed["revision"] == current["revision"] + 1 and claimed["pending"][0] == args.job,
            "Check the claim response.")
    with db:
        db.execute("UPDATE runs SET state = 'running' WHERE job = ?", (args.job,))
    raw = command([work / "plan", args.job, clone, work / "from", work / "to", work / "image"],
                  work, env, timeout=7200, limit=8192)
    report = observation(raw, args.job, clone, plan)
    signature = sign("receipt", report["outcome"], clone)
    with db:
        db.execute("UPDATE runs SET state = 'reporting', report = ?, signature = ? WHERE job = ?",
                   (json.dumps(report), signature, args.job))
    return deliver(approved, report, signature)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("id", type=int)
    for name in ("project", "job", "vapor"):
        parser.add_argument("--" + name, required=True, type=Path if name == "vapor" else str)
    recovery = parser.add_mutually_exclusive_group()
    recovery.add_argument("--confirm-idle", action="store_true")
    recovery.add_argument("--resume-receipt", action="store_true")
    parser.add_argument("--runner")
    paths = ("openssl", "key", "previous", "candidate", "image", "plan")
    for name in paths:
        parser.add_argument("--" + name, type=Path)
    args = parser.parse_args()
    require(args.id > 0 and re.fullmatch("[0-9a-f]{32}", args.job)
            and re.fullmatch("[0-9a-f]{64}", args.project) and args.vapor.is_absolute(),
            "Give a request ID, project digest, job ID, and absolute Vapor path.")
    if not args.confirm_idle and not args.resume_receipt:
        require(re.fullmatch("[a-z0-9][a-z0-9._-]{0,79}", args.runner or "")
                and all(getattr(args, k) and getattr(args, k).is_absolute() for k in paths),
                "Give the runner name and absolute paths for all inputs. See --help.")
    require(not any(k.startswith("VAPOR_SESSION_") or k in
                    ("VAPOR_AUTH_TOKEN", "VAPOR_ACCOUNT_ID", "VAPOR_TASK_ID") for k in os.environ),
            "Use a personal terminal outside Vapor sessions.")
    endpoint = os.environ.get("VAPOR_DAEMON_URL", "").rstrip("/")
    require(endpoint in ("", "http://127.0.0.1:7845") or endpoint.startswith("unix:///"),
            "Use the local Vapor daemon.")
    os.umask(0o077)
    root = Path.home() / ".local/state/vapor/upgrade-runner"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = root.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
            "Use an operator-only ledger directory.")
    with (root / "host.lock").open("ab") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with closing(sqlite3.connect(root / "runs.db", timeout=0)) as db:
            db.execute("PRAGMA synchronous = FULL")
            db.execute("PRAGMA fullfsync = ON")
            db.execute("CREATE TABLE IF NOT EXISTS runs (id INTEGER, project TEXT, job TEXT PRIMARY KEY,"
                       " clone TEXT, state TEXT, approval TEXT, report TEXT, signature TEXT)")
            db.execute("CREATE UNIQUE INDEX IF NOT EXISTS busy ON runs ((1)) WHERE state != 'done'")
            with tempfile.TemporaryDirectory(dir=root) as staged:
                return run(args, db, Path(staged))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except RuntimeError as error:
        sys.exit(str(error))
    except BlockingIOError:
        sys.exit("Another operator has this host locked.")
    except (OSError, ValueError, TypeError, IndexError, KeyError, sqlite3.Error,
            subprocess.SubprocessError, KeyboardInterrupt):
        sys.exit("Upgrade interrupted. Inspect the local runner and Work before taking action.")
