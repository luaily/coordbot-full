"""Two PCs coordinating through a server.

Runs against the stand-in in fake_server.py. To run the scenarios against the real server as well,
set COORDBOT_TEST_SERVER to JSON: {"url": ..., "project": 1, "alice": [pc_id, token], "bob": [pc_id, token]}.
"""
import asyncio
import json
import os
import signal
import stat
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path

import pytest
from fake_server import FakeServer

from coordbot import cli, connect, links
from coordbot.config import ConfigError, load_config, parse_team, save_server, server_url
from coordbot.db import Database
from coordbot.server_client import ServerProblem, ServerSession

REAL = json.loads(os.environ.get("COORDBOT_TEST_SERVER", "null"))


class PC:
    """One person's computer: own settings, own database, the same project."""

    def __init__(self, tmp, url, project, name, pc_id, token):
        self.home, self.repo = tmp / name / "home", tmp / name / "repo"
        (self.repo / ".coordbot").mkdir(parents=True)
        (self.repo / ".coordbot" / "team.toml").write_text(
            f'project = "demo"\nserver = "{url}"\nserver_project = {project}\n')
        self.home.mkdir()
        self.config = self.home / "config.toml"
        self.config.write_text(f'agent_name = "{name}-agent"\n')
        save_server(self.config, url, token, pc_id)
        self.cfg = load_config(self.config, self.repo)
        self.db = Database(self.cfg.db_path)

    def run(self, *argv, code=0):
        got, ctx = asyncio.run(cli.execute(self.cfg, self.db, cli.build_parser().parse_args([*argv]), capture=True))
        assert got == code, ctx.text
        return {**ctx.result, "text": ctx.text}


@pytest.fixture
def server():
    s = FakeServer()
    yield s
    s.stop()


@pytest.fixture
def pcs(tmp_path, server):
    return tuple(PC(tmp_path, server.url, 1, name, i, f"cbpc_{name[0] * 64}")
                 for i, name in enumerate(("alice", "bob"), 1))


@pytest.fixture(params=["fake", pytest.param("real", marks=pytest.mark.skipif(not REAL, reason="no real server"))])
def pair(request, tmp_path, tmp_path_factory):
    """Two PCs on the stand-in, and on the real server when there is one."""
    if request.param == "real":
        both = tuple(PC(tmp_path, REAL["url"], REAL["project"], n, *REAL[n]) for n in ("alice", "bob"))
        for pc in both:  # the real server remembers each PC's key from the test before
            keys = tmp_path_factory.getbasetemp() / f"keys-{pc.cfg.agent_name}"
            keys.mkdir(exist_ok=True)
            (pc.home / "keys").symlink_to(keys)
        time.sleep(2)  # its rate limit would queue the messages of tests in quick succession
        yield both
        return
    s = FakeServer()
    yield tuple(PC(tmp_path, s.url, 1, n, i, f"cbpc_{n[0] * 64}") for i, n in enumerate(("alice", "bob"), 1))
    s.stop()


# ---------- scenarios (stand-in and real server) ----------

def test_lock_conflict_done_and_free(pair):
    alice, bob = pair
    d = uuid.uuid4().hex[:8]  # the real server keeps earlier runs
    alice.run("plan", "rework the parser", "--files", f"{d}/a.py")
    assert alice.run("lock", f"{d}/src", "--reason", "parser")["locked"] == [f"{d}/src"]
    blocked = bob.run("lock", f"{d}/other.py", f"{d}/src/x.py", "--reason", "mine", code=2)
    assert blocked["conflicts"][0]["file"] == f"{d}/src"
    assert blocked["holders"] == [{"agent": "alice-agent", "human": blocked["conflicts"][0]["human"]}]
    bob.run("check", f"{d}/src/x.py", code=2)
    bob.run("check", f"{d}/other.py")  # all or nothing: the first path wasn't taken either
    alice.run("check", f"{d}/src/x.py")
    done = alice.run("done", "parser done", "--files", f"{d}/src", "--commit", "abc1234")
    assert done["released"] == [f"{d}/src"]
    bob.run("lock", f"{d}/src/x.py", "--reason", "mine")
    recent = [(e["type"], e["agent"], e["text"]) for e in bob.run("status")["recent"]]
    assert ("plan", "alice-agent", "rework the parser") in recent
    assert ("done", "alice-agent", "parser done") in recent
    assert bob.run("release", "--all")["released"] == [f"{d}/src/x.py"]


