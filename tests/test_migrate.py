"""Moving a project from a Discord channel to a server."""
import json
import subprocess
import tomllib

import pytest
from fake_server import FakeServer

from coordbot import connect, discord_setup, migrate, ui
from coordbot.config import ConfigError, load_config, parse_team

TEAM = """# our team
project = "app"
channel_id = 123456789012345678  # agents
trusted_user_ids = [9]
required = true
install = "https://github.com/luaily/ClaudeCoordbot"

[[members]]
name = "Mia"
user_id = 7
bot_id = 9
"""


@pytest.fixture
def server():
    s = FakeServer()
    yield s
    s.stop()


@pytest.fixture
def move(tmp_path, server, monkeypatch):
    """A committed project on Discord. Returns a function that migrates it with these answers."""
    repo = tmp_path / "app"
    (repo / ".coordbot").mkdir(parents=True)
    team, config = repo / ".coordbot" / "team.toml", tmp_path / "home" / "config.toml"
    team.write_text(TEAM)
    (repo / ".mcp.json").write_text(json.dumps({"mcpServers": {"other": {"command": "x"}, "coordbot": {
        "command": "uvx", "args": ["--from", "git+https://github.com/luaily/ClaudeCoordbot", "coordbot", "mcp"]}}}))
    config.parent.mkdir()
    config.write_text(f'bot_token = "{server.bot_token}"\nagent_name = "ally"\ndb_path = "{tmp_path / "d.db"}"\n')
    for argv in (["init", "-q"], ["remote", "add", "origin", "https://github.com/team/app.git"], ["add", "."],
                 ["-c", "user.name=a", "-c", "user.email=a@example.com", "commit", "-qm", "x"]):
        subprocess.run(["git", *argv], cwd=repo, check=True)
    said = {"held": [], "told": 0}

    async def held(cfg, db):
        assert cfg.server is None and cfg.channel_id == 123456789012345678
        return said["held"]

    async def tell(cfg, db):
        said["told"] += 1

    monkeypatch.setattr(migrate, "_held_in_channel", held)
    monkeypatch.setattr(migrate, "_tell_channel", tell)
    monkeypatch.setattr(migrate, "interactive", lambda: True)
    monkeypatch.setattr(ui, "is_agent", lambda: False)
    monkeypatch.setattr(connect, "POLL_S", 0.01)
    monkeypatch.setattr(discord_setup, "ME_URL", server.url + "/discord/users/@me")
    monkeypatch.setattr(discord_setup, "APP_URL", server.url + "/discord/applications/@me")

    def run(*answers, force=False, url=server.url):
        left = list(answers)
        monkeypatch.setattr("builtins.input", lambda prompt="": left.pop(0))
        code = migrate.run_migrate(url, config, repo, force)
        assert not left
        return code

    run.repo, run.team, run.config, run.said = repo, team, config, said
    return run


def test_moves_the_project(move, server, capsys):
    assert move("y", "y", "y") == 0
    cfg = load_config(move.config, move.repo)
    assert (cfg.server.url, cfg.server.project, cfg.team.required) == (server.url, 1, True)
    text = move.team.read_text()
    assert "# our team" in text and "ClaudeCoordbot" not in text and "123456789012345678" in text
    assert tomllib.loads(text)["members"][0]["name"] == "Mia"
    servers = json.loads((move.repo / ".mcp.json").read_text())["mcpServers"]
    assert "git+https://github.com/luaily/coordbot-full" in servers["coordbot"]["args"] and "other" in servers
    assert move.said["told"] == 1
    out = capsys.readouterr().out
    assert server.bot_token not in out
    # the bot came along without its token, and the old channel gets short descriptions
    assert server.bots == {("alice", "ally"): {"id": 555, "client_id": 556, "name": "Ally Bot", "avatar": "a_1f"}}
    assert (cfg.discord.channel, cfg.discord.token) == (123456789012345678, server.bot_token)
    assert "cbpc_" not in out and "git add .coordbot/team.toml .mcp.json" in out
    # coordbot minimal must fail on this file, not go on with its own locks
    old = {k: v for k, v in tomllib.loads(text).items() if not k.startswith("server")}
    with pytest.raises(ConfigError, match="channel_id"):
        parse_team(old, move.team)
    assert move() == 1  # a second time there is nothing to do


def test_stops_while_somebody_holds_a_file(move, capsys):
    move.said["held"] = ["src/a.py (leo-agent)"]
    assert move() == 1
    assert "src/a.py (leo-agent)" in capsys.readouterr().err and move.team.read_text() == TEAM
    assert move("y", "n", "n", force=True) == 0 and move.said["told"] == 0
    cfg = load_config(move.config, move.repo)
    assert cfg.discord is None and cfg.team.discord_channel == 0


def test_moves_without_a_working_bot(move, server, capsys):
    move.config.write_text(move.config.read_text().replace(server.bot_token, "x" * 60))
    assert move("y", "n") == 0
    assert "coordbot discord" in capsys.readouterr().out and server.bots == {}


def test_no_changes_nothing(move, server):
    assert move("") == 1
    assert move.team.read_text() == TEAM and not (move.config.parent / "servers.toml").exists()


def test_needs_a_readable_channel_or_force(move, capsys):
    move.config.write_text('agent_name = "ally"\n')
    assert move() == 1
    assert "--force" in capsys.readouterr().err and move.team.read_text() == TEAM
    assert move("y", force=True) == 0


def test_uncommitted_team_file_is_left_alone(move, capsys):
    move.team.write_text(TEAM + "# mine\n")
    assert move() == 1 and "committed" in capsys.readouterr().err


def test_repository_not_on_the_server(move, capsys):
    subprocess.run(["git", "remote", "set-url", "origin", "https://github.com/other/repo"], cwd=move.repo, check=True)
    assert move("y") == 1
    assert "still uses Discord" in capsys.readouterr().err and move.team.read_text() == TEAM


def test_not_for_agents(move, monkeypatch):
    monkeypatch.setattr(ui, "is_agent", lambda: True)
    assert move() == 1 and move.team.read_text() == TEAM
