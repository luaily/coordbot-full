"""`coordbot connect`: connect this PC to a coordbot server, and this folder to its project.

The PC makes its own token and sends the server only a hash. A signed-in person approves it on the
website by typing the code shown here. With --token, a token made by whoever runs the server is
pasted instead (test servers without sign-in).
"""

from __future__ import annotations

import asyncio
import getpass
import hashlib
import platform
import re
import secrets
import subprocess
import sys
import threading
from pathlib import Path
from typing import Any

from . import ui
from .config import (_NAME_RE, TEAM_DIR, TEAM_FILE, ConfigError, Team, default_config_path, load_servers, load_team,
                     save_server, server_url)
from .gitcheck import run_git
from .links import interactive, offer_link
from .server_client import ServerApi, ServerProblem, _clean

_TOKEN_RE = re.compile(r"^cbpc_[0-9a-f]{64}$")
_GITHUB_RE = re.compile(r"^(?:https://(?:[^@/]+@)?github\.com/|(?:ssh://)?git@github\.com[:/])"
                        r"([A-Za-z0-9_-]+/[A-Za-z0-9_.-]+?)(?:\.git)?/?$")
# git@some-alias:owner/name, where ~/.ssh/config says what the alias stands for
_ALIAS_RE = re.compile(r"^(?:ssh://)?git@([A-Za-z0-9][A-Za-z0-9_.-]*)[:/](.+)$")
INSTALL = "https://github.com/luaily/coordbot-full"
POLL_S = 2.0


class Stop(Exception):
    """Ends the command with a message for the user."""


def _ssh_host(alias: str) -> str:
    """The host an SSH alias stands for, as ssh itself reads the settings. It doesn't connect."""
    try:
        p = subprocess.run(["ssh", "-G", alias], capture_output=True, text=True, timeout=10, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.TimeoutExpired):
        return alias
    found = re.search(r"(?m)^hostname (\S+)$", p.stdout)
    return found[1].lower() if found else alias


def github_repo(folder: Path) -> str | None:
    """owner/name of the folder's `origin`, if that is on GitHub."""
    code, out = run_git(["remote", "get-url", "origin"], folder)
    url = out.strip() if code == 0 else ""
    alias = _ALIAS_RE.match(url)
    if alias and _ssh_host(alias[1]) in ("github.com", "ssh.github.com"):
        url = f"git@github.com:{alias[2]}"
    m = _GITHUB_RE.match(url)
    return m.group(1) if m else None


def _ask(prompt: str, secret: bool = False) -> str:
    """From the terminal, or one line of piped input. Tokens never go on the command line."""
    if not sys.stdin.isatty():
        return sys.stdin.readline().strip()
    return (getpass.getpass(prompt) if secret else input(prompt)).strip()


def _agent_name(given: str | None, saved: str) -> str:
    name = given or (saved if saved != "my-agent" else "")
    if not name:
        name = _ask("A name for your agent, like alice-agent: ")
    if not _NAME_RE.match(name):
        raise Stop("The agent name may only use letters, digits, - _ . (max 40). Nothing was saved.")
    return name


async def _approved(api: ServerApi, seconds: float) -> None:
    """Returns once a person approved this PC."""
    for _ in range(int(seconds / POLL_S) + 5):
        await asyncio.sleep(POLL_S)
        try:
            _, answer = await api.call("POST", "/v1/connect/poll", {})
        except ServerProblem as exc:
            if exc.unreachable:
                continue
            raise
        if answer["status"] == "approved":
            return
        if answer["status"] != "pending":
            break
    raise Stop("This PC wasn't approved: the code was refused or ran out. Run `coordbot connect` again.")


async def _pair(url: str, pc_name: str) -> str:
    """Ask for access and wait until a person approves it. Returns the working token."""
    token = "cbpc_" + secrets.token_hex(32)
    api = ServerApi(url, token)
    try:
        _, started = await api.call("POST", "/v1/connect", {
            "token_hash": hashlib.sha256(token.encode()).hexdigest(), "name": pc_name})
        code = _clean(started["code"], 20)
        print(ui.header("Approve this PC"))
        print(f"Open {url}, sign in with GitHub, and type this code:\n\n    {ui.style(code, 'bold')}\n")
        print(ui.info("Waiting for you to approve it there (Ctrl+C to stop)."))
        stop = threading.Event()
        # The link is our own address, not one the server sends. Its keys work while we wait.
        keys = asyncio.create_task(asyncio.to_thread(offer_link, url, stop))
        try:
            await _approved(api, started["expires_in"])
        finally:
            stop.set()
            await keys
        return token
    finally:
        await api.close()


async def _call(url: str, token: str, method: str, path: str, body: dict[str, Any] | None = None) -> dict[str, Any]:
    api = ServerApi(url, token)
    try:
        return (await api.call(method, path, body))[1]
    finally:
        await api.close()


async def _login(url: str, config: Path, use_token: bool, pc_name: str | None) -> tuple[str, dict[str, Any]]:
    """A working token for this server: the saved one, or a new one."""
    saved = load_servers(config).get(url)
    if saved and not use_token:
        try:
            return saved["token"], await _call(url, saved["token"], "GET", "/v1/me")
        except ServerProblem as exc:
            if exc.status != 401:
                raise
            print(ui.warn("This PC's access was revoked, so it has to be approved again."))
    if use_token:
        token = _ask(f"Token for this PC on {url} (hidden while you paste): ", secret=True)
        if not _TOKEN_RE.match(token):
            raise Stop("That isn't a coordbot PC token (it starts with cbpc_). Nothing was saved.")
    else:
        name = pc_name or platform.node().split(".")[0] or "my PC"
        token = await _pair(url, _clean(name, 64))
    return token, await _call(url, token, "GET", "/v1/me")