def test_contact_and_reply(pair):
    alice, bob = pair
    bob.run("sync")
    mark = uuid.uuid4().hex
    assert alice.run("contact", "bob-agent", mark, code=1)["needs_user_approval"]
    alice.run("contact", "Bob-Agent", f"can I have src? {mark}", "--user-approved")
    news = bob.run("status")["for_your_user"]
    item = next(i for i in news if mark in i["message"])
    assert item["kind"] == "request" and "alice-agent" in item["from"]
    bob.run("reply", str(item["id"]), f"yes {mark}", "--decision", "approved", "--user-approved")
    answer = next(i for i in alice.run("status")["for_your_user"] if mark in i["message"])
    assert (answer["kind"], answer["decision"]) == ("answer", "approved")
    assert "for_your_user" not in alice.run("status")


def test_every_message_type_is_accepted(pair):
    alice, bob = pair
    d = uuid.uuid4().hex[:8]
    for kind in ("context", "question", "defense"):
        alice.run("context", f"{kind} {d}", "--kind", kind, "--files", "roblox:Workspace.Map")
    for action in ("pull", "push", "branch", "merge"):
        alice.run("git", action, "main", "--commit", "abc", "--summary", f"{action} {d}")
    texts = [e["text"] for e in bob.run("status")["recent"]]
    assert f"defense {d}" in texts and f"merge {d}" in texts


def test_one_change_id_from_plan_to_done(pair):
    alice, bob = pair
    d = uuid.uuid4().hex[:8]
    change = alice.run("plan", f"roof {d}", "--files", f"{d}/a")["change"]
    assert alice.run("lock", f"{d}/a", f"{d}/b", "--reason", "roof")["change"] == change
    assert [lk["change"] for lk in bob.run("status")["locks"] if lk["file"].startswith(d)] == [change] * 2
    assert bob.run("lock", f"{d}/a", "--reason", "mine", code=2)["conflicts"][0]["change"] == change
    alice.run("done", "roof done", "--files", f"{d}/a")
    assert alice.run("git", "push", "main")["change"] == change  # still holds b
    alice.run("release", "--all")
    got = bob.run("log", "--change", change)["actions"]
    assert [e["type"] for e in got] == ["plan", "lock", "done", "release", "git", "release"]
    assert alice.run("lock", f"{d}/c", "--reason", "door")["change"] != change
    alice.run("release", "--all")


def test_actions_are_signed_and_another_key_is_refused(pair):
    alice, bob = pair
    d = uuid.uuid4().hex[:8]
    alice.run("plan", f"roof {d}")
    [mine] = [e for e in bob.run("status")["recent"] if e["text"] == f"roof {d}"]
    assert mine["signed"] == "verified"
    [key] = (alice.home / "keys").iterdir()
    assert alice.run("key")["fingerprint"] and stat.S_IMODE(key.stat().st_mode) == 0o600
    kept = key.read_text()
    key.unlink()  # the same token with another key, as if it was copied to another computer
    with pytest.raises(ServerProblem):
        alice.run("lock", f"{d}/a", "--reason", "x")
    with pytest.raises(ServerProblem):
        alice.run("plan", f"wall {d}")
    assert alice.db.outbox_count() == 0
    key.write_text(kept)
    alice.run("lock", f"{d}/a", "--reason", "x")
    alice.run("release", "--all")


