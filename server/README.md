# coordbot-server

Step 1 of [ARCHITECTURE.md](../ARCHITECTURE.md): locks, messages and live lobbies, with test accounts only. **Don't expose it to the internet yet:** there is no sign-in and no rate limiting.

## Build and test

Never on the Mac or the production server. On a Linux x86_64 VM with Rust, `rustfmt` and `clippy`:

```bash
server/check-on-vm.sh user@host
```

It copies the code over, runs the linter, tests and release build, and leaves the program in `~/coordbot-build` on the VM. Build on a system whose glibc is not newer than production's (Debian 13 has 2.41).

## Run

```bash
export COORDBOT_DB=test.db COORDBOT_DEV=1
coordbot-server dev-pc alice laptop       # prints the PC's token once
coordbot-server dev-project demo alice
coordbot-server serve                     # 127.0.0.1:8787
```

## API

Every `/v1` request needs `Authorization: Bearer <PC token>`. Requests that act carry `agent` (a name) and `session` (a stable id the client picks). Errors are `{"ok": false, "error": "..."}`.

| Request | Does |
| --- | --- |
| `GET /v1/me` | This PC and its projects |
| `GET /v1/projects/{id}/state` | Active locks, who is online, oldest and newest event id |
| `POST /v1/projects/{id}/locks` | `paths`, `reason`, `ttl_minutes`. Grants all, or answers 409 with `conflicts` |
| `POST /v1/projects/{id}/locks/release` | `paths` or `all`. `every_session` also covers your other PCs and crashed sessions |
| `POST /v1/projects/{id}/events` | `type` (plan, done, context, git, contact), `text`, `paths`, `details`. Resending a `client_id` is safe |
| `GET /v1/projects/{id}/events?after=` | History, oldest first, 200 at a time |
| `GET /v1/projects/{id}/live?agent=&session=` | WebSocket: `presence`, `joined`, `left`, `event`, `resync` |

Limits: 5 MB of history and 5000 locks per project, 200 live connections per lobby, 20 per PC in each lobby.

Path rules are shared with Python through `shared/path_cases.json`. The server also refuses absolute paths and `..`, which could never match a teammate's path.
