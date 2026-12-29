"""`coordbot migrate`: move a project from its Discord channel (coordbot minimal) to a coordbot server.

Locks live in one place only. So this stops while anybody still holds one in the channel, and it
turns `channel_id` into a comment: a teammate who pulls the new team.toml but still runs coordbot
minimal gets an error instead of a second, separate set of locks.
"""

from __future__ import annotations

import asyncio
import re
import sys
import tomllib
from pathlib import Path

from . import ui
from .config import Config, ConfigError, Team, default_config_path, load_config, load_team, save_server, server_url
from .connect import INSTALL, Stop, _call, _login, github_repo
from .db import Database
from .discord_client import DiscordProblem
from .gitcheck import run_git
from .links import interactive
from .server_client import ServerProblem, _clean

MINIMAL = "github.com/luaily/ClaudeCoordbot"
NEWS = ("This project is moving to coordbot full, so locks in this channel stop counting. Finish or release your "
        f"work here, pull the new .coordbot/team.toml, then run: uv tool install --force git+{INSTALL} and "
        "coordbot connect")


def moved_team_text(text: str, url: str, project: int, today: str, keep_channel: bool = False) -> str:
    """team.toml with the server in place of the channel. Everything else stays."""
    channel = re.compile(r"(?m)^channel_id[ \t]*=[ \t]*(\d+).*$")
    found = channel.search(text)
    if not found:
        raise Stop("I couldn't find the channel_id line in team.toml. Nothing was changed.")
    text = channel.sub(
        f'server = "{url}"\nserver_project = {project}\n'
        + (f"# the agents' bots post short descriptions here\ndiscord_channel = {found.group(1)}\n"
           if keep_channel else "") +
        f"# Moved from Discord on {today}. If your coordbot asks for a channel_id here, it is the old one: run\n"
        f"# uv tool install --force git+{INSTALL}\n"
        f"# and then: coordbot connect\n# channel_id was {found.group(1)}", text, count=1)
    return text.replace(MINIMAL, INSTALL.removeprefix("https://"))


async def _held_in_channel(cfg: Config, db: Database) -> list[str]:
    """Who holds what in the channel right now."""
    from . import cli

    await cli.execute(cfg, db, cli.build_parser().parse_args(["sync"]), capture=True)
    return [f"{lock.path} ({lock.agent})" for lock in db.active_locks()]


async def _tell_channel(cfg: Config, db: Database) -> None:
    from . import cli

    args = ["contact", "all", NEWS, "--kind", "info", "--channel", "--user-approved"]
    await cli.execute(cfg, db, cli.build_parser().parse_args(args), capture=True)


async def _bring_bot(url: str, token: str, cfg: Config, config: Path) -> bool:
    """The agent keeps its bot's name and picture. True: it also keeps writing to the channel."""
    from .discord_setup import bot_details, tell_server
    from .jumpstart import JumpstartProblem, confirm, write_settings

    try:
        bot = bot_details(cfg.bot_token)
        await tell_server(url, token, cfg.agent_name, bot)
    except (JumpstartProblem, ServerProblem) as exc:
        print(ui.warn(f"Your bot's details didn't come along: {exc}\nRun `coordbot discord` later."))
        return False
    print(ui.ok(f"Brought over your bot {ui.value(bot['name'])}: name, picture and client ID {bot['client_id']}. "
                "Its token stays on this PC."))
    keep = confirm("Should the agents still post short descriptions in the Discord channel? File names and messages "
                   "stay on the server.")
    write_settings(config, discord=True)
    return keep


def _today() -> str:
    from datetime import date

    return date.today().isoformat()