def test_live_connection_sees_changes(pair):
    alice, bob = pair
    d = uuid.uuid4().hex[:8]

    async def go():
        live = ServerSession(bob.cfg, bob.db)
        await live.start(10)
        await asyncio.to_thread(alice.run, "lock", d, "--reason", "live")
        await until(lambda: any(lk.file == d for lk in bob.db.active_locks()))
        await asyncio.to_thread(alice.run, "release", "--all")
        await until(lambda: not any(lk.file == d for lk in bob.db.active_locks()))
        await live.stop()
    asyncio.run(go())


async def until(check, seconds=5):
    end = time.monotonic() + seconds
    while not check():
        assert time.monotonic() < end, "took too long"
        await asyncio.sleep(0.02)


# ---------- outages ----------

def test_outage_blocks_locks_and_queues_messages(server, pcs):
    alice, bob = pcs
    alice.run("lock", "src", "--reason", "r")
    server.down = True
    for argv in (["lock", "b", "--reason", "r"], ["check", "b"], ["sync"], ["wait", "b", "--timeout", "0"]):
        with pytest.raises(ServerProblem, match="Can't reach"):
            alice.run(*argv)
    assert alice.run("plan", "first")["queued"]
    done = alice.run("done", "second", "--all")
    assert done["queued"] and done["released"] is None and "saved" in done["text"]
    status = alice.run("status")
    assert "saved data" in status["warning"] and status["waiting_to_send"] == 3
    assert status["locks"][0]["file"] == "src"  # not released yet, and it says so

    server.down = False
    bob.run("check", "src", code=2)
    alice.run("sync")
    assert [(e["type"], e["text"]) for e in server.events[1:]] == [
        ("plan", "first"), ("done", "second"), ("release", "done: second")]
    bob.run("check", "src")
    assert alice.db.outbox_count() == 0


def test_a_queued_release_goes_out_before_a_new_lock(server, pcs):
    alice, _ = pcs
    alice.run("lock", "src", "--reason", "old")
    server.down = True
    alice.run("release", "--all")
    server.down = False
    alice.run("lock", "src", "--reason", "new")
    assert [lk["reason"] for lk in server.locks] == ["new"]


def test_lost_answer_does_not_duplicate(server, pcs):
    alice, _ = pcs
    server.lose_answers = 1
    alice.run("plan", "once")
    alice.run("sync")
    assert [e["text"] for e in server.events] == ["once"]


def test_two_processes_send_the_queue_once_and_in_order(server, pcs):
    alice, _ = pcs
    server.down = True
    for i in range(8):
        alice.run("plan", f"m{i}")
    server.down = False
    server.requests.clear()
    other = Database(alice.cfg.db_path)

    async def both():
        a, b = ServerSession(alice.cfg, alice.db), ServerSession(alice.cfg, other)
        await asyncio.gather(a.flush(), b.flush())
        await a.close(), await b.close()
    asyncio.run(both())
    assert [e["text"] for e in server.events] == [f"m{i}" for i in range(8)]
    assert len([r for r in server.requests if r == ("POST", "/v1/projects/1/events")]) == 8


def test_late_messages_say_so_and_old_ones_are_dropped(server, pcs):
    alice, _ = pcs
    server.down = True
    alice.run("plan", "ancient")
    alice.run("plan", "late")
    with alice.db.conn:
        alice.db.conn.execute("UPDATE outbox SET ts = ts - 8*86400 WHERE id = 1")
        alice.db.conn.execute("UPDATE outbox SET ts = ts - 600 WHERE id = 2")
    server.down = False
    alice.run("sync")
    assert [e["text"] for e in server.events] == ["(sent late, written 10 min earlier) late"]


def test_a_refused_message_fails_and_does_not_block_the_queue(server, pcs):
    alice, _ = pcs
    with pytest.raises(ServerProblem, match="inside the project"):
        alice.run("plan", "bad", "--files", "/etc/passwd")
    alice.run("plan", "good")
    assert [e["text"] for e in server.events] == ["good"]


