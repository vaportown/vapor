# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The journeys. Each is a function that gets a new `Home`. Every file in this folder is read, so a new one needs no list."""
import importlib, pkgutil

JOURNEYS = {}


def journey(*says, limit=60, new=False):
    """`says` names the sentences of SPEC.md that the journey shows. After `limit` seconds it counts as stuck.
    A `new` one hasn't passed three times in a row on every machine yet. When it fails, that is told and doesn't count."""
    def add(walk):
        walk.says, walk.limit, walk.new = says, limit, new
        JOURNEYS[f"{walk.__module__.split('.')[-1]}.{walk.__name__}".replace("_", "-")] = walk
        return walk
    return add


for module in pkgutil.iter_modules(__path__):
    importlib.import_module(f"{__name__}.{module.name}")
