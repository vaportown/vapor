# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Package standalone Field and exercise the extracted executable in an empty project."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

tag, target = sys.argv[1:]
name = f"vapor-field-{tag}-{target}"
archive = Path("field-dist") / f"{name}.tar.gz"
archive.parent.mkdir(exist_ok=True)
binary = Path("target") / target / "release/vapor-field"
source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()

with tempfile.TemporaryDirectory(prefix="field-package-") as workspace:
    root = Path(workspace)
    receipt = root / "SOURCE_COMMIT"
    receipt.write_text(source + "\n")
    with tarfile.open(archive, "w:gz") as package:
        for path in (binary, Path("LICENSE"), Path("blood/Blood-LICENSE.txt"), receipt):
            package.add(path, arcname=f"{name}/{path.name}", recursive=False)
    with tarfile.open(archive) as package:
        members = package.getmembers()
        assert [m.name for m in members] == [f"{name}/{f}" for f in ("vapor-field", "LICENSE", "Blood-LICENSE.txt", "SOURCE_COMMIT")]
        assert all(m.isfile() for m in members)
        package.extractall(root, filter="data")
    field = root / name / "vapor-field"
    assert (field.parent / "SOURCE_COMMIT").read_text().strip() == source
    assert (field.parent / "LICENSE").read_bytes() == Path("LICENSE").read_bytes()
    assert (field.parent / "Blood-LICENSE.txt").read_bytes() == Path("blood/Blood-LICENSE.txt").read_bytes()
    if target.endswith("-linux-musl"):
        subprocess.run(["sh", "scripts/check-static-binary.sh", field], check=True)
    elif target.endswith("-linux-gnu"):
        subprocess.run([sys.executable, "scripts/check-linux-gnu-abi.py", field], check=True)

    home = root / "home"
    project = root / "project"
    home.mkdir()
    project.mkdir()

    def run(*args, ok=True, cwd=project):
        result = subprocess.run([field, *args], env={"HOME": str(home), "PATH": os.defpath},
                                cwd=cwd, capture_output=True, text=True, timeout=20)
        assert result.returncode == (0 if ok else 1), result
        return result.stdout if ok else result.stderr

    # [field.project] Two writers share a reservation without a service or a login.
    assert run("--version").strip() == f"vapor-field {tag[1:]}"
    work = ["work", "upload.test", "Test the delay.", "--file", "src/upload.rs"]
    first, = json.loads(run("--as", "ada", *work, "--json"))["entries"]
    assert first["session"] == "local:ada"
    assert f"Reservation #{first['id']} is active." in run("--as", "ben", *work, ok=False)
    assert json.loads(run("find", "--file", "src/upload.rs", "--json"))["entries"] == [first]
    # [field.project] Recover a lost renewal from the extracted binary.
    status = json.loads(run("status", "--json"))["status"]
    args = ("--as", "ada", "renew", f'{first["id"]}:1', "--key", "attempt1", "--json")
    run(*args)
    assert json.loads(run(*args))["replayed"]
    stale = json.loads(run("--as", "ada", "done", str(first["id"]), "--json", ok=False))
    assert stale["conflicts"][0]["kind"] == "stale"
    run("--as", "ada", "done", f'{first["id"]}:2')
    changes = json.loads(run("status", "--after", status["cursor"], "--json"))
    assert changes["status"]["removed"] == [first["id"]]
    numbers = json.loads(run("stats", "--storage", "--json"))["stats"]
    assert numbers["storage"]["renewals"] == numbers["total"]["files_renewed"] == 1
    second, = json.loads(run("--as", "ben", *work, "--json"))["entries"]
    assert second["session"] == "local:ben" and first["id"] != second["id"]
    assert not list(project.iterdir())

    # [field.project] The extracted command can read the documented check without running it.
    report = json.loads(run("checks", "mission.worker.wait", "--json", cwd=Path.cwd()))
    finding, = report["checks"]
    catalog = json.loads(Path(".vapor/checks.json").read_text())
    assert report["revision"] == source
    assert finding["check"]["id"] == "mission.worker.wait" and finding["check"] in catalog["checks"]
    assert finding["state"] == "missing" and not finding["attempts"]
print(f"Passed the handoff with {archive.name} from {source}.")
