#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""[screen.fast] Run the static checks with synthetic Cargo commands and the actual metric reader."""
import os
from pathlib import Path
import select
import signal
import subprocess
import tempfile

script = Path(__file__).resolve().with_name("check-static-perf.sh")
commands = r"""
strace() { return 1; }
python3() {
  if [[ $1 == - ]]; then echo budgets >> order; else command python3 "$@"; fi
}
cargo() {
  local argv="$*" part
  case " $argv " in
    *" -p vapor-home "*)
      [[ " $argv " == *" --release --locked --target $target -p vapor-home --features desktop --no-fail-fast -- --ignored --nocapture --test-threads=1 "* ]] || return 2
      case "${argv##*--test-threads=1 }" in
        "--skip thousands_of")
          part=metrics
          echo 'PERF_METRIC home_first_frame_ms_p95=1'
          if [[ $fault != missing ]]; then echo 'PERF_METRIC home_key_to_frame_ms_p95=1'; fi ;;
        "thousands_of_days") part=days ;;
        "thousands_of --skip thousands_of_days") part=walks ;;
        *) return 2 ;;
      esac
      if [[ $fault == stop && $part != metrics ]]; then
        if [[ $part == "$finished" ]]; then
          echo "$part" >> order
          printf x >&"$ready"
          return
        fi
        # A test below Cargo holds the pipe open until the group stops.
        bash -c 'printf x >&"$ready"; read -r release <&"$gate"'
      fi
      echo "$part" >> order
      [[ $fault != "$part" ]] ;;
    *" -p vapor-store "*) echo store >> order ;;
    *" -p vapor-sim "*) echo '{"reason":"compiler-artifact","executable":"/usr/bin/true","target":{"name":"perf_budgets"}}' ;;
    *) return 2 ;;
  esac
}
source "$0" "$target"
"""


def environment(folder, **options):
    return dict(PATH=os.environ["PATH"], HOME=folder, TMPDIR=folder, **options)


def check(arch, fault="", tag=False):
    with tempfile.TemporaryDirectory() as folder:
        env = environment(folder, GITHUB_REF_TYPE="tag" if tag else "branch",
                          target=arch + "-unknown-linux-musl", fault=fault)
        result = subprocess.run(["bash", "-c", commands, script], cwd=folder, env=env, capture_output=True, timeout=15)
        assert result.returncode == (1 if fault else 0), (fault, result.stderr)
        order = Path(folder, "order").read_text().splitlines()
        if tag:
            assert order == ["metrics", "store", "store", "budgets"], order
        else:
            assert order[0] == "metrics" and sorted(order[1:3]) == ["days", "walks"], order
            assert order[3:] == ["store", "store", "budgets"], order


def cancel(sig, finished):
    with tempfile.TemporaryDirectory() as folder:
        events, ready = os.pipe()
        gate, release = os.pipe()
        env = environment(folder, GITHUB_REF_TYPE="branch", target="x86_64-unknown-linux-musl",
                          fault="stop", ready=str(ready), gate=str(gate), finished=finished)

        def event():
            assert select.select([events], [], [], 10)[0], "a test did not start or stop"
            return os.read(events, 1)

        with subprocess.Popen(["bash", "-c", commands, script], cwd=folder, env=env, start_new_session=True,
                              pass_fds=(ready, gate), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
            os.close(ready)
            os.close(gate)
            try:
                assert event() == event() == b"x"  # Both walks reached the barrier.
                if sig == signal.SIGINT:
                    os.killpg(proc.pid, sig)
                else:
                    proc.send_signal(sig)
                assert proc.wait(timeout=10) != 0
                assert event() == b""  # Neither Cargo nor a test holds the writer.
                order = Path(folder, "order").read_text().splitlines()
                assert order == (["metrics", finished] if finished else ["metrics"]), order
            finally:
                os.close(release)
                os.close(events)
                if proc.poll() is None:
                    proc.kill()


for cpu in ("x86_64", "aarch64"):
    check(cpu, tag=True)
    for failure in ("", "metrics", "missing", "days", "walks"):
        check(cpu, failure)
for interruption in (signal.SIGTERM, signal.SIGINT):
    for completed in ("", "days", "walks"):
        cancel(interruption, completed)
