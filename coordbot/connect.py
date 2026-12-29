"""`coordbot connect`: save this PC's token for a coordbot server and check that it works.

Until the server has sign-in, whoever runs it makes the token (see server/README.md).
"""

from __future__ import annotations

import asyncio
import getpass
import re
import sys
from pathlib import Path
from typing import Any

from . import ui
from .config import (_NAME_RE, ConfigError, default_config_path, load_team, save_server, server_url)
from .server_client import ServerApi, ServerProblem, _clean

_TOKEN_RE = re.compile(r"^cbpc_[0-9a-f]{64}$")


async def _me(url: str, token: str) -> dict[str, Any]:
    api = ServerApi(url, token)
    try:
        return (await api.call("GET", "/v1/me"))[1]
    finally:
        await api.close()


def _ask(prompt: str, secret: bool = False) -> str:
    """From the terminal, or one line of piped input. Tokens never go on the command line."""
    if not sys.stdin.isatty():
        return sys.stdin.readline().strip()
    return (getpass.getpass(prompt) if secret else input(prompt)).strip()


def run_connect(url: str | None, config_path: Path | None = None, project: Path | None = None,
                agent_name: str | None = None) -> int:
    from .jumpstart import _read, write_settings

    path = (config_path or default_config_path()).expanduser()
    try:
        team = load_team(project)
        address = server_url(url or (team.server if team else ""))
    except ConfigError as exc:
        print(ui.err(f"{exc}\nUsage: coordbot connect https://your-server"), file=sys.stderr)
        return 1
    token = _ask(f"Token for this PC on {address} (hidden while you paste): ", secret=True)
    if not _TOKEN_RE.match(token):
        print(ui.err("That isn't a coordbot PC token (it starts with cbpc_). Nothing was saved."), file=sys.stderr)
        return 1
    try:
        me = asyncio.run(_me(address, token))
    except ServerProblem as exc:
        print(ui.err(f"{exc} Nothing was saved."), file=sys.stderr)
        return 1

    name = agent_name or str(_read(path).get("agent_name") or "")
    if not name or name == "my-agent":
        name = _ask("A name for your agent, like alice-agent: ")
    if not _NAME_RE.match(name):
        print(ui.err("The agent name may only use letters, digits, - _ . (max 40). Nothing was saved."), file=sys.stderr)
        return 1
    try:
        saved = save_server(path, address, token, int(me["pc"]["id"]))
        write_settings(path, agent_name=name)
    except (OSError, ValueError, ConfigError) as exc:
        print(ui.err(f"Could not save your settings: {exc}"), file=sys.stderr)
        return 1

    projects = {int(p["id"]): _clean(p["name"], 60) for p in me["projects"]}
    rows = [ui.ok(f"Connected to {ui.value(address)} as {ui.value(_clean(me['pc']['user'], 64))}, "
                  f"PC {ui.value(_clean(me['pc']['name'], 64))}, agent {ui.value(name)}."),
            ui.info(f"Saved in {ui.value(saved)} (secret: never share or commit it).")]
    rows += [ui.info(f"Project {i}: {n}") for i, n in sorted(projects.items())] or \
        [ui.warn("Your account isn't in any project on this server yet.")]
    if team is not None and team.server == address:
        if team.server_project in projects:
            rows.append(ui.ok(f"This folder uses project {team.server_project}: you're ready."))
        else:
            rows.append(ui.warn(f"This folder uses project {team.server_project}, which you aren't in."))
    else:
        rows.append(ui.info("To use one in a project folder, put this in its .coordbot/team.toml:\n"
                            f'  server = "{address}"\n  server_project = {min(projects, default=1)}'))
    print(ui.lines(rows))
    return 0
