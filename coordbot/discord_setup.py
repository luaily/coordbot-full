"""`coordbot discord`: give an agent its own Discord bot, in a project on a coordbot server.

The server gets the bot's name, picture and ids, so the website can show them. The bot's token is
saved in the personal settings on this PC and is only ever sent to Discord. If the project has a
channel for it, the bot also posts short descriptions there (see discord_notes.py).
"""

from __future__ import annotations

import asyncio
import getpass
import sys
from pathlib import Path
from typing import Any

from . import ui
from .config import (Config, ConfigError, Team, default_config_path, has_bot_token, load_config, load_servers,
                     load_team)
from .connect import Stop, _call
from .discord_notes import post
from .jumpstart import (APP_URL, PORTAL, JumpstartProblem, _get, _read, ask_channel, confirm, show_link, wait,
                        write_settings)
from .links import interactive
from .oauth import ME_URL, set_team_value
from .server_client import ServerProblem, _clean

STEPS = 3
PERMISSIONS = (1 << 10) | (1 << 11)  # View Channel, Send Messages


def bot_details(token: str) -> dict[str, Any]:
    """Name, picture and ids of the bot behind a token, as Discord tells them."""
    me, app = _get(ME_URL, token), _get(APP_URL, token)
    avatar = me.get("avatar")
    return {"id": int(me["id"]), "client_id": int(app["id"]),  # type: ignore[call-overload]
            "name": _clean(me.get("username"), 64), "avatar": avatar if isinstance(avatar, str) else None}


def saved_bot(config: Path) -> tuple[str, dict[str, Any]] | None:
    """The bot in this PC's settings, if its token still works."""
    data = _read(config)
    if not has_bot_token(data):
        return None
    token = str(data["bot_token"]).strip()
    try:
        return token, bot_details(token)
    except JumpstartProblem:
        return None


async def tell_server(url: str, pc_token: str, agent: str, bot: dict[str, Any] | None) -> None:
    await _call(url, pc_token, "PUT", "/v1/agent", {"agent": agent, "bot": bot})


def _head(n: int, title: str) -> None:
    print(ui.lines([ui.blank(), ui.step(n, STEPS, title)]))


def _new_bot(config: Path) -> tuple[str, dict[str, Any]]:
    _head(1, "Create the bot")
    print("In the Discord Developer Portal:\n"
          "  1. Click New Application. Its name and picture are what people see for your agent.\n"
          "  2. Open Bot, click Reset Token, then Copy.")
    show_link(PORTAL, interactive())
    _head(2, "Paste its token")
    print("It is saved on this PC only. The coordbot server never gets it.")
    for _ in range(3):
        token = getpass.getpass("Bot token (hidden, nothing shows as you paste): ").strip()
        if not token:
            break
        try:
            bot = bot_details(token)
        except JumpstartProblem as exc:
            print(ui.err(str(exc)))
            continue
        write_settings(config, bot_token=token)
        return token, bot
    raise Stop("No working token, so nothing was set up. Run `coordbot discord` to try again.")


async def guide(url: str, pc_token: str, config: Path, team: Team, agent: str) -> None:
    """The whole setup. Finished steps are skipped, so it is safe to run again."""
    print(ui.header(f"Discord bot for {agent}"))
    found = saved_bot(config)
    if found and confirm(f"This PC already has the bot {found[1]['name']}. Use it?"):
        token, bot = found
    else:
        token, bot = _new_bot(config)
    await tell_server(url, pc_token, agent, bot)
    print(ui.ok(f"{ui.value(agent)} now has the name and picture of {ui.value(bot['name'])} on {ui.value(url)}."))

    _head(3, "Choose a channel (optional)")
    channel = team.discord_channel
    if channel:
        print(ui.ok(f"This project already uses channel {ui.value(channel)}."))
    else:
        print("Your bot can post a short description when your agent plans, locks, finishes or releases something.\n"
              "File names, branches, commits and messages stay on the server.")
        if not confirm("Use a Discord channel for that? It counts for everyone in this project.", default=False):
            write_settings(config, discord=True)
            print(ui.ok("Done. You can add a channel later: run `coordbot discord` again."))
            return
        channel = ask_channel()
    invite = (f"https://discord.com/oauth2/authorize?client_id={bot['client_id']}&permissions={PERMISSIONS}"
              "&scope=bot")
    while why := await post(token, channel, f"**{agent}** will post short descriptions of its work here. "
                                            f"The details are on {url}"):
        print(ui.warn(f"It can't post there yet: {why}."))
        print("Open this link, pick your server and click Authorize. In a private channel, also give the bot access.")
        show_link(invite, interactive())
        wait("Press Enter once the bot is invited")
        if not confirm("Try again?"):
            raise Stop("The channel wasn't set up. Run `coordbot discord` to continue.")
    write_settings(config, discord=True)
    print(ui.ok("Your bot said hello in the channel."))
    if channel != team.discord_channel:
        set_team_value(team.path, "discord_channel", str(channel))
        print(ui.info(f"Commit and push {ui.value(team.path)}, so your team's bots use the channel too."))
    print(ui.info("Restart your agent to see its bot online."))


async def _off(cfg: Config, config: Path) -> None:
    assert cfg.server is not None
    write_settings(config, discord=False)
    print(ui.ok("Your agent doesn't use Discord on this PC any more."))
    await tell_server(cfg.server.url, cfg.server.token, cfg.agent_name, None)
    print(ui.ok("The website shows your own picture for it again."))
    print(ui.info(f"The bot's token is still in {config}. Remove it there if you don't need it."))


def run_discord(config_path: Path | None = None, project: Path | None = None, off: bool = False) -> int:
    if not off and (not interactive() or ui.is_agent()):
        print(ui.err("Ask your user to run `coordbot discord` in a terminal: it asks for their bot's token."),
              file=sys.stderr)
        return 1
    try:
        team = load_team(project)
        if team is None or not team.server:
            raise Stop("This is for projects on a coordbot server. " + (
                "This one uses a Discord channel directly: run `coordbot jumpstart` to set up its bot." if team
                else "Run `coordbot connect https://your-server` in the project folder first."))
        config = (config_path or default_config_path()).expanduser()
        if team.server not in load_servers(config):
            raise Stop("This PC isn't connected yet. Run `coordbot connect` first.")
        cfg = load_config(config, project)
        assert cfg.server is not None
        asyncio.run(_off(cfg, config) if off
                    else guide(cfg.server.url, cfg.server.token, config, team, cfg.agent_name))
        return 0
    except (Stop, ServerProblem, ConfigError, JumpstartProblem, OSError) as exc:
        print(ui.err(str(exc)), file=sys.stderr)
    except (KeyboardInterrupt, EOFError):
        print("Stopped. Run `coordbot discord` again any time.")
    return 1