def _team_text(project: dict[str, Any], url: str) -> str:
    name = re.sub(r"[^A-Za-z0-9_.-]+", "-", project["name"].split("/")[-1])[:40] or "project"
    return (f"# coordbot settings for this project. Commit this file: it holds no secrets.\n"
            f'project = "{name}"\nserver = "{url}"\nserver_project = {int(project["id"])}\n\n'
            "# true = agents working on this project must coordinate\nrequired = true\n\n"
            f'# where teammates get coordbot\ninstall = "{INSTALL}"\n\n'
            "# Haiku reviews: see `coordbot haiku`\nhaiku_defense = false\nhaiku_preflight = false\n")


async def _connect_folder(url: str, token: str, folder: Path, team: Team | None) -> str:
    """Join the project of this folder's repository, and write team.toml if there is none."""
    repo = github_repo(folder)
    if repo is None:
        return ui.info("Run `coordbot connect` inside a project folder (a clone of a GitHub repository) to use "
                       "coordbot there.")
    try:
        project = (await _call(url, token, "POST", "/v1/projects/join", {"repo": repo}))["project"]
    except ServerProblem as exc:
        return ui.warn(f"This PC is connected, but {repo} isn't set up: {exc}")
    number, name = int(project["id"]), _clean(project["name"], 140)
    if team is not None and (team.server, team.server_project) == (url, number):
        return ui.ok(f"This folder is project {name}: you're ready.")
    if team is not None:
        if not team.server:
            return ui.warn(f"{team.path} uses a Discord channel, so I left it alone. To move the whole team to {name}, "
                           f"run: coordbot migrate {url}")
        now = f"project {team.server_project} on {team.server}"
        return ui.warn(f"{team.path} uses {now}, so I left it alone. To switch the whole team to {name}, set these in "
                       f'it and commit it:\n  server = "{url}"\n  server_project = {number}')
    code, top = run_git(["rev-parse", "--show-toplevel"], folder)
    path = (Path(top.strip()) if code == 0 else folder) / TEAM_DIR / TEAM_FILE
    path.parent.mkdir(exist_ok=True)
    path.write_text(_team_text({"id": number, "name": name}, url), encoding="utf-8")
    return ui.ok(f"This folder is project {name}. Commit and push {ui.value(f'{TEAM_DIR}/{TEAM_FILE}')}, then "
                 "teammates only run `coordbot connect` here.")


async def _connect(url: str, config: Path, folder: Path, team: Team | None, agent: str | None, use_token: bool,
                   pc_name: str | None) -> None:
    from .jumpstart import _read, write_settings

    token, me = await _login(url, config, use_token, pc_name)
    name = _agent_name(agent, str(_read(config).get("agent_name") or ""))
    try:
        path = save_server(config, url, token, int(me["pc"]["id"]))
        write_settings(config, agent_name=name)
    except (OSError, ValueError) as exc:
        raise Stop(f"Could not save your settings: {exc}") from None
    print(ui.ok(f"Connected to {ui.value(url)} as {ui.value(_clean(me['pc']['user'], 100))}, "
                f"PC {ui.value(_clean(me['pc']['name'], 64))}, agent {ui.value(name)}."))
    print(ui.info(f"Saved in {ui.value(path)} (secret: never share or commit it)."))
    if use_token:
        for p in me["projects"]:
            print(ui.info(f"Project {int(p['id'])}: {_clean(p['name'], 140)}"))
        return
    print(await _connect_folder(url, token, folder, team))
    team = load_team(folder)
    if team is not None and team.server == url and interactive() and not ui.is_agent():
        await _offer_discord(url, token, config, team, name)


async def _offer_discord(url: str, token: str, config: Path, team: Team, agent: str) -> None:
    from .discord_setup import guide
    from .jumpstart import JumpstartProblem, _read, confirm, write_settings

    if _read(config).get("discord") is not None:  # set up, or switched off on purpose
        return
    if team.discord_channel:
        wanted = confirm("This project's agents also post short descriptions to Discord. Set up your agent's bot?")
    else:
        wanted = confirm("Give your agent its own Discord bot too? It's optional.", default=False)
    if not wanted:
        write_settings(config, discord=False)  # so this isn't asked in every project
        print(ui.info("You can do that later with `coordbot discord`."))
        return
    try:
        await guide(url, token, config, team, agent)
    except (JumpstartProblem, ServerProblem, Stop) as exc:
        print(ui.warn(f"Discord isn't set up: {exc}\nEverything else is ready."))


def run_connect(url: str | None, config_path: Path | None = None, project: Path | None = None,
                agent_name: str | None = None, use_token: bool = False, pc_name: str | None = None) -> int:
    if not use_token and not interactive() and ui.is_agent():
        print(ui.err("Ask your user to run `coordbot connect` in a terminal: a person has to approve it."),
              file=sys.stderr)
        return 1
    try:
        team = load_team(project)
        try:
            address = server_url(url or (team.server if team else ""))
        except ConfigError as exc:
            raise Stop(f"{exc}\nUsage: coordbot connect https://your-server") from None
        folder = (project or Path.cwd()).expanduser()
        config = (config_path or default_config_path()).expanduser()
        asyncio.run(_connect(address, config, folder, team, agent_name, use_token, pc_name))
        return 0
    except (Stop, ServerProblem, ConfigError) as exc:
        print(ui.err(str(exc)), file=sys.stderr)
    except KeyboardInterrupt:
        print("Stopped. Nothing more was changed.")
    return 1
