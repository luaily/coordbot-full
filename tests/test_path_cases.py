"""The path rules shared with the Rust server (shared/path_cases.json)."""
import json
from pathlib import Path

import pytest

from coordbot.protocol import normalize_path, overlaps

CASES = json.loads((Path(__file__).parent.parent / "shared" / "path_cases.json").read_text(encoding="utf-8"))


@pytest.mark.parametrize("raw,want", CASES["normalize"])
def test_normalize(raw, want):
    assert normalize_path(raw) == want


@pytest.mark.parametrize("a,b,want", CASES["overlaps"])
def test_overlaps_both_ways(a, b, want):
    assert overlaps(a, b) is want and overlaps(b, a) is want
