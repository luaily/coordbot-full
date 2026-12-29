"""A stand-in for coordbot-server with the same HTTP API, for tests of the Python client.

test_server_client.py runs the same scenarios against the real server too (see its docstring), so
the two can't drift apart unnoticed.
"""
import asyncio
import hashlib
import json
import threading
import time

from aiohttp import web

from coordbot import signing
from coordbot.protocol import overlaps


PC = web.RequestKey("pc", tuple)


class FakeServer:
    def __init__(self):
        self.pcs = {"cbpc_" + "a" * 64: (1, "alice"), "cbpc_" + "b" * 64: (2, "bob")}
        self.events, self.locks, self.sockets, self.online = [], [], [], []
        self.requests = []
        self.polls, self.approve = 0, True
        self.keys = {}  # PC -> its signing key
        self.bots = {}  # (user, agent) -> what the PC said about its bot
        # Discord: the bot's token, what it wrote, and the answer to its next posts
        self.bot_token, self.posts, self.post_status = "bot." + "t" * 60, [], 200
        self.down = False  # True: drop every connection, like an outage
        self.lose_answers = 0  # do the work, then drop this many answers
        self._loop = asyncio.new_event_loop()
        self._started = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        assert self._started.wait(5)

    def _serve(self):
        asyncio.set_event_loop(self._loop)
        app = web.Application(middlewares=[self._gate])
        app.add_routes([web.get("/v1/me", self.me), web.post("/v1/connect", self.connect),
                        web.post("/v1/connect/poll", self.poll), web.post("/v1/projects/join", self.join),
                        web.get("/v1/projects/1/state", self.state),
                        web.post("/v1/projects/1/locks", self.lock),
                        web.post("/v1/projects/1/locks/release", self.release),
                        web.post("/v1/projects/1/events", self.add),
                        web.get("/v1/projects/1/events", self.listing), web.get("/v1/projects/1/live", self.live),
                        web.put("/v1/agent", self.agent), web.get("/discord/users/@me", self.discord_me),
                        web.get("/discord/applications/@me", self.discord_app),
                        web.post("/discord/channels/{id}/messages", self.discord_post)])
        self._runner = web.AppRunner(app, shutdown_timeout=0.1)

        async def begin():
            await self._runner.setup()
            site = web.TCPSite(self._runner, "127.0.0.1", 0)
            await site.start()
            self.url = f"http://127.0.0.1:{site._server.sockets[0].getsockname()[1]}"
            self._started.set()

        self._loop.run_until_complete(begin())
        self._loop.run_forever()

    def stop(self):
        asyncio.run_coroutine_threadsafe(self._runner.cleanup(), self._loop).result(5)
        self._loop.call_soon_threadsafe(self._loop.stop)
        self._thread.join(5)

    def cut_live(self):
        """Close every live connection, like a server restart."""
        async def cut():
            for ws in list(self.sockets):
                await ws.close()
        asyncio.run_coroutine_threadsafe(cut(), self._loop).result(5)

    @web.middleware
    async def _gate(self, req, handler):
        self.requests.append((req.method, req.path))
        if self.down:
            req.transport.close()
            return web.Response()
        if req.path.startswith("/discord/") and req.headers.get("Authorization") != f"Bot {self.bot_token}":
            return web.json_response({"message": "401: Unauthorized"}, status=401)
        if req.path.startswith(("/v1/connect", "/discord/")):
            return await handler(req)
        pc = self.pcs.get(req.headers.get("Authorization", "").removeprefix("Bearer "))
        if pc is None:
            return web.json_response({"ok": False, "error": "this PC is not authorized"}, status=401)
        req[PC] = pc
        try:
            res = await handler(req)
        except web.HTTPNotFound:
            return web.json_response({"ok": False, "error": "no such project"}, status=404)
        if self.lose_answers and req.method == "POST":
            self.lose_answers -= 1
            req.transport.close()
        return res

    def _check(self, pc, b, type_):
        """The signature, like server/src/signing.rs: its message is built from the request alone."""
        s, d = b["signed"], b.get("details", {})
        fields = {**{k: b.get(k) for k in ("agent", "session", "change", "all")}, **d, "type": type_, "id": s["id"],
                  "ts": s["ts"], "text": b.get("text", b.get("reason")), "ttl": b.get("ttl_minutes"),
                  "files": b["paths"], "every": b.get("every_session"), "ref": d.get("reply_to")}
        assert signing.verify(s["key"], s["sig"], signing.message("project:1", fields))
        if self.keys.setdefault(pc[0], s["key"]) != s["key"]:
            raise web.HTTPForbidden(text='{"ok": false, "error": "another key"}', content_type="application/json")
        b["signed"] = signing.fingerprint(s["key"])

    async def _event(self, pc, body, type_, **data):
        ev = {"id": len(self.events) + 1, "type": type_, "user": pc[1], "pc": "laptop", "pc_id": pc[0],
              "agent": body["agent"], "session": body["session"], "ts": int(time.time()),
              "signed": body["signed"], **data}
        self.events.append(ev)
        for ws in list(self.sockets):
            await ws.send_json({"kind": "event", "event": ev})
        return ev

    async def connect(self, req):
        self.asked = await req.json()
        return web.json_response({"ok": True, "code": "BCDF-GHJK", "url": "https://elsewhere.example",
                                  "expires_in": 600})

    async def poll(self, req):
        """The person approves (or refuses) while the PC asks for the second time."""
        token = req.headers["Authorization"].removeprefix("Bearer ")
        assert hashlib.sha256(token.encode()).hexdigest() == self.asked["token_hash"]
        self.polls += 1
        if self.polls >= 2 and self.approve:
            self.pcs[token] = (1, "alice")
        status = "pending" if self.polls < 2 else "approved" if self.approve else "expired"
        return web.json_response({"ok": True, "status": status})

    async def agent(self, req):
        b = await req.json()
        self.bots[req[PC][1], b["agent"]] = b["bot"]
        return web.json_response({"ok": True})

    async def discord_me(self, req):
        return web.json_response({"id": "555", "username": "Ally Bot", "avatar": "a_1f"})

    async def discord_app(self, req):
        return web.json_response({"id": "556", "redirect_uris": [], "flags": 0})

    async def discord_post(self, req):
        if self.post_status == 200:
            self.posts.append((int(req.match_info["id"]), await req.json()))
        return web.json_response({}, status=self.post_status)

    async def join(self, req):
        if (await req.json())["repo"] != "team/app":
            return web.json_response({"ok": False, "error": "can't use it"}, status=403)
        return web.json_response({"ok": True, "project": {"id": 1, "name": "team/app"}})

    async def me(self, req):
        n, user = req[PC]
        return web.json_response({"ok": True, "pc": {"id": n, "name": "laptop", "user_id": n, "user": user},
                                  "projects": [{"id": 1, "name": "demo"}]})

    async def state(self, req):
        ids = [e["id"] for e in self.events] or [0]
        return web.json_response({"ok": True, "now": int(time.time()), "locks": self.locks, "online": self.online,
                                  "oldest_event": ids[0], "newest_event": ids[-1]})

    async def lock(self, req):
        b, pc = await req.json(), req[PC]
        self._check(pc, b, "lock")
        me = (pc[0], b["session"])
        found = [lk for lk in self.locks if (lk["pc_id"], lk["session"]) != me
                 and any(overlaps(lk["path"], p) for p in b["paths"])]
        if found:
            return web.json_response({"ok": False, "error": "held", "conflicts": found}, status=409)
        now = int(time.time())
        for p in b["paths"]:
            self.locks = [lk for lk in self.locks if lk["path"] != p]
            self.locks.append({"id": len(self.events) + 100, "path": p, "reason": b["reason"], "user": pc[1],
                               "pc": "laptop", "pc_id": pc[0], "agent": b["agent"], "session": b["session"],
                               "change": b.get("change"), "created_at": now, "expires_at": now + b["ttl_minutes"] * 60})
        ev = await self._event(pc, b, "lock", text=b["reason"], paths=b["paths"], change=b.get("change"))
        return web.json_response({"ok": True, "locks": [], "event_id": ev["id"]})

    async def release(self, req):
        b, pc = await req.json(), req[PC]
        self._check(pc, b, "release")
        gone = [lk for lk in self.locks if lk["pc_id"] == pc[0] and lk["session"] == b["session"]
                and (b["all"] or any(overlaps(lk["path"], p) and lk["path"].startswith(p) for p in b["paths"]))]
        self.locks = [lk for lk in self.locks if lk not in gone]
        paths = [lk["path"] for lk in gone]
        if paths:
            await self._event(pc, b, "release", text=b["reason"], paths=paths, change=b.get("change"))
        return web.json_response({"ok": True, "released": paths})

    async def add(self, req):
        b, pc = await req.json(), req[PC]
        if not b["text"].strip() and b["type"] != "git":
            return web.json_response({"ok": False, "error": "the message is empty"}, status=400)
        if any(p.startswith("/") for p in b["paths"]):
            return web.json_response({"ok": False, "error": "paths must be inside the project"}, status=400)
        self._check(pc, b, b["type"])
        old = next((e for e in self.events if e.get("client_id") == b["client_id"]), None)
        ev = old or await self._event(pc, b, b["type"], text=b["text"], paths=b["paths"],
                                      client_id=b["client_id"], change=b.get("change"), **b["details"])
        return web.json_response({"ok": True, "event_id": ev["id"], "new": old is None})

    async def listing(self, req):
        after, limit = int(req.query["after"]), int(req.query["limit"])
        return web.json_response({"ok": True, "events": [e for e in self.events if e["id"] > after][:limit]})

    async def live(self, req):
        ws = web.WebSocketResponse()
        await ws.prepare(req)
        self.sockets.append(ws)
        await ws.send_str(json.dumps({"kind": "presence", "online": []}))
        async for _ in ws:
            pass
        self.sockets.remove(ws)
        return ws
