#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Sync binary size ceilings in budgets.json from a GitHub Actions CI run."""

from __future__ import annotations

import argparse
from datetime import datetime
import json
import math
import re
import subprocess
import sys
from pathlib import Path

FAST_METRICS = (
    "vapor_bin_mb",
    "vapord_bin_mb",
    "runtime_image_mb",
    "installed_executables_mb",
)
FAST_RELEASE_JOB = "Fast (Linux release budgets & host qualification)"

RELEASE_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
)

PERF_METRIC_RE = re.compile(r"PERF_METRIC\s+([a-z0-9_]+)=([0-9]+(?:\.[0-9]+)?)")
TRAIL_SIZE_RE = re.compile(
    r"(?P<target>" + "|".join(re.escape(t) for t in RELEASE_TARGETS)
    + r"):\s+vapor-trail-[\w.-]+\s+(?P<size>[0-9,]+)\s+bytes"
)
ARCHIVE_SIZE_RE = re.compile(
    r"(?P<target>"
    + "|".join(re.escape(t) for t in RELEASE_TARGETS)
    + r"):\s+runtime\s+(?P<image>[0-9,]+)\s+bytes,\s+Vapor native executables\s+(?P<total>[0-9,]+)\s+bytes"
)
# Actions can put a UTF-8 byte order mark before the first timestamp of
# each log segment, including in the middle of a downloaded job log.
SIZE_REPORT_RE = re.compile(r"^\ufeff?(?:[0-9T:.-]+Z )?VAPOR_SIZE_V1 (.*)$", re.MULTILINE)


def parse_size_reports(log_text: str) -> list[dict]:
    """Use only complete, internally consistent observations for comparisons."""
    reports = []
    for raw in SIZE_REPORT_RE.findall(log_text):
        row = json.loads(raw)
        if (set(row) != {"build", "target", "mode", "sha", "observed_at", "size_failure_at", "metrics"}
                or row["mode"] not in ("standard", "official") or row["target"] not in RELEASE_TARGETS
                or not re.fullmatch("[0-9a-f]{40}", row["sha"])):
            raise ValueError("invalid size report identity")
        expected = {"workspace": FAST_METRICS,
                    "archive": ("imageMiB", "executablesMiB", "trailExecutableMiB")}
        if row["build"] not in expected or set(row["metrics"]) != set(expected[row["build"]]):
            raise ValueError("unexpected size metrics")
        datetime.strptime(row["observed_at"], "%Y-%m-%dT%H:%M:%S.%fZ")
        over = False
        for metric in row["metrics"].values():
            size, limit, delta = metric["bytes"], metric["limit_bytes"], metric["delta_bytes"]
            if (set(metric) != {"bytes", "limit_bytes", "delta_bytes"}
                    or any(type(n) is not int for n in (size, limit, delta))
                    or min(size, limit) <= 0 or size - limit != delta):
                raise ValueError("invalid byte count or delta")
            over |= delta > 0
        if row["size_failure_at"] != (row["observed_at"] if over else None):
            raise ValueError("inconsistent size failure timestamp")
        reports.append(row)
    return reports


def ceil_mib(value_mib: float, headroom_mib: float = 0.05, step_mib: float = 0.25) -> float:
    """Round value_mib + headroom_mib up to the next multiple of step_mib."""
    if not math.isfinite(value_mib) or value_mib < 0:
        raise ValueError(f"value_mib must be finite and non-negative, got {value_mib!r}")
    if not math.isfinite(headroom_mib) or headroom_mib < 0:
        raise ValueError(f"headroom_mib must be finite and non-negative, got {headroom_mib!r}")
    if not math.isfinite(step_mib) or step_mib <= 0:
        raise ValueError(f"step_mib must be finite and positive, got {step_mib!r}")
    raw = value_mib + headroom_mib
    steps = math.ceil(raw / step_mib - 1e-12)
    return round(steps * step_mib, 3)


def parse_fast_log(log_text: str) -> dict[str, float]:
    """Extract Fast (Linux) binary size metrics (in MiB) from a job log."""
    found: dict[str, float] = {}
    for match in PERF_METRIC_RE.finditer(log_text):
        key = match.group(1)
        if key in FAST_METRICS:
            found[key] = float(match.group(2))
    return found


