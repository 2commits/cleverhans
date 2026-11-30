"""Runs every agent/binding conformance vector through the Python binding,
with all seams (handlers, dry-runs, slots, authz) implemented as Python
callables — the bridge itself is under test.

A vector whose fixture declares views is skipped with the reason: the
binding has no view-reader callback yet and refuses such a registry.
`expect_llm` is not checked here (the scripted model runs inside the native
binding); the Rust runners check it."""

from __future__ import annotations

import asyncio

import pytest
from vector_runner import load_dir, run_vector

FIXTURES = {fixture["name"]: fixture for fixture in load_dir("fixtures")}
VECTORS = load_dir("cases")

NO_VIEW_READERS = "fixture declares views; this binding has no view readers"


def _param(vector):
    fixture = FIXTURES[vector["fixture"]]
    marks = [pytest.mark.skip(reason=NO_VIEW_READERS)] if fixture["registry"].get("views") else []
    return pytest.param(vector, id=vector["name"], marks=marks)


@pytest.mark.parametrize("vector", [_param(vector) for vector in VECTORS])
def test_vector(vector):
    fixture = FIXTURES[vector["fixture"]]
    asyncio.run(run_vector(fixture, vector))
