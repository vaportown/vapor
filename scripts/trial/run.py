# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Uses Vapor as a person would: the built programs, Rex, and stand-ins for the clients, on a made-up person's computer.

    python3 scripts/trial/run.py --bins DIR --out DIR [--shard I/N] [NAME …]
    python3 scripts/trial/run.py --bins DIR --out DIR --require work.transfer work.round-trip
    python3 scripts/trial/run.py --list

`--bins` holds `vapor`, `vapord`, and what else a release holds. Every journey in `journeys/` gets a new home under /tmp with
its own ports and sockets. `--out` gets a line for each in `result.txt`, and pictures of the screen as SVG and as text."""
import argparse, os, shutil, signal, socket, subprocess, sys, tempfile, time, traceback
from pathlib import Path

sys.dont_write_bytecode = True

from home import PREFIX, TMP, Home, Miss, Skip, end_all, last_screens, signal_group
from journeys import JOURNEYS
from rex import RexError, fetch

SKIPPED = 3


def alone(name, root, programs, out):
    """One journey in this process. When it fails, its last line says what it saw."""
    home, wrong = Home(root, programs, out), None
    try:
        JOURNEYS[name](home)
        if not name.startswith("update"):  # The version before this one did that, and there its programs still run.
            home.none_killed()
            home.none_panicked()
    except Skip as e:
        home.end()
        print(e, flush=True)
        return SKIPPED
    except Exception as e:
        wrong = str(e) if isinstance(e, (Miss, RexError)) else f"{type(e).__name__}: {e}"
        print(traceback.format_exc(), flush=True)
        home.keep()
    home.end()
    if wrong is not None:
        print(" ".join(wrong.split()) or "Trial failed without a message", flush=True)
        return 1
    return 0


def keep(root, out):
    """What helps to understand a failure: the last screens, their recordings, and the programs' own logs. `Home.keep` adds the panes."""
    last_screens(root / ".trial", out)
    for tape in (root / ".trial").glob("*.tap"):
        shutil.copy(tape, out)
    shutil.copytree(root / ".trial/logs", out / "logs", dirs_exist_ok=True)


def together(names, programs, out, *, require=False):
    """Runs these journeys side by side, each in its own process and home. Returns how many failures count."""
    # They mostly wait, so three fit on a core. GitHub's Mac is slower: with three, `git init` took a minute there.
    room, running, failed = (os.cpu_count() or 2) * (2 if sys.platform == "darwin" else 3), {}, 0
    result = open(out / "result.txt", "w")
    while names or running:
        while names and len(running) < room:
            name, root = names.pop(0), Path(tempfile.mkdtemp(prefix=PREFIX, dir=TMP))
            (out / name).mkdir(parents=True, exist_ok=True)
            with open(out / name / "steps.txt", "w") as steps:
                # Each has ten ports of its own. Another journey could take one while its server starts again.
                program = subprocess.Popen([sys.executable, __file__, "--home", root, "--bins", programs, "--out", out / name, name],
                                           env={**os.environ, "VAPOR_TRIAL_PORT": str(20_000 + 10 * len(names))},
                                           stdin=subprocess.DEVNULL, stdout=steps, stderr=steps, start_new_session=True)
            running[name] = program, root, time.monotonic()
        time.sleep(0.1)
        for name, (program, root, began) in list(running.items()):
            took, late = time.monotonic() - began, program.poll() is None
            if late and took < JOURNEYS[name].limit:
                continue
            del running[name]
            signal_group(program.pid, signal.SIGKILL)
            program.wait()
            last = ((out / name / "steps.txt").read_text().strip().splitlines() or ["nothing"])[-1]
            if program.returncode == SKIPPED:
                failed += require
                line = f"SKIP {name}: {last}"
            elif late or program.returncode:
                counts = require or not JOURNEYS[name].new
                failed += counts
                line = f"FAIL {name}{' (new, so it does not count)' if not counts else ''}: " + (f"not over after {took:.0f} s, and the last step was: {last}" if late else last)
                try:
                    keep(root, out / name)
                except Exception:  # The other journeys go on.
                    traceback.print_exc()
            else:
                line = f"PASS {name} [{' '.join(JOURNEYS[name].says)}] {took:.1f} s"
                for step in (out / name / "steps.txt").read_text().splitlines():
                    line += "".join(f"\n     {name}: finding {told}" for told in step.split("   finding ")[1:])
            end_all(root)
            shutil.rmtree(root, ignore_errors=True)
            print(line, flush=True)
            print(line, file=result, flush=True)
    result.close()
    return failed


def main():
    ask = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ask.add_argument("--bins", type=Path)
    ask.add_argument("--out", type=Path)
    ask.add_argument("--shard", default="1/1")
    ask.add_argument("--list", action="store_true")
    ask.add_argument("--require", action="store_true", help="fail if any named trial fails or skips, including new trials")
    ask.add_argument("--home", help=argparse.SUPPRESS)
    ask.add_argument("names", nargs="*")
    a = ask.parse_args()
    spec = (Path(__file__).resolve().parents[2] / "SPEC.md").read_text()
    wrong = [n for n in a.names if n not in JOURNEYS] + [s for j in JOURNEYS.values() for s in j.says if f"[{s}]" not in spec]
    if wrong:
        ask.error(f"nobody knows {', '.join(wrong)}")
    if a.require and (not a.names or a.list or a.home or a.shard != "1/1" or len(a.names) != len(set(a.names))):
        ask.error("--require needs distinct trial names in one run without --list or sharding")
    if a.list:
        for name, walk in JOURNEYS.items():
            print(f"{name}  [{' '.join(walk.says)}]")
        return 0
    if not a.bins or not a.out:
        ask.error("--bins and --out are missing")
    if a.home:
        return alone(a.names[0], a.home, a.bins, a.out)
    with socket.socket() as s:
        if not os.environ.get("CI") and s.connect_ex(("127.0.0.1", 7845)) == 0:
            raise SystemExit("Vapor's daemon runs on this computer. The trial would only disturb its person, so it stays off.")

    a.out.mkdir(parents=True, exist_ok=True)
    # The longest first, dealt out in turn, so that every machine gets its part of them.
    names = sorted(a.names or JOURNEYS, key=lambda name: -JOURNEYS[name].limit)
    part, parts = map(int, a.shard.split("/"))
    with tempfile.TemporaryDirectory(prefix="vapor-programs-", dir=TMP) as programs:
        cache = Path(os.environ.get("VAPOR_TRIAL_CACHE") or Path(programs) / "cache")
        folder = Path(programs) / "bin"
        folder.mkdir()
        for program in [fetch(cache), *a.bins.iterdir()]:
            shutil.copy2(program, folder)
        return 1 if together(names[part - 1::parts], folder, a.out.resolve(), require=a.require) else 0


if __name__ == "__main__":
    sys.exit(main())
