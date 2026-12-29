"""Short descriptions in a Discord channel, for projects on a coordbot server.

The agent's own bot says in one line what happened. File names, branches, commits and the text of
messages stay on the server. Nothing is read from the channel, and trouble with Discord never stops
the work: the server decides who holds a lock.
"""

from __future__ import annotations

import asyncio
import json
from collections.abc import Awaitable, Callable
from typing import Any

import aiohttp

from . import ui
from .config import Config

API = "https://discord.com/api/v10"
USER_AGENT = "DiscordBot (https://github.com/luaily/coordbot-full, 1)"
MAX_TEXT = 200
NO_EMBEDS = 1 << 2
GIT = {"pull": "pulled", "push": "pushed", "branch": "switched branch", "merge": "merged"}


def describe(agent: str, type_: str, text: str, paths: list[str], details: dict[str, Any],
             change: str | None = None) -> str | None:
    """One line about an event, or None if it isn't worth one. Everything about the content is left out."""
    files = f" {len(paths)} file{'s' if len(paths) != 1 else ''}" if paths else ""
    said = ""
    if type_ == "lock":
        did, said = "locked" + files, text
    elif type_ == "release":
        if not paths or text.startswith("done:"):  # "finished" was said just before
            return None
        did = "released" + files
    elif type_ == "plan":
        did, said = "plans to change" + (files or " something"), text
    elif type_ == "done":
        did, said = "finished", text
    elif type_ == "git":
        did = GIT.get(str(details.get("action")), "used git")
    elif type_ == "contact":
        what = "answered" if details.get("decision") or details.get("kind") == "answer" else "sent a message to"
        did = f"{what} {details.get('to') or 'the team'}"
    else:
        return None
    for path in sorted(paths, key=len, reverse=True):
        said = said.replace(path, "a file")
    said = " ".join(said.split())
    if len(said) > MAX_TEXT:
        said = said[:MAX_TEXT - 1] + "…"
    return f"**{agent}** {did}" + (f": {said}" if said else "") + (f" · `{change}`" if change else "")


async def post(token: str, channel: int, text: str) -> str | None:
    """Send one line as the bot. Returns what went wrong, or None. Pings nobody."""
    body = {"content": text, "allowed_mentions": {"parse": []}, "flags": NO_EMBEDS}
    headers = {"Authorization": f"Bot {token}", "User-Agent": USER_AGENT}
    try:
        # Its own connection: the one to our server carries this PC's coordbot token.
        async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=5)) as http, \
                http.post(f"{API}/channels/{channel}/messages", json=body, headers=headers,
                          allow_redirects=False) as r:
            status = r.status
    except (aiohttp.ClientError, asyncio.TimeoutError, OSError) as exc:
        return f"can't reach Discord ({type(exc).__name__})"
    if status < 300:
        return None
    return {401: "Discord rejected the bot's token", 403: "the bot may not write in that channel",
            404: "the bot can't see that channel"}.get(status, f"Discord answered with error {status}")


class DiscordNotes:
    """Posts for one agent session, and shows its bot online while the session is."""

    def __init__(self, cfg: Config) -> None:
        self.login = cfg.discord
        self.agent, self.statuses = cfg.agent_name, cfg.statuses
        self._waiting: list[str] = []
        self._warned = False
        self._client: Any = None
        self._task: asyncio.Task[None] | None = None

    def add(self, type_: str, text: str, paths: list[str], details: dict[str, Any] | None = None,
            change: str | None = None) -> None:
        line = describe(self.agent, type_, text, paths, details or {}, change) if self.login else None
        if line:
            self._waiting.append(line)

    async def send(self) -> None:
        while self.login and self._waiting:
            why = await post(self.login.token, self.login.channel, self._waiting.pop(0))
            if why:
                self._waiting.clear()  # old news helps nobody
                self._warn(f"Couldn't post to Discord: {why}. Your work isn't affected.")

    def _warn(self, text: str) -> None:
        if not self._warned:
            self._warned = True
            ui.say(ui.warn(text))

    # ----- shown online -----
    def go_online(self, on_bot: Callable[[dict[str, Any]], Awaitable[None]]) -> None:
        """Connect in the background. `on_bot` gets the bot's name, picture and ids."""
        if self.login and (self._task is None or self._task.done()):
            self._task = asyncio.ensure_future(self._stay_online(self.login.token, on_bot))

    async def _stay_online(self, token: str, on_bot: Callable[[dict[str, Any]], Awaitable[None]]) -> None:
        import discord

        from .status import pick_status

        status = pick_status(self.statuses)
        client = self._client = discord.Client(
            intents=discord.Intents.none(), activity=discord.CustomActivity(name=status) if status else None)

        @client.event
        async def on_ready() -> None:
            me = client.user
            if me is not None:
                await on_bot({"id": me.id, "client_id": client.application_id or me.id, "name": me.name,
                              "avatar": me.avatar.key if me.avatar else None})

        try:
            await client.start(token)
        except Exception as exc:  # noqa: BLE001 - being shown online is a nicety
            self._warn(f"Your bot isn't shown online in Discord ({type(exc).__name__}). Your work isn't affected.")
        finally:
            await client.close()

    async def stop(self) -> None:
        if self._task is not None:
            self._task.cancel()
            await asyncio.gather(self._task, return_exceptions=True)
            self._task = None


def bot_key(agent: str, bot: dict[str, Any]) -> str:
    """Changes whenever the server should hear about the bot again."""
    return json.dumps([agent, bot], sort_keys=True)