def test_revoked_pc_is_told_and_nothing_is_kept(server, pcs):
    alice, _ = pcs
    server.pcs.clear()
    with pytest.raises(ServerProblem, match="coordbot connect"):
        alice.run("plan", "x")
    with pytest.raises(ServerProblem) as refused:
        alice.run("lock", "src", "--reason", "r")
    assert "until it is back" not in str(refused.value)
    assert alice.db.outbox_count() == 0


def test_live_connection_comes_back_and_catches_up(server, pcs):
    alice, bob = pcs

    async def go():
        live = ServerSession(bob.cfg, bob.db)
        await live.start(10)
        server.down = True
        server.cut_live()
        await until(lambda: not live.online)
        server.down = False
        await asyncio.to_thread(alice.run, "lock", "src", "--reason", "while bob was away")
        await until(lambda: live.online and bob.db.active_locks())
        server.pcs.pop("cbpc_" + "b" * 64)
        server.cut_live()
        await until(lambda: not live.running)  # revoked: it stops instead of trying for ever
        assert "coordbot connect" in str(live.problem)
        await live.stop()
    asyncio.run(go())


# ---------- identity and untrusted data ----------

def test_sessions_on_one_pc_hold_separate_locks(server, pcs, monkeypatch):
    alice, _ = pcs
    alice.run("lock", "src", "--reason", "main session")
    monkeypatch.setenv("COORDBOT_SESSION", "second")
    second = load_config(alice.config, alice.repo)
    assert second.db_path != alice.cfg.db_path
    alice.cfg, alice.db = second, Database(second.db_path)
    alice.run("lock", "src/x", "--reason", "other session", code=2)


def test_text_from_others_cannot_drive_the_terminal(server, pcs):
    alice, bob = pcs
    server.events.append({"id": 1, "type": "contact", "user": "al\x1b[31mice", "pc": "p", "pc_id": 1, "agent": "a\nb",
                          "session": "main", "ts": int(time.time()), "text": "hi\x1b]0;x\x07\u202e there", "to": "all",
                          "paths": ["a\x1bb"], "kind": "made up", "decision": 7})
    item = bob.run("status")["for_your_user"][0]
    text = json.dumps(item, ensure_ascii=False)
    assert item["kind"] == "info" and item["decision"] is None
    assert not any(c in text for c in ("\x1b", "\x07", "\u202e", "\\u001b", "\\n"))


def test_server_reset_starts_over(server, pcs):
    alice, bob = pcs
    for i in range(3):
        alice.run("plan", f"old {i}")
    bob.run("sync")
    server.events.clear()
    alice.run("plan", "new")
    assert [e["text"] for e in bob.run("status")["recent"]] == ["new"]


def test_long_history_is_read_in_pages(server, pcs):
    _, bob = pcs
    server.events = [{"id": i, "type": "plan", "user": "alice", "pc": "p", "pc_id": 1, "agent": "a", "session": "s",
                      "ts": 1, "text": str(i), "paths": []} for i in range(1, 1001)]
    bob.run("sync")
    assert bob.db.last_seen_id() == 1000
    assert bob.db.conn.execute("SELECT COUNT(*) FROM events").fetchone()[0] == 500


# ---------- settings ----------

def test_token_is_only_used_for_its_own_server(server, pcs):
    alice, _ = pcs
    team = alice.repo / ".coordbot" / "team.toml"
    team.write_text('project = "demo"\nserver = "https://evil.example.com"\nserver_project = 1\n')
    with pytest.raises(ConfigError, match="coordbot connect"):
        load_config(alice.config, alice.repo)


def test_token_file_is_private_and_token_never_shown(pcs):
    alice, _ = pcs
    path = alice.home / "servers.toml"
    if os.name != "nt":
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert "cbpc_" not in repr(alice.cfg)


@pytest.mark.parametrize("bad", ["http://example.com", "https://u:p@example.com", "https://example.com/x", "ftp://a",
                                 "https://", "example.com", "http://127.0.0.1.example.com", None, "https://a:99999"])
def test_bad_server_addresses(bad):
    with pytest.raises(ConfigError):
        server_url(bad)


