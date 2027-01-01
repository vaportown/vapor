# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Install a per-user Linux application entry only on an explicit request."""

import os
from pathlib import Path
import stat
import sys
import tempfile
import unicodedata


APP_ID = "town.vapor.Desktop"
# The Mac app's three wisps, in its original 24-unit coordinates with Y flipped.
ICON = b"""<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 100 100">
<defs>
  <linearGradient id="tile" x2="0" y2="1">
    <stop stop-color="#25262e"/><stop offset="1" stop-color="#121318"/>
  </linearGradient>
  <linearGradient id="mist" x1="0.36" x2="0.64" y1="1" y2="0">
    <stop stop-color="#fff5eb"/><stop offset="1" stop-color="#e85d2a"/>
  </linearGradient>
</defs>
<rect x="8" y="8" width="84" height="84" rx="18.9" fill="url(#tile)"
      stroke="white" stroke-width="1.2" stroke-opacity=".12"/>
<path transform="translate(26.48 73.52) scale(1.96 -1.96)" fill="url(#mist)" d="
 M4.2 2.2 C2.2 6.2 4.6 8.2 6.6 11.4 S7.2 17.6 5 18.8 C9 16.4 10 14 8.7 11.6 C7.2 8.8 4.2 6 5.6 2 Z
 M10 1 C6.6 5.8 9.8 9 12.2 12.6 C15 16.8 13.2 21 10.2 23 C15.8 20.4 17.2 16.6 15.2 12.8 C12.8 8.8 9.4 5.4 11.6 .8 Z
 M17.2 4.4 C14.8 8 16.8 10.8 18.8 13.6 C21 16.6 19.6 19.6 17.2 21.2 C21.6 18.8 22.6 16.4 21.2 13.8 C19.4 10.6 17 7.8 18.6 4.2 Z"/>
</svg>
"""


def launch_path(program, store):
    """Use the updater's stable link when this is the active managed version."""
    if not program.is_absolute() or not store.is_absolute():
        raise ValueError("Vapor needs absolute installation paths.")
    if program.parent.parent == (store / "versions").resolve():
        current = store / "current" / "vapor"
        if not current.samefile(program):
            raise ValueError("Run the currently installed Vapor to add the launcher.")
        return current
    return program


def entry(program):
    # Desktop files decode backslashes once before parsing the quoted command.
    # '=' is invalid in the executable name. '%' would introduce a field code.
    name = str(program)
    if any(c in "%=" or unicodedata.category(c) in ("Cc", "Cs", "Zl", "Zp") for c in name):
        raise ValueError("Install Vapor in a path without %, =, or control characters.")
    quoted = "".join(("\\" if c in '"`$\\' else "") + c for c in name)
    escaped = quoted.replace("\\", "\\\\")
    return f"""[Desktop Entry]
Type=Application
Name=Vapor
Comment=Start a coding session or return to your work
Icon={APP_ID}
StartupWMClass={APP_ID}
Exec="{escaped}" desktop
Terminal=false
Categories=Development;
""".encode()


def missing(path, contents):
    try:
        item = path.lstat()
    except FileNotFoundError:
        return True
    if stat.S_ISREG(item.st_mode) and item.st_size == len(contents) and path.read_bytes() == contents:
        return False
    raise ValueError(f"Vapor left the existing {path.name} alone. Check it before trying again.")


def install(program, store, data):
    if not data.is_absolute():
        raise ValueError("Set XDG_DATA_HOME to an absolute folder or leave it unset.")
    icon = data / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
    launcher = data / "applications" / f"{APP_ID}.desktop"
    files = [(icon, ICON), (launcher, entry(launch_path(program, store)))]
    # Check both first. Publish the icon first so an interruption can be
    # retried without leaving a partial launcher. Never replace another file.
    pending = [(file, body) for file, body in files if missing(file, body)]
    for path, contents in pending:
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=path.parent) as temp:
            temp.write(contents)
            temp.flush()
            try:
                os.link(temp.name, path)
            except FileExistsError:
                if missing(path, contents):
                    raise
    return launcher


if __name__ == "__main__":
    try:
        import gi

        gi.require_version("Gtk", "4.0")
        gi.require_version("Vte", "3.91")
    except (ImportError, ValueError):
        sys.exit("Install GTK 4, PyGObject, and VTE for GTK 4 first. Run vapor desktop --help for details.")
    try:
        home = Path(os.environ.get("HOME", ""))
        data = Path(os.environ.get("XDG_DATA_HOME") or home / ".local/share")
        install(Path(sys.argv[1]), Path(sys.argv[2]), data)
    except (OSError, ValueError) as error:
        sys.exit(f"Couldn’t add Vapor to Applications. {error}")
    print("Open Vapor from Applications. Keep it in your favorites for faster access.")
