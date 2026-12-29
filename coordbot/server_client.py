"""Talking to a coordbot server: requests, the offline queue and the live connection.

The server decides who holds a lock. Everything else (plans, notices, messages, releases) goes
through a queue in the local database, so it is sent in order, once, even after an outage.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import random
import time
import uuid
from typing import Any

import aiohttp

from . import signing, ui
from .config import Config
from .db import Database
from .discord_notes import DiscordNotes, bot_key
from .locks import Lock
from .problems import ConnectionProblem
from .protocol import CONTACT_KINDS, CONTEXT_KINDS, DECISIONS, GIT_ACTIONS, MAX_BRANCH, MAX_NAME, TYPES, CoordEvent, valid_change_id

MAX_TEXT = 1000  # characters; the server allows 4096 bytes and a character takes at most 4
PAGE = 200  # events per request
FIRST_SYNC = 500  # a new PC starts with about this much history
LATE_AFTER_S = 120  # a message sent later than this says so
DROP_AFTER_S = 7 * 86400  # no lock lives longer, and older news helps nobody
LEASE_S = 30  # longer than one request can take
SILENT_S = 90  # the server pings every 30 s


class ServerProblem(ConnectionProblem):
    """`unreachable`: trying again later can work. Otherwise the server refused the request."""

    def __init__(self, message: str, unreachable: bool = False, status: int = 0) -> None:
        super().__init__(message)
        self.unreachable, self.status = unreachable, status


def author_id(pc_id: int, session: str) -> int:
    """One number for one agent session on one PC: the local database keeps authors as integers."""
    return int.from_bytes(hashlib.sha256(f"{pc_id}:{session}".encode()).digest()[:8], "big") >> 1


def _clean(value: Any, limit: int) -> str:
    """Text from other people: one line, no control characters (they could drive a terminal)."""
    if not isinstance(value, str):
        return ""
    return "".join(c for c in " ".join(value.split()) if c.isprintable())[:limit]


def _why(exc: Exception) -> str:
    return "timed out" if isinstance(exc, asyncio.TimeoutError) else "no connection"


class ServerApi:
    """Requests to one server with one PC's token."""

    def __init__(self, url: str, token: str) -> None:
        self.url, self._token = url, token
        self._http: aiohttp.ClientSession | None = None

    @property
    def http(self) -> aiohttp.ClientSession:
        if self._http is None or self._http.closed:
            self._http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {self._token}"},
                                               timeout=aiohttp.ClientTimeout(total=15, connect=8))
        return self._http

    async def close(self) -> None:
        if self._http is not None:
            await self._http.close()

    def unreachable(self, why: str) -> ServerProblem:
        return ServerProblem(f"Can't reach the coordbot server at {self.url} ({why}).", unreachable=True)

    def refused(self, status: int, message: str = "") -> ServerProblem:
        if status == 401:
            return ServerProblem(f"The server at {self.url} doesn't accept this PC (its access was revoked or the "
                                 "token is wrong). Run `coordbot connect` again.", status=status)
        if status == 404:
            return ServerProblem("This PC's account isn't in this project on the server, or the project doesn't exist "
                                 "(check server_project in .coordbot/team.toml).", status=status)
        return ServerProblem(message or f"The server answered with error {status}.",
                             unreachable=status >= 500 or status == 429, status=status)

    async def call(self, method: str, path: str, body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
        """(status, answer). Only 409 (a lock conflict) is returned as an answer; other errors are raised."""
        try:
            # Never follow a redirect: it could carry the token to another address.
            async with self.http.request(method, self.url + path, json=body, allow_redirects=False) as r:
                status, raw = r.status, await r.read()
        except (aiohttp.ClientError, asyncio.TimeoutError, OSError) as exc:
            raise self.unreachable(_why(exc)) from None
        try:
            data = json.loads(raw)
        except ValueError:
            data = None
        if not isinstance(data, dict):
            if status >= 400:
                raise self.refused(status)
            raise self.unreachable("the answer isn't from a coordbot server")
        if status != 409 and status >= 300:
            raise self.refused(status, _clean(data.get("error"), 300))
        return status, data


class ServerSession:
    """One project on the server. Works for a single command, and as a live connection (`start`)."""

    def __init__(self, cfg: Config, db: Database) -> None:
        assert cfg.server is not None
        self.cfg, self.db, self.login = cfg, db, cfg.server
        self.api = ServerApi(self.login.url, self.login.token)
        self.base = f"/v1/projects/{self.login.project}"
        self.own_id = author_id(self.login.pc_id, self.login.session)
        self.who = {"agent": cfg.agent_name, "session": self.login.session}
        self.db.set_meta("own_id", str(self.own_id))
        self.notes = DiscordNotes(cfg)
        self.present: list[dict[str, str]] = []  # who was online at the last sync
        self.problem: ServerProblem | None = None
        self.last_activity = time.monotonic()
        self._seen_stamp = time.time()
        self._flushing = asyncio.Lock()
        self._live = False
        self._tried = asyncio.Event()  # the first connection attempt finished
        self._retry_now = asyncio.Event()
        self._task: asyncio.Task[None] | None = None

    async def close(self) -> None:
        await self.api.close()

    # ----- reading -----
    async def sync(self) -> None:
        """Send what is queued, then read new events and the current locks."""
        await self.flush()
        await self.pull()

    async def pull(self) -> None:
        state = await self._state()
        newest, after = int(state["newest_event"]), self.db.last_seen_id()
        if after is not None and newest < after:  # the server was reset or restored: its ids start over
            self.db.clear_history()
            after = None
        cursor = max(0, newest - FIRST_SYNC) if after is None else after
        while True:
            _, page = await self.api.call("GET", f"{self.base}/events?after={cursor}&limit={PAGE}")
            for event in page["events"]:
                self.ingest(event)
                cursor = int(event["id"])
            self.db.bump_last_seen(cursor)
            if len(page["events"]) < PAGE:
                break
        self._retry_now.set()

    async def _state(self) -> dict[str, Any]:
        _, state = await self.api.call("GET", f"{self.base}/state")
        shift = time.time() - state["now"]  # expiry is on the server's clock
        self.db.replace_locks([self._lock(lk, shift) for lk in state["locks"]])
        self.present = [{k: _clean(p.get(k), 64) for k in ("agent", "user", "pc")} for p in state["online"]]
        return state

    def _lock(self, lk: dict[str, Any], shift: float = 0) -> Lock:
        return Lock(int(lk["id"]), _clean(lk["path"], 260), author_id(lk["pc_id"], lk["session"]),
                    _clean(lk["agent"], MAX_NAME), str(lk["id"]), _clean(lk["reason"], MAX_TEXT),
                    lk["created_at"] + shift, lk["expires_at"] + shift, None, _clean(lk["user"], MAX_NAME),
                    valid_change_id(lk.get("change")) or "")

    def ingest(self, e: dict[str, Any]) -> bool:
        """Store one event. Its text is data only; nothing here acts on it."""
        type_ = e.get("type")
        if type_ not in TYPES:
            return False  # from a newer client

        def one_of(key: str, allowed: Any) -> str | None:
            return e[key] if e.get(key) in allowed else None

        id_, ts, author = int(e["id"]), float(e["ts"]), author_id(e["pc_id"], e["session"])
        kinds = {"context": CONTEXT_KINDS, "contact": CONTACT_KINDS}.get(type_, ())
        files = tuple(f for f in (_clean(p, 260) for p in e.get("paths") or []) if f)
        ev = CoordEvent(type_, _clean(e["agent"], MAX_NAME), str(id_), files, _clean(e.get("text"), MAX_TEXT + 100),
                        None, _clean(e.get("commit"), 100) or None, False, ts, one_of("kind", kinds),
                        one_of("action", GIT_ACTIONS), _clean(e.get("branch"), MAX_BRANCH) or None,
                        _clean(e.get("to"), MAX_NAME) or None, None, one_of("decision", DECISIONS),
                        valid_change_id(e.get("change")),
                        signed=signing.VERIFIED if e.get("signed") else "")
        self.db.insert_event(id_, author, ev, ts)
        if author == self.own_id:
            self.db.insert_own_action(id_, type_, ev.text, list(files), ev.commit, ts)
        elif type_ == "contact" and (ev.to or "").lower() in (self.cfg.agent_name.lower(), "all"):
            self.db.add_inbox({"msg_id": id_, "from_id": author, "from_agent": ev.agent,
                               "from_human": _clean(e.get("user"), MAX_NAME), "kind": ev.kind or "info",
                               "text": ev.text, "uid": str(id_), "decision": ev.decision, "files": list(files),
                               "ts": ts})
        return True

    def _signed(self, type_: str, body: dict[str, Any]) -> dict[str, Any]:
        """Signed when it is sent, not when it is queued: the server refuses old signatures."""
        try:
            return signing.signed_body(self.cfg, type_, body)
        except signing.KeyProblem as exc:
            raise ServerProblem(str(exc)) from None

    # ----- locks -----
    async def lock(self, files: list[str], reason: str, ttl: int, change: str | None = None) -> list[Lock]:
        """Take all of `files`, or none: returns the locks in the way (empty = granted)."""
        await self.flush()  # a release waiting in the queue must not undo this lock later
        body = self._signed("lock", {**self.who, "paths": files, "reason": _clean(reason, MAX_TEXT),
                                     "ttl_minutes": ttl, "change": change})
        status, data = await self.api.call("POST", f"{self.base}/locks", body)
        if status == 409:
            return [self._lock(lk) for lk in data["conflicts"]]
        self.notes.add("lock", reason, files, change=change)
        await self.notes.send()
        await self._refresh()
        return []

    async def release(self, files: list[str], all_: bool, every_session: bool, reason: str,
                      change: str | None = None) -> list[str] | None:
        """Release our locks. Returns what was released, or None when it is queued."""
        done = await self._deliver("release", {**self.who, "paths": [] if all_ else files, "all": all_,
                                               "every_session": every_session, "reason": _clean(reason, MAX_TEXT), "change": change})
        return None if done is None else [_clean(p, 260) for p in done.get("released", [])]

    # ----- messages -----
    async def post_event(self, type_: str, text: str, files: list[str], change: str | None = None,
                         **details: Any) -> dict[str, Any]:
        done = await self._deliver("event", {
            **self.who, "type": type_, "text": _clean(text, MAX_TEXT), "paths": files,
            "client_id": uuid.uuid4().hex, "change": change, "details": {k: v for k, v in details.items() if v}})
        return {"message_id": (done or {}).get("event_id"), "files": files, "queued": done is None}

    async def _deliver(self, kind: str, body: dict[str, Any]) -> dict[str, Any] | None:
        """Queue it and send the queue. Returns the server's answer, or None while it has to wait."""
        row = self.db.outbox_add(kind, body)
        try:
            answers = await self.flush()
        except ServerProblem as exc:
            if exc.unreachable:
                return None
            self.db.outbox_remove(row)  # reported as failed, so it must not go out later
            raise
        answer = answers.get(row, {})  # empty: another coordbot process sent it for us
        if isinstance(answer, ServerProblem):
            raise answer
        await self._refresh()
        return answer

    async def _refresh(self) -> None:
        """Show our own change in the local data. The change itself is already made."""
        try:
            await self.pull()
        except ServerProblem:
            pass

    async def flush(self) -> dict[int, dict[str, Any] | ServerProblem]:
        """Send queued messages, oldest first. Only one process at a time, so their order holds."""
        answers: dict[int, dict[str, Any] | ServerProblem] = {}
        async with self._flushing:
            owner = uuid.uuid4().hex
            give_up = time.monotonic() + 10
            try:
                while self.db.outbox_first() is not None:
                    if not self.db.take_lease("outbox", owner, LEASE_S):
                        if time.monotonic() > give_up:
                            raise ServerProblem("Another coordbot process is still sending saved messages. "
                                                "Try again in a moment.", unreachable=True)
                        await asyncio.sleep(0.2)
                        continue
                    first = self.db.outbox_first()  # again: someone may have sent it before we got the lease
                    if first is not None:
                        answers[first[0]] = await self._send(*first)
                        self.db.outbox_remove(first[0])
            finally:
                self.db.drop_lease("outbox", owner)
        await self.notes.send()
        return answers

    async def _send(self, row: int, kind: str, body: dict[str, Any], ts: float) -> dict[str, Any] | ServerProblem:
        """Send one queued item. A refusal of the item itself is returned; anything else is raised."""
        age = time.time() - ts
        if age > DROP_AFTER_S:
            ui.say(ui.warn(f"Dropped a saved {body.get('type', kind)} message: it is more than 7 days old."))
            return {}
        if kind == "event" and age > LATE_AFTER_S:
            body = {**body, "text": f"(sent late, written {int(age // 60)} min earlier) {body['text']}"}
        try:
            _, data = await self.api.call("POST", self.base + ("/events" if kind == "event" else "/locks/release"),
                                          self._signed(body.get("type", kind), body))
            if age <= LATE_AFTER_S and kind == "release":
                self.notes.add("release", body["reason"], data.get("released", []), change=body.get("change"))
            elif age <= LATE_AFTER_S and data.get("new", True):
                self.notes.add(body["type"], body["text"], body["paths"], body["details"], body.get("change"))
            return data
        except ServerProblem as exc:
            if exc.unreachable or exc.status in (401, 403, 404):
                raise
            if age > 1:
                ui.say(ui.warn(f"The server refused a saved {body.get('type', kind)} message: {exc}"))
            return exc

    # ----- live connection -----
    @property
    def online(self) -> bool:
        return self._live

    @property
    def running(self) -> bool:
        """Connected, or trying to get back."""
        return self._task is not None and not self._task.done()

    def touch(self) -> None:
        self.last_activity = time.monotonic()

    async def start(self, timeout: float = 30) -> None:
        """Connect and stay connected. Raises if the first attempt fails; an outage is retried anyway."""
        self.touch()
        if self._live:
            return
        if not self.running:
            self.problem = None
            self._tried.clear()
            self._task = asyncio.ensure_future(self._run())
        self.notes.go_online(self._tell_bot)
        try:
            await asyncio.wait_for(self._tried.wait(), timeout)
        except asyncio.TimeoutError:
            raise self.api.unreachable("timed out") from None
        if self.problem is not None:
            raise self.problem

    async def _tell_bot(self, bot: dict[str, Any]) -> None:
        """The website shows the agent with its bot's name and picture. Only sent when they changed."""
        key = bot_key(self.cfg.agent_name, bot)
        if self.db.get_meta("bot_on_server") == key:
            return
        try:
            await self.api.call("PUT", "/v1/agent", {"agent": self.cfg.agent_name, "bot": bot})
            self.db.set_meta("bot_on_server", key)
        except ServerProblem:
            pass  # next time

    async def _run(self) -> None:
        delay = 1.0
        while True:
            try:
                await self._stay_connected()
                self.problem = self.api.unreachable("the connection closed")
            except ServerProblem as exc:
                self.problem = exc
            except Exception as exc:  # noqa: BLE001 - one bad answer must not end the live connection
                self.problem = self.api.unreachable(type(exc).__name__)
            if self._live:  # it worked until now, so try again soon
                delay = 1.0
            self._live = False
            self._tried.set()
            if not self.problem.unreachable:
                return
            self._retry_now.clear()
            try:  # random, so that everyone doesn't come back at the same instant after a restart
                await asyncio.wait_for(self._retry_now.wait(), delay * random.uniform(0.5, 1))
            except asyncio.TimeoutError:
                pass
            delay = min(delay * 2, 60)

    async def _stay_connected(self) -> None:
        url = f"{self.api.url}{self.base}/live"
        try:
            async with self.api.http.ws_connect(url, params=self.who) as ws:
                await self.sync()  # after connecting, so nothing falls in between
                self._live, self.problem = True, None
                self._tried.set()
                while True:
                    msg = await ws.receive(timeout=SILENT_S)
                    if msg.type is not aiohttp.WSMsgType.TEXT:
                        return
                    await self._on_message(json.loads(msg.data))
        except aiohttp.WSServerHandshakeError as exc:
            raise self.api.refused(exc.status, "The server refused the live connection "
                                               f"(error {exc.status}).") from None
        except (aiohttp.ClientError, asyncio.TimeoutError, OSError) as exc:
            raise self.api.unreachable(_why(exc)) from None

    async def _on_message(self, m: dict[str, Any]) -> None:
        if m.get("kind") == "resync":
            await self.pull()
        elif m.get("kind") == "event":
            event = m["event"]
            self.ingest(event)
            self.db.bump_last_seen(int(event["id"]))
            if event["type"] in ("lock", "release"):
                await self._state()
            self.touch()

    async def tick(self) -> bool:
        """Call about every 15 s. Goes offline after idle_minutes; returns False once it did."""
        now = time.time()
        self.db.set_meta("gateway_heartbeat", str(now))
        stamp = float(self.db.get_meta("last_local_activity") or 0)  # any coordbot command on this PC
        if stamp > self._seen_stamp:
            self._seen_stamp = stamp
            self.touch()
        quiet = time.monotonic() - self.last_activity
        if self.cfg.idle_minutes and quiet > self.cfg.idle_minutes * 60 and self.db.outbox_first() is None:
            ui.say(f"No activity for {self.cfg.idle_minutes} minutes: going offline.")
            await self.stop()
            return False
        return self.running

    async def stop(self) -> None:
        self.db.set_meta("gateway_heartbeat", "0")
        await self.notes.stop()
        if self._task is not None:
            self._task.cancel()
            await asyncio.gather(self._task, return_exceptions=True)
            self._task = None
        self._live = False
        await self.api.close()


async def _run_until_idle(cfg: Config, db: Database) -> None:
    session = ServerSession(cfg, db)
    try:
        try:
            await session.start(timeout=60)
            ui.say(ui.ok(f"Online as {cfg.agent_name} on {session.api.url}."))
        except ServerProblem as exc:
            if not exc.unreachable:
                raise
            ui.say(ui.warn(f"{exc} Trying again until it is back."))
        ui.say("Press Ctrl+C to stop.")
        while await session.tick():
            await asyncio.sleep(15)
        if session.problem is not None and not session.problem.unreachable:
            raise session.problem
    finally:
        await session.stop()


def run_server(cfg: Config, db: Database) -> None:
    """`coordbot run` for a project that uses a server."""
    asyncio.run(_run_until_idle(cfg, db))
