"""An agent's own Discord bot in a project on a server: setup, and what it posts."""
import asyncio

import pytest
from fake_server import FakeServer
from test_server_client import PC

from coordbot import cli, discord_notes, discord_setup, ui
from coordbot.config import ConfigError, load_config, parse_team
from coordbot.discord_notes import describe
from coordbot.protocol import parse_coord
from coordbot.server_client import ServerSession

CHANNEL = 123456789012345678


@pytest.fixture
def server(monkeypatch):
    s = FakeServer()
    monkeypatch.setattr(discord_notes, "API", s.url + "/discord")
    monkeypatch.setattr(discord_setup, "ME_URL", s.url + "/discord/users/@me")
    monkeypatch.setattr(discord_setup, "APP_URL", s.url + "/discord/applications/@me")
    monkeypatch.setattr(discord_setup, "interactive", lambda: True)
    monkeypatch.setattr(discord_setup, "show_link", lambda url, _open: print(url))
    monkeypatch.setattr(ui, "is_agent", lambda: False)
    yield s
    s.stop()


@pytest.fixture
def alice(tmp_path, server):
    return PC(tmp_path, server.url, 1, "alice", 1, "cbpc_" + "a" * 64)


def use_discord(pc, server):
    team = pc.repo / ".coordbot" / "team.toml"
    team.write_text(team.read_text() + f"discord_channel = {CHANNEL}\n")
    pc.config.write_text(pc.config.read_text() + f'bot_token = "{server.bot_token}"\ndiscord = true\n')
    pc.cfg = load_config(pc.config, pc.repo)


@pytest.fixture
def setup(alice, monkeypatch):
    def run(*answers, tokens=(), off=False):
        left, secret = list(answers), list(tokens)
        monkeypatch.setattr("builtins.input", lambda prompt="": left.pop(0))
        monkeypatch.setattr(discord_setup.getpass, "getpass", lambda prompt="": secret.pop(0))
        code = discord_setup.run_discord(alice.config, alice.repo, off)
        assert not left and not secret
        return code
    return run


def test_only_descriptions_reach_discord(alice, server):
    use_discord(alice, server)
    change = alice.run("plan", "rework the parser", "--files", "src/secret_name.py")["change"]
    alice.run("lock", "src/secret_name.py", "--reason", "tidy src/secret_name.py @everyone")
    alice.run("contact", "bob-agent", "the words of a message", "--kind", "question", "--user-approved")
    alice.run("done", "parser is faster", "--files", "src/secret_name.py", "--commit", "abc1234")
    assert [c for c, _ in server.posts] == [CHANNEL] * 4
    texts = [b["content"] for _, b in server.posts]
    assert all(t.endswith(f" · `{change}`") for t in texts)
    texts = [t.removesuffix(f" · `{change}`") for t in texts]
    assert texts == ["**alice-agent** plans to change 1 file: rework the parser",
                     "**alice-agent** locked 1 file: tidy a file @everyone",
                     "**alice-agent** sent a message to bob-agent",
                     "**alice-agent** finished: parser is faster"]
    assert all(b["allowed_mentions"] == {"parse": []} for _, b in server.posts)
    # an agent that still runs coordbot minimal must not take these for its own protocol
    assert all(parse_coord(t) is None for t in texts)


def test_a_refused_lock_is_not_announced(alice, server, tmp_path):
    use_discord(alice, server)
    bob = PC(tmp_path, server.url, 1, "bob", 2, "cbpc_" + "b" * 64)
    bob.run("lock", "src", "--reason", "x")
    alice.run("lock", "src/a.py", "--reason", "y", code=cli.CONFLICT)
    assert server.posts == []


def test_trouble_with_discord_stops_nothing(alice, server, monkeypatch, capfd):
    use_discord(alice, server)
    server.post_status = 403
    assert alice.run("lock", "a.py", "--reason", "x")["locked"] == ["a.py"]
    assert "may not write" in capfd.readouterr().err
    monkeypatch.setattr(discord_notes, "API", "http://127.0.0.1:1")
    assert alice.run("release", "--all")["released"] == ["a.py"]
    assert server.locks == []


def test_needs_a_yes_on_this_pc(alice, server):
    use_discord(alice, server)
    alice.config.write_text(alice.config.read_text().replace("discord = true", ""))
    assert load_config(alice.config, alice.repo).discord is None
    with pytest.raises(ConfigError, match="discord_channel"):
        parse_team({"server": server.url, "server_project": 1, "discord_channel": "x"}, alice.cfg.team.path)
    assert server.bot_token not in repr(alice.cfg)