def parse_archive_log(log_text: str) -> dict[str, tuple[int, int]]:
    """Extract (runtime_bytes, executables_bytes) per release target from a job log."""
    found: dict[str, tuple[int, int]] = {}
    for match in ARCHIVE_SIZE_RE.finditer(log_text):
        target = match.group("target")
        image = int(match.group("image").replace(",", ""))
        total = int(match.group("total").replace(",", ""))
        # A release candidate measures two modes. Keep the larger size for
        # each ceiling even when the official configuration is smaller.
        prior = found.get(target, (0, 0))
        found[target] = (max(image, prior[0]), max(total, prior[1]))
    return found


def parse_trail_log(log_text: str) -> dict[str, int]:
    found: dict[str, int] = {}
    for m in TRAIL_SIZE_RE.finditer(log_text):
        target = m["target"]
        found[target] = max(found.get(target, 0), int(m["size"].replace(",", "")))
    return found


def apply_measurements(
    config: dict,
    fast_metrics: dict[str, float],
    archive_sizes: dict[str, tuple[int, int]],
    *,
    trail_sizes: dict[str, int] | None = None,
    headroom_mib: float = 0.05,
    step_mib: float = 0.25,
    note_suffix: str | None = None,
    sync_all: bool = False,
) -> list[str]:
    """Update config in place and return human-readable change lines."""
    changes: list[str] = []
    budgets = config["budgets"]
    for key in FAST_METRICS:
        if key not in fast_metrics:
            continue
        actual = fast_metrics[key]
        current = float(budgets[key]["max"])
        target_max = ceil_mib(actual, headroom_mib=headroom_mib, step_mib=step_mib)
        if actual > current or (sync_all and target_max != current):
            budgets[key]["max"] = target_max
            if note_suffix:
                suffix = note_suffix.strip()
                existing = budgets[key].get("note", "").rstrip()
                budgets[key]["note"] = (
                    f"{existing} {suffix} ({actual:.6f} MiB measured)."
                    if existing
                    else f"{suffix} ({actual:.6f} MiB measured)."
                )
            changes.append(f"budgets.{key}.max: {current} -> {target_max} (measured {actual:.6f} MiB)")

    # Trail is a single ceiling across targets. A partial run can raise it,
    # but cannot establish the maximum needed to ratchet it down.
    if trail_sizes:
        largest = max(trail_sizes.values())
        actual = largest / (1024 * 1024)
        current = float(config["trailExecutableMiB"])
        limit = ceil_mib(actual, headroom_mib=headroom_mib, step_mib=step_mib)
        complete = all(target in trail_sizes for target in RELEASE_TARGETS)
        if actual > current or (sync_all and complete and limit != current):
            config["trailExecutableMiB"] = limit
            changes.append(f"trailExecutableMiB: {current} -> {limit} (largest measured {largest:,} bytes)")

    release_targets = config["releaseTargets"]
    for target in RELEASE_TARGETS:
        if target not in archive_sizes:
            continue
        image_bytes, total_bytes = archive_sizes[target]
        image_mib = image_bytes / (1024 * 1024)
        total_mib = total_bytes / (1024 * 1024)
        entry = release_targets[target]
        cur_image = float(entry["imageMiB"])
        cur_total = float(entry["executablesMiB"])
        new_image = ceil_mib(image_mib, headroom_mib=headroom_mib, step_mib=step_mib)
        new_total = ceil_mib(total_mib, headroom_mib=headroom_mib, step_mib=step_mib)
        updated = False
        if image_mib > cur_image or (sync_all and new_image != cur_image):
            entry["imageMiB"] = new_image
            changes.append(
                f"releaseTargets.{target}.imageMiB: {cur_image} -> {new_image} "
                f"(measured {image_bytes:,} bytes / {image_mib:.6f} MiB)"
            )
            updated = True
        if total_mib > cur_total or (sync_all and new_total != cur_total):
            entry["executablesMiB"] = new_total
            changes.append(
                f"releaseTargets.{target}.executablesMiB: {cur_total} -> {new_total} "
                f"(measured {total_bytes:,} bytes / {total_mib:.6f} MiB)"
            )
            updated = True
        if updated and note_suffix:
            suffix = note_suffix.strip()
            existing = entry.get("note", "").rstrip()
            measurement = (
                f"{suffix} ({image_bytes:,} runtime bytes and {total_bytes:,} installed bytes)."
            )
            entry["note"] = f"{existing} {measurement}" if existing else measurement

    return changes


