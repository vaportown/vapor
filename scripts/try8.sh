#!/usr/bin/env bash
# Measures only. It goes with the next commit.
set -uo pipefail
to="$RUNNER_TEMP/try" bins="$RUNNER_TEMP/bin"
mkdir -p "$to"

programs() { gh run download 51375294153 -n bin-mac -D "$bins" && chmod +x "$bins"/*; }

journeys() { # name, journeys...
  local name=$1 began=$SECONDS; shift
  VAPOR_TRIAL_ASSERTIONS=off VAPOR_TRIAL_CACHE="$RUNNER_TEMP/cache" python3 scripts/trial/run.py --bins "$bins" --out "$to/$name" "$@"
  echo "journeys $name: $((SECONDS - began)) s"
}

guard() { # name, python's options...
  local name=$1 began=$SECONDS; shift
  python3 "$@" scripts/test-daemon-restart-guard.py "$bins/vapor"
  echo "guard $name: exit $?, $((SECONDS - began)) s"
}

without_lookup() {
  echo 'import socket; socket.getfqdn = lambda name="": name' > "$RUNNER_TEMP/quick.py"
  python3 - <<'P'
from pathlib import Path
file = Path("scripts/trial/browser.py")
text = file.read_text()
assert text.count("\ntabs = {}\n") == 1
file.write_text(text.replace("\ntabs = {}\n", "\ntabs = {}\nimport socket; socket.getfqdn = lambda name: name\n"))
P
}

build() { # name, packages...
  local name=$1 began=$SECONDS; shift
  touch crates/vapor-proto/src/lib.rs
  cargo test "$@" --no-run --timings --message-format=short > "$to/$name.log" 2>&1
  echo "build $name: exit $?, $((SECONDS - began)) s, $(grep -c '^ *Compiling' "$to/$name.log") packages"
  cp target/cargo-timings/cargo-timing.html "$to/$name.html"
}

case "$1" in
  lookup)
    python3 -I - <<'P'
import socket, time
for n in 1, 2, 3:
    for host in "127.0.0.1", "::1":
        began = time.monotonic()
        socket.getfqdn(host)
        print(f"lookup {n} of {host}: {time.monotonic() - began:.1f} s", flush=True)
P
    programs
    guard as-it-is
    journeys as-it-is usage.free-reset limits.free-reset
    without_lookup
    guard without-lookup -c 'import runpy, socket, sys; socket.getfqdn = lambda name="": name; sys.argv = sys.argv[1:]; runpy.run_path(sys.argv[0], run_name="__main__")'
    journeys without-lookup-1 usage.free-reset limits.free-reset
    journeys without-lookup-2 usage.free-reset limits.free-reset ;;
  journeys)
    programs
    without_lookup
    journeys all ;;
  timings)
    RUNNER_TEMP="$RUNNER_TEMP" bash scripts/lane.sh restore mac-programs
    build now --package={vapor,vapor-runtime,vapor-os,vapord,vapor-store} 
    build now-again --package={vapor,vapor-runtime,vapor-os,vapord,vapor-store}
    build less-first --package={vapor,vapor-runtime,vapord}
    build less --package={vapor,vapor-runtime,vapord} ;;
esac 2>&1 | tee "$to/result.txt"
