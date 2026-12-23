# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The journeys. Each is a function that gets a new `Home`. Every file in this folder is read, so a new one needs no list."""
import importlib, pkgutil

JOURNEYS = {}


def journey(*says, limit=60):
    """`says` names the sentences of SPEC.md that the journey shows. After `limit` seconds it counts as stuck."""
    def add(walk):
        walk.says, walk.limit = says, limit
        JOURNEYS[f"{walk.__module__.split('.')[-1]}.{walk.__name__}".replace("_", "-")] = walk
        return walk
    return add


for module in pkgutil.iter_modules(__path__):
    importlib.import_module(f"{__name__}.{module.name}")
