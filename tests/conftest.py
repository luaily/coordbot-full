import pytest
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))


@pytest.fixture(autouse=True)
def outside_this_repository(tmp_path, monkeypatch):
    """This repository has its own .coordbot/team.toml, which commands find from the current folder."""
    monkeypatch.chdir(tmp_path)