def run_gh(args: list[str]) -> str:
    proc = subprocess.run(
        ["gh", *args],
        check=True,
        capture_output=True,
        text=True,
        timeout=90,
    )
    return proc.stdout


def resolve_pr_run_id(repo: str, pr: int) -> int:
    head_sha = run_gh(
        ["pr", "view", str(pr), "--repo", repo, "--json", "headRefOid", "--jq", ".headRefOid"]
    ).strip()
    runs_json = run_gh(
        [
            "run",
            "list",
            "--repo",
            repo,
            "--workflow",
            "CI",
            "--commit",
            head_sha,
            "--limit",
            "5",
            "--json",
            "databaseId,createdAt",
        ]
    )
    runs = json.loads(runs_json)
    if not runs:
        raise RuntimeError(f"no CI workflow runs found for PR #{pr} commit {head_sha}")
    return int(runs[0]["databaseId"])


def completed_size_logs(repo: str, run_id: int):
    jobs_json = run_gh(
        ["api", "--paginate", f"repos/{repo}/actions/runs/{run_id}/jobs?per_page=100"]
    )
    jobs: list[dict] = []
    # gh api --paginate concatenates JSON objects for each page.
    decoder = json.JSONDecoder()
    idx = 0
    text = jobs_json.strip()
    while idx < len(text):
        page, next_idx = decoder.raw_decode(text, idx)
        jobs.extend(page.get("jobs", []))
        idx = next_idx
        while idx < len(text) and text[idx].isspace():
            idx += 1

    # Older runs measured Linux sizes in the combined Fast job. Newer
    # runs need only the dedicated job, never the large unrelated test logs.
    dedicated = any(job.get("name") == FAST_RELEASE_JOB for job in jobs)
    for job in jobs:
        name = str(job.get("name", ""))
        job_id = job.get("id")
        if not job_id:
            continue
        is_fast = name == FAST_RELEASE_JOB if dedicated else name.startswith("Fast (Linux")
        is_release = "Release / Build (" in name
        if not (is_fast or is_release):
            continue
        if job.get("status") != "completed" or job.get("conclusion") == "skipped":
            continue
        yield job, run_gh(["api", f"repos/{repo}/actions/jobs/{job_id}/logs"])


def fetch_run_measurements(repo: str, run_id: int) -> tuple[dict[str, float], dict[str, tuple[int, int]], dict[str, int]]:
    fast_metrics: dict[str, float] = {}
    archive_sizes: dict[str, tuple[int, int]] = {}
    trail_sizes: dict[str, int] = {}
    for job, log_text in completed_size_logs(repo, run_id):
        if job["name"].startswith("Fast (Linux"):
            fast_metrics.update(parse_fast_log(log_text))
        else:
            archive_sizes.update(parse_archive_log(log_text))
            trail_sizes.update(parse_trail_log(log_text))
    return fast_metrics, archive_sizes, trail_sizes


