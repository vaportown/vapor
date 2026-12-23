# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The journeys. Each is a function that gets a new `Home`. Every file in this folder is read, so a new one needs no list."""
import importlib, pkgutil

JOURNEYS = {}


def journey(*says, limit=60, new=False, classic=False):
    """`says` names the sentences of SPEC.md that the journey shows. After `limit` seconds it counts as stuck.
    A `new` one hasn't passed three times in a row on every machine yet. When it fails, that is told and doesn't count.
    With `classic` it is walked a second time with Claude Code's classic screen, in conversations that the person gave a title."""
    def add(walk):
        walk.says, walk.limit, walk.new = says, limit, new
        name = f"{walk.__module__.split('.')[-1]}.{walk.__name__}".replace("_", "-")
        JOURNEYS[name] = walk
        if classic:
            def again(home):
                home.set("title", "Plans for the week")
                walk(home)
            again.says, again.limit, again.new, again.__doc__ = says, limit, new, walk.__doc__
            JOURNEYS[f"{name}-classic"] = again
        return walk
    return add


for module in pkgutil.iter_modules(__path__):
    importlib.import_module(f"{__name__}.{module.name}")

# Only on this branch.
for n in range(10):
    JOURNEYS[f"answers.judged-antigravity-again-{n}"] = JOURNEYS["answers.judged-antigravity"]
for n in range(6):
    JOURNEYS[f"missions.at-its-limit-again-{n}"] = JOURNEYS["missions.at-its-limit"]
for n in range(5):
    JOURNEYS[f"limits.label-in-codex-again-{n}"] = JOURNEYS["limits.label-in-codex"]
for n in range(5):
    JOURNEYS[f"limits.label-in-claude-again-{n}"] = JOURNEYS["limits.label-in-claude"]
for n in range(10):
    JOURNEYS[f"limits.worktree-classic-again-{n}"] = JOURNEYS["limits.worktree-classic"]
for n in range(5):
    JOURNEYS[f"usage.free-reset-again-{n}"] = JOURNEYS["usage.free-reset"]
