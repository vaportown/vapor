"""Runs the editor's test many times on a crowded machine, and says how it fails. One time only."""
import collections
import concurrent.futures
import os
import re
import subprocess
import sys
import time

TEST = "the_editor_has_the_terminal_and_the_keys_until_it_closes"
log = open(sys.argv[1], encoding="utf-8", errors="replace").read()
log = re.sub(r"\x1b\[[0-9;]*m", "", log)
program = os.path.abspath(re.findall(r"Running tests/terminal\.rs \((\S+)\)", log)[-1])
until = time.monotonic() + 90


def once(_):
    if time.monotonic() > until:
        return None
    ran = subprocess.run([program, "--exact", TEST], capture_output=True, text=True, errors="replace")
    if ran.returncode == 0:
        return ""
    words = ran.stdout + ran.stderr
    told = re.search(r"never came\. Ended: .*", words)
    return told[0] if told else words[-600:]


with concurrent.futures.ThreadPoolExecutor(8 * (os.cpu_count() or 4)) as pool:
    ran = [words for words in pool.map(once, range(20000)) if words is not None]
failed = collections.Counter(words for words in ran if words)
print(f"PERF_NOTE the editor's test failed {failed.total()} times out of {len(ran)}")
for words, times in failed.most_common(5):
    print(f"PERF_NOTE   {times} times: {words}")