def compare_green(repo: str, run_id: int, green_id: int) -> dict:
    """Read-only comparison. Legacy logs do not establish the build mode."""
    if run_id == green_id:
        raise ValueError("choose a distinct successful baseline")
    green = json.loads(run_gh(["api", f"repos/{repo}/actions/runs/{green_id}"]))
    if (green["id"] != green_id or green["path"] != ".github/workflows/ci.yml"
            or green["status"] != "completed" or green["conclusion"] != "success"):
        raise ValueError("baseline must be a completed successful CI run")

    def reports(source):
        found = {}
        for job, text in completed_size_logs(repo, source):
            for row in parse_size_reports(text):
                if source == green_id and (job["conclusion"] != "success" or row["size_failure_at"]):
                    raise ValueError("baseline has a failed size check")
                target = row["target"]
                expected = f"Release / Build ({target})" if row["build"] == "archive" else FAST_RELEASE_JOB
                key = row["build"], target, row["mode"]
                if job["name"] != expected or key in found:
                    raise ValueError(f"misattributed or duplicate size report for {key}")
                found[key] = row
        return found

    baseline, current = reports(green_id), reports(run_id)
    if not baseline.keys() & current.keys():
        raise ValueError("no comparable size reports with matching build, target and mode")
    for key, row in current.items():
        previous = baseline.get(key)
        row["green_sha"] = previous["sha"] if previous else None
        for metric, value in row["metrics"].items():
            value["delta_from_green_bytes"] = (
                value["bytes"] - previous["metrics"][metric]["bytes"] if previous else None
            )
    failures = [r["size_failure_at"] for r in current.values() if r["size_failure_at"]]
    return {"run": run_id, "green_run": green_id, "first_size_failure_at": min(failures, default=None),
            "reports": list(current.values())}


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    src = parser.add_mutually_exclusive_group(required=True)
    src.add_argument("--run", type=int, help="GitHub Actions CI run id")
    src.add_argument("--pr", type=int, help="Pull request number (uses latest CI run for head SHA)")
    parser.add_argument("--repo", default="vaportown/vapor", help="GitHub owner/name")
    parser.add_argument(
        "--compare-green", type=int, metavar="RUN",
        help="Print same-mode byte deltas from completed jobs against a successful CI run, without changing budgets. Both runs need VAPOR_SIZE_V1 reports.",
    )
    parser.add_argument(
        "--budgets",
        type=Path,
        default=Path(__file__).resolve().parents[1] / "budgets.json",
        help="Path to budgets.json",
    )
    parser.add_argument(
        "--headroom",
        type=float,
        default=0.05,
        help="Minimum headroom in MiB added above measured sizes before rounding up (default 0.05)",
    )
    parser.add_argument(
        "--step",
        type=float,
        default=0.25,
        help="Ceiling step size in MiB for PR updates (default 0.25)",
    )
    parser.add_argument(
        "--release-ratchet",
        action="store_true",
        help="Ratchet ceilings tightly (0.01 MiB headroom and step, syncing all entries) for a release tag",
    )
    parser.add_argument("--note", default=None, help="Optional note sentence appended to raised entries")
    parser.add_argument(
        "--sync-all",
        action="store_true",
        help="Also lower ceilings that have excess headroom instead of only raising exceeded limits",
    )
    parser.add_argument("--dry-run", action="store_true", help="Print planned updates without writing")
    args = parser.parse_args(argv)

    headroom = 0.01 if args.release_ratchet else args.headroom
    step = 0.01 if args.release_ratchet else args.step
    sync_all = True if args.release_ratchet else args.sync_all
    if not math.isfinite(headroom) or headroom < 0:
        parser.error("--headroom must be finite and >= 0")
    if not math.isfinite(step) or step <= 0:
        parser.error("--step must be finite and > 0")

    run_id = args.run if args.run is not None else resolve_pr_run_id(args.repo, args.pr)
    if args.compare_green is not None:
        try:
            print(json.dumps(compare_green(args.repo, run_id, args.compare_green), indent=2))
        except (ValueError, KeyError, TypeError) as exc:
            parser.error(f"could not compare size reports: {exc}")
        return 0
    fast_metrics, archive_sizes, trail_sizes = fetch_run_measurements(args.repo, run_id)
    if not fast_metrics and not archive_sizes and not trail_sizes:
        print(f"No completed Fast or Release / Build size logs found in run {run_id}.", file=sys.stderr)
        return 1

    config = json.loads(args.budgets.read_text(encoding="utf-8"))
    changes = apply_measurements(
        config,
        fast_metrics,
        archive_sizes,
        trail_sizes=trail_sizes,
        headroom_mib=headroom,
        step_mib=step,
        note_suffix=args.note,
        sync_all=sync_all,
    )
    if not changes:
        print(f"budgets.json already covers all measured sizes from run {run_id}.")
        return 0

    for line in changes:
        print(line)
    if not args.dry_run:
        args.budgets.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
        print(f"Updated {args.budgets} from CI run {run_id}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
