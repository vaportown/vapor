#!/usr/bin/env python3
"""Temporary: how agy refuses an option that it doesn't know. Prints which of the words below it says, never anything else."""
import importlib.util, pathlib, re, sys, time

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

KNOWN = ["flag provided but not defined", "flags provided but not defined", "unknown flag", "unknown option", "unknown command", "unknown subcommand",
         "unexpected argument", "invalid", "error", "not found", "usage", "available", "--help", "--effort", "--add-dir", "--mode", "sign in", "login",
         "permission denied", "no such file", "not a terminal", "tty", "timeout", "panic", f"--{check.MADE_UP}", f" -{check.MADE_UP}", check.MADE_UP]
home = pathlib.Path(sys.argv[1]).resolve() / "home"
print("installed", check.install(home, "agy", check.CLIENTS["agy"].newest), flush=True)
made_up = f"--{check.MADE_UP}"
for command in ("", "models", "login"):
    for arguments in ([made_up], ["--effort", made_up, made_up], ["--effort", "high", made_up], ["--help"], ["--version"], [made_up[1:]]):
        start = time.monotonic()
        code, text = check.run(home, check.program(home, "agy"), *command.split(), *arguments)
        print(f"{' '.join(['agy', *command.split(), *arguments])[:70]:70} code {code}, {time.monotonic() - start:4.1f} s, {len(text.splitlines()):3} lines:",
              ", ".join(word for word in KNOWN if word.lower() in text.lower()), flush=True)