def test_long_and_odd_descriptions():
    assert len(describe("a", "lock", "word " * 200, ["x"], {})) < 260
    assert describe("a", "git", "pushed to secret-branch", [], {"action": "push", "branch": "secret-branch"}) \
        == "**a** pushed"
    assert describe("a", "context", "details", [], {}) is None
    assert describe("a", "release", "done: x", ["x"], {}) is None


def test_the_website_hears_about_a_changed_bot_once(alice, server):
    bot = {"id": 5, "client_id": 6, "name": "Ally", "avatar": None}

    async def go():
        s = ServerSession(alice.cfg, alice.db)
        for b in (bot, bot, {**bot, "name": "Ally 2"}):
            await s._tell_bot(b)
        await s.close()

    asyncio.run(go())
    assert server.bots["alice", "alice-agent"]["name"] == "Ally 2"
    assert server.requests.count(("PUT", "/v1/agent")) == 2


def test_shown_online_and_back_offline(alice, server, monkeypatch):
    import discord
    from types import SimpleNamespace as NS

    use_discord(alice, server)
    seen = []

    class Client:
        user = NS(id=555, name="Ally Bot", avatar=NS(key="a_1f"))
        application_id = 556

        def __init__(self, **_kw):
            pass

        def event(self, fn):
            self.ready = fn

        async def start(self, token):
            assert token == server.bot_token
            await self.ready()
            await asyncio.sleep(60)

        async def close(self):
            seen.append("closed")

    monkeypatch.setattr(discord, "Client", Client)

    async def go():
        s = ServerSession(alice.cfg, alice.db)
        await s.start()
        for _ in range(100):
            if server.bots:
                break
            await asyncio.sleep(0.02)
        await s.stop()

    asyncio.run(go())
    assert server.bots["alice", "alice-agent"]["client_id"] == 556 and seen == ["closed"]


def test_a_refused_bot_token_leaves_the_server_connection_alone(alice, server, monkeypatch, capfd):
    import discord

    use_discord(alice, server)
    monkeypatch.setattr(discord.http.Route, "BASE", server.url + "/discord")
    server.bot_token = "another"

    async def go():
        s = ServerSession(alice.cfg, alice.db)
        await s.start()
        await asyncio.wait_for(asyncio.shield(s.notes._task), 10)
        assert s.online
        await s.stop()

    asyncio.run(go())
    assert "isn't shown online" in capfd.readouterr().err


# ---------- the guided setup ----------

def test_guided_setup_from_nothing(alice, server, setup, capsys):
    # a wrong token first, then the right one; then a channel
    assert setup("y", str(CHANNEL), tokens=["wrong", server.bot_token]) == 0
    out = capsys.readouterr().out
    assert server.bots["alice", "alice-agent"] == {"id": 555, "client_id": 556, "name": "Ally Bot", "avatar": "a_1f"}
    assert server.bot_token not in out and "rejected" in out and "Commit and push" in out
    cfg = load_config(alice.config, alice.repo)
    assert (cfg.discord.channel, cfg.discord.token) == (CHANNEL, server.bot_token)
    assert server.posts[0][0] == CHANNEL
    assert alice.config.stat().st_mode & 0o077 == 0
    assert server.bot_token not in cfg.team.path.read_text()

    # again: everything is found
    assert setup("y") == 0
    # off: nothing more is posted, and the website forgets the bot
    assert setup(off=True) == 0
    assert load_config(alice.config, alice.repo).discord is None
    assert server.bots["alice", "alice-agent"] is None


def test_a_bot_that_is_not_invited_yet(alice, server, setup, capsys, monkeypatch):
    server.post_status = 404
    monkeypatch.setattr(discord_setup, "wait", lambda _msg: setattr(server, "post_status", 200))
    assert setup("y", str(CHANNEL), "y", tokens=[server.bot_token]) == 0
    assert "client_id=556&permissions=3072&scope=bot" in capsys.readouterr().out and len(server.posts) == 1


def test_no_channel_only_name_and_picture(alice, server, setup):
    assert setup("", tokens=[server.bot_token]) == 0
    assert server.bots and server.posts == []
    assert load_config(alice.config, alice.repo).discord is None


def test_not_for_agents_or_projects_without_a_server(alice, setup, monkeypatch, capsys):
    (alice.repo / ".coordbot" / "team.toml").write_text(f'project = "x"\nchannel_id = {CHANNEL}\n')
    assert setup() == 1 and "jumpstart" in capsys.readouterr().err
    monkeypatch.setattr(ui, "is_agent", lambda: True)
    assert setup() == 1