async def _migrate(url: str, config: Path, project: Path | None, team: Team, force: bool) -> None:
    from .jumpstart import confirm

    folder = team.path.parent.parent
    repo = github_repo(folder)
    if repo is None:
        raise Stop("This project's `origin` isn't on GitHub, and the server needs that to know who may use it.")
    code, changed = run_git(["status", "--porcelain", "--", str(team.path)], folder)
    if code == 0 and changed.strip():
        raise Stop(f"{team.path} has changes that aren't committed. Commit them first, so this can be undone.")

    cfg = db = None
    try:
        try:
            cfg = load_config(config, project)
            db = Database(cfg.db_path)
            held = await _held_in_channel(cfg, db)
        except (ConfigError, DiscordProblem) as exc:
            if not force:
                raise Stop(f"I can't read the Discord channel, so I don't know whether somebody holds files: {exc}\n"
                           "If you are sure nobody is working, run it again with --force.") from None
            held, cfg = [], None
        if held and not force:
            raise Stop("These files are still locked in the Discord channel:\n  " + "\n  ".join(held) +
                       "\nLet that work finish (or release it), then run this again.")
        unanswered = len(db.inbox()) if db is not None else 0

        print(ui.header(f"Move {repo} to {url}"))
        print("  1. Connect this PC to the server and set up the project there.\n"
              f"  2. Change {team.path}: the server takes the channel's place.\n"
              "  3. Bring over your bot's name, picture and client ID.\n"
              "  4. Tell the agents in the Discord channel, if you want.\n"
              "Nothing is committed. Old messages stay in Discord.")
        if held:
            print(ui.warn("Still locked in the channel: " + ", ".join(held)))
        if unanswered:
            print(ui.warn(f"{unanswered} messages from Discord aren't answered yet. After this, "
                          "`coordbot inbox` shows only the server's."))
        if not confirm("Go on?", default=False):
            raise Stop("Nothing was changed.")

        token, me = await _login(url, config, False, None)
        save_server(config, url, token, int(me["pc"]["id"]))
        try:
            joined = (await _call(url, token, "POST", "/v1/projects/join", {"repo": repo}))["project"]
        except ServerProblem as exc:
            raise Stop(f"This PC is connected, but {repo} isn't set up on the server: {exc}\n"
                       "The project still uses Discord. Fix this, then run it again.") from None
        number = int(joined["id"])

        keep = await _bring_bot(url, token, cfg, config) if cfg is not None else False
        text = moved_team_text(team.path.read_text(encoding="utf-8"), url, number, _today(), keep)
        after = tomllib.loads(text)
        if (after.get("server"), after.get("server_project"), after.get("channel_id")) != (url, number, None):
            raise Stop("team.toml has an unusual layout, so I left it alone. The guide shows the lines to change.")
        team.path.write_text(text, encoding="utf-8")
        print(ui.ok(f"{ui.value(team.path)} now uses project {_clean(joined['name'], 140)} on {ui.value(url)}."))
        files = [".coordbot/team.toml"]
        mcp = folder / ".mcp.json"
        if mcp.is_file():
            old = mcp.read_text(encoding="utf-8")
            if f"git+https://{MINIMAL}" in old:
                mcp.write_text(old.replace(f"git+https://{MINIMAL}", f"git+{INSTALL}"), encoding="utf-8")
                files.append(".mcp.json")
                print(ui.ok(f"{ui.value(mcp)} now starts coordbot full."))

        if cfg is not None and db is not None and confirm("Tell every agent in the Discord channel about the move?"):
            try:
                await _tell_channel(cfg, db)
                print(ui.ok("Told the channel."))
            except DiscordProblem as exc:
                print(ui.warn(f"Couldn't post in the channel, so tell your team yourself: {exc}"))
        print(ui.header("What is left"))
        print(f"  1. git add {' '.join(files)}, commit and push.\n"
              f"  2. Each teammate pulls, then runs: uv tool install --force git+{INSTALL}\n"
              "     and in the project: coordbot connect\n"
              "  3. Restart your agents.\n"
              f"To undo it before you commit: git checkout -- {' '.join(files)}")
    finally:
        if db is not None:
            db.close()


def run_migrate(url: str | None, config_path: Path | None = None, project: Path | None = None,
                force: bool = False) -> int:
    if not interactive() or ui.is_agent():
        print(ui.err("Ask your user to run `coordbot migrate` in a terminal: a person has to approve it."),
              file=sys.stderr)
        return 1
    try:
        team = load_team(project)
        if team is None:
            raise Stop("This project doesn't use coordbot yet. Run `coordbot connect https://your-server` instead.")
        if team.server:
            raise Stop(f"This project already uses {team.server}. Run `coordbot connect` to connect this PC.")
        if not url:
            raise Stop("Usage: coordbot migrate https://your-server")
        config = (config_path or default_config_path()).expanduser()
        asyncio.run(_migrate(server_url(url), config, project, team, force))
        return 0
    except (Stop, ServerProblem, ConfigError, OSError) as exc:
        print(ui.err(str(exc)), file=sys.stderr)
    except (KeyboardInterrupt, EOFError):
        print("Stopped. Run it again any time.")
    return 1
