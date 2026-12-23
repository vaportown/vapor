# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A stand-in for `curl`, so that no program of a trial calls out. The pages that it knows are files, by their address:
~/.trial/web/vapor.town/api/update/check is https://vapor.town/api/update/check?…. For every other address it ends as curl does
when a page is missing, or when nobody answers on this machine. Each call goes into ~/.trial/logs/curl.jsonl."""
import json, os, sys, time
from pathlib import Path

args, trial = sys.argv[1:], Path(os.environ["HOME"]) / ".trial"
address = next(a for a in args if "://" in a)
page = trial / "web" / address.split("://", 1)[1].split("?")[0]
known = page.is_file()
with open(trial / "logs/curl.jsonl", "a") as log:
    log.write(json.dumps({"at": time.time(), "address": address, "known": known}) + "\n")
if not known:
    here = address.startswith("http://127.0.0.1")
    print("curl: (7) Failed to connect" if here else "curl: (22) The requested URL returned error: 404", file=sys.stderr)
    sys.exit(7 if here else 22)
if "-o" in args:
    Path(args[args.index("-o") + 1]).write_bytes(page.read_bytes())
else:
    sys.stdout.buffer.write(page.read_bytes())