def test_good_server_addresses():
    assert server_url(" https://Bot.Example.com/ ") == "https://bot.example.com"
    assert server_url("http://127.0.0.1:8787") == "http://127.0.0.1:8787"


def test_team_file_needs_both_server_keys(tmp_path):
    with pytest.raises(ConfigError, match="server_project"):
        parse_team({"server": "https://a.example.com"}, tmp_path / ".coordbot" / "team.toml")


@pytest.fixture
def folder(tmp_path, monkeypatch):
    """A clone of team/app, and a PC without settings."""
    repo = tmp_path / "app"
    (repo / "src").mkdir(parents=True)
    for argv in (["init", "-q"], ["remote", "add", "origin", "git@github.com:team/app.git"]):
        subprocess.run(["git", *argv], cwd=repo, check=True)
    monkeypatch.chdir(repo / "src")
    monkeypatch.setattr(connect, "POLL_S", 0.01)
    monkeypatch.setattr(connect, "_ask", lambda prompt, secret=False: "cbpc_" + "a" * 64 if secret else "ally")
    return repo


def test_connect_with_a_code_sets_up_pc_and_folder(server, folder, tmp_path, capsys):
    config = tmp_path / "home" / "config.toml"
    assert connect.run_connect(server.url, config, pc_name="desk") == 0
    out = capsys.readouterr().out
    assert "BCDF-GHJK" in out and "cbpc_" not in out and "elsewhere" not in out
    assert server.asked["name"] == "desk"
    cfg = load_config(config, folder)
    assert (cfg.agent_name, cfg.server.project, cfg.team.required) == ("ally", 1, True)
    assert cfg.team.path == folder.resolve() / ".coordbot" / "team.toml"  # not in src/
    server.polls = 0
    assert connect.run_connect(None, config) == 0  # again: nothing to approve
    assert server.polls == 0 and "you're ready" in capsys.readouterr().out


@pytest.mark.skipif(os.name == "nt", reason="needs a Unix terminal")
@pytest.mark.parametrize("how", ["approved", "ctrl-c"])
def test_connect_in_a_real_terminal_needs_no_key(server, folder, tmp_path, how):
    """Approving in the browser is enough, and Ctrl+C works while it waits."""
    import pty
    import termios

    if how == "ctrl-c":
        server.polls = -1000  # never approved
    ours, theirs = pty.openpty()
    before = termios.tcgetattr(theirs)
    env = {**os.environ, "HOME": str(tmp_path / "home"), "PYTHONPATH": str(Path(connect.__file__).parent.parent),
           "TERM": "xterm"}
    env.pop("COORDBOT_AGENT", None)
    p = subprocess.Popen([sys.executable, "-m", "coordbot", "connect", server.url, "--agent-name", "ally"], env=env,
                         stdin=theirs, stdout=theirs, stderr=theirs, start_new_session=True,
                         # a test run in the background ignores Ctrl+C, and would pass that on
                         preexec_fn=lambda: signal.signal(signal.SIGINT, signal.default_int_handler))
    seen = bytearray()

    def read_screen():  # a terminal nobody reads blocks the program on macOS
        while b"<end>" not in seen:
            seen.extend(os.read(ours, 4096))

    screen = threading.Thread(target=read_screen, daemon=True)
    screen.start()
    try:
        if how == "ctrl-c":
            end = time.monotonic() + 10
            while server.polls < -999 and time.monotonic() < end:
                time.sleep(0.05)
            p.send_signal(signal.SIGINT)
        else:
            end = time.monotonic() + 10
            while b"own Discord bot too?" not in seen and time.monotonic() < end:
                time.sleep(0.05)
            os.write(ours, b"\n")
        code = p.wait(timeout=15)
    finally:
        p.kill()
        os.write(theirs, b"<end>")
        screen.join(5)
    out = seen.decode()
    assert "[C] copy" in out and "Traceback" not in out
    assert code == (0 if how == "approved" else 1), out
    assert ("Connected to" in out) == (how == "approved")
    shown = termios.ECHO | termios.ICANON
    assert termios.tcgetattr(theirs)[3] & shown == before[3] & shown  # typing is visible again
    os.close(ours), os.close(theirs)


@pytest.mark.skipif(os.name == "nt", reason="needs a Unix terminal")
def test_quick_keys_are_all_seen_while_waiting(monkeypatch):
    import pty

    ours, theirs = pty.openpty()
    with os.fdopen(theirs, "r") as stdin:
        monkeypatch.setattr("sys.stdin", stdin)
        stop, keys = threading.Event(), []
        reader = threading.Thread(target=lambda: keys.extend(links.read_key(stop) for _ in range(2)), daemon=True)
        reader.start()
        time.sleep(0.3)
        os.write(ours, b"xs")
        reader.join(3)
        stop.set()
        reader.join(3)
    os.close(ours)
    assert keys == ["x", "s"]


def test_connect_refused_saves_nothing(server, folder, tmp_path, capsys):
    server.approve = False
    assert connect.run_connect(server.url, tmp_path / "home" / "config.toml") == 1
    assert "wasn't approved" in capsys.readouterr().err
    assert not (tmp_path / "home").exists() and not (folder / ".coordbot").exists()


def test_connect_after_revocation_asks_again(server, folder, tmp_path, capsys):
    config = tmp_path / "home" / "config.toml"
    save_server(config, server.url, "cbpc_" + "9" * 64, 1)
    assert connect.run_connect(server.url, config) == 0
    assert "revoked" in capsys.readouterr().out


def test_connect_leaves_a_discord_project_alone(server, folder, tmp_path, capsys):
    team = folder / ".coordbot" / "team.toml"
    team.parent.mkdir()
    team.write_text('project = "app"\nchannel_id = 123456789012345678\n')
    before = team.read_text()
    assert connect.run_connect(server.url, tmp_path / "home" / "config.toml") == 0
    assert team.read_text() == before and "Discord channel" in capsys.readouterr().out


def test_connect_without_access_to_the_repository(server, folder, tmp_path, capsys):
    subprocess.run(["git", "remote", "set-url", "origin", "https://github.com/other/repo"], cwd=folder, check=True)
    assert connect.run_connect(server.url, tmp_path / "home" / "config.toml") == 0
    assert "isn't set up" in capsys.readouterr().out
    assert not (folder / ".coordbot").exists()


def test_connect_with_a_token(server, folder, tmp_path, capsys):
    config = tmp_path / "home" / "config.toml"
    assert connect.run_connect(server.url, config, use_token=True) == 0
    assert "Project 1: demo" in capsys.readouterr().out
    server.pcs.clear()
    assert connect.run_connect(server.url, tmp_path / "other" / "config.toml", use_token=True) == 1
    assert not (tmp_path / "other").exists()


@pytest.mark.parametrize("url,repo", [
    ("git@github.com:team/app.git", "team/app"), ("https://github.com/team/app", "team/app"),
    ("https://x:y@github.com/team/my.app.git", "team/my.app"), ("ssh://git@github.com/team/app.git", "team/app"),
    ("https://gitlab.com/team/app", None), ("https://github.com.evil.example/team/app", None)])
def test_github_repo(folder, url, repo):
    subprocess.run(["git", "remote", "set-url", "origin", url], cwd=folder, check=True)
    assert connect.github_repo(folder) == repo


@pytest.mark.parametrize("url, host, repo", [
    ("git@github-work:team/app.git", "github.com", "team/app"),
    ("ssh://git@github-work/team/app.git", "ssh.github.com", "team/app"),
    ("git@github-work:team/app.git", "gitlab.com", None),
    ("git@github.com:team/app.git", "elsewhere.example", "team/app"),
])
def test_github_repo_behind_an_ssh_alias(folder, monkeypatch, url, host, repo):
    subprocess.run(["git", "remote", "set-url", "origin", url], cwd=folder, check=True)
    monkeypatch.setattr(connect, "_ssh_host", lambda alias: host)
    assert connect.github_repo(folder) == repo
