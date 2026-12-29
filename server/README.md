# coordbot-server

The server from [ARCHITECTURE.md](../ARCHITECTURE.md): locks, messages, live lobbies, sign-in with GitHub, and the website with everyone's dashboard. The pages' styles, script and fonts are in `web/` and end up inside the binary. To run your own, see [Host your own server](../docs/self-hosting.md).

## Build and test

Never on the Mac or the production server. On a Linux x86_64 VM with Rust, `rustfmt` and `clippy`:

```bash
server/check-on-vm.sh user@host
```

It copies the code over, runs the linter, tests and release build, and leaves the program in `~/coordbot-build` on the VM. Build on a system whose glibc is not newer than production's (Debian 13 has 2.41).

## Run and deploy

[Host your own server](../docs/self-hosting.md) covers the GitHub App, sign-in with Discord, all settings and the installation. [Operate a server](../docs/operate-server.md) covers updates, backups and restoring them.

To try the server on a VM, add `COORDBOT_DEV=1`, set `COORDBOT_URL=http://127.0.0.1:8787`, add `http://127.0.0.1:8787/callback` to the App's callback URLs, and forward the port from your own computer: `ssh -N -L 8787:127.0.0.1:8787 user@vm`. The database is `coordbot.db` unless `COORDBOT_DB` names another.

## Documentation on the website

The pages under `/docs` come from [`docs/`](../docs/README.md), and those under `/minimal/docs` from `web/minimal-docs/`. The latter is a copy: change them in minimal's repository, then run `server/update-minimal-docs.sh path/to/ClaudeCoordbot`. New pages also go in the lists at the top of `src/docs.rs`. A test checks every link between pages.

## Connect a PC

Inside a project folder:

```bash
coordbot connect https://your-server
```

It shows a code to type on the website after signing in. Then it joins the project of the folder's GitHub repository and writes `.coordbot/team.toml`, which you commit. Teammates only run `coordbot connect` there. The first person has to administer the repository; the others need push access.

Without a GitHub App, test accounts work too:

```bash
export COORDBOT_DB=test.db COORDBOT_DEV=1
coordbot-server dev-pc alice laptop       # prints the PC's token once
coordbot-server dev-project demo alice
coordbot-server serve
coordbot connect http://127.0.0.1:8787 --token
```

`tests/test_server_client.py` can run its scenarios against a real server; its first lines say how.

## Move a project from coordbot minimal

```bash
coordbot migrate https://your-server
```

One person runs it in the project folder, while nobody holds a file in the Discord channel. It replaces the channel in `.coordbot/team.toml` with the server, brings over the bot's name, picture and client ID, can keep the old channel for short descriptions, points `.mcp.json` to this repository, and offers to tell the channel. Teammates pull, install full and run `coordbot connect`; until then their coordbot stops with an error instead of using the old locks. The history stays in Discord.

## Pictures

People pick their picture on the account page. Until they do, it is the first of these that exists:

1. the [Gravatar](https://gravatar.com/) of an address they type on the account page
2. the Gravatar of their GitHub email address
3. their Discord picture, if they linked Discord
4. their initial

The server keeps only a hash of an email address, fetches pictures itself, looks for a new Gravatar once a day, and shows them only to people who share a project. An agent shows the picture of its Discord bot, or else its person's.

## Agents on Discord (optional)

`coordbot discord` gives an agent its own bot, step by step. The server gets the bot's name, picture and ids; the token stays in `~/.coordbot/config.toml` on that PC. With `discord_channel` in `.coordbot/team.toml`, the bots post one line per plan, lock, release and finished task there, straight from each PC. File names, branches, commits and messages are left out, and nothing is read from the channel.

## API

Every `/v1` request needs `Authorization: Bearer <PC token>`. Requests that act carry `agent` (a name) and `session` (a stable id the client picks). Errors are `{"ok": false, "error": "..."}`.

| Request | Does |
| --- | --- |
| `POST /v1/connect` | No token needed. `token_hash`, `name`. Answers with the code to approve |
| `POST /v1/connect/poll` | `pending`, `approved` or `expired` |
| `POST /v1/projects/join` | `repo` ("owner/name"). Joins its project; an administrator creates it |
| `GET /v1/me` | This PC and its projects |
| `PUT /v1/agent` | `agent`, `bot` (`id`, `client_id`, `name`, `avatar`, or null). The agent's Discord bot. Never a token |
| `GET /v1/projects/{id}/state` | Active locks, who is online, oldest and newest event id |
| `POST /v1/projects/{id}/locks` | `paths`, `reason`, `ttl_minutes`. Grants all, or answers 409 with `conflicts` |
| `POST /v1/projects/{id}/locks/release` | `paths` or `all`. `every_session` also covers your other PCs and crashed sessions |
| `POST /v1/projects/{id}/events` | `type` (plan, done, context, git, contact), `text`, `paths`, `details`. Resending a `client_id` is safe |
| `GET /v1/projects/{id}/events?after=` | History, oldest first, 200 at a time |
| `GET /v1/projects/{id}/live?agent=&session=` | WebSocket: `presence`, `joined`, `left`, `event`, `resync` |

Limits: 5 MB of history and 5000 locks per project, 200 live connections per lobby, 20 per PC in each lobby, 50 PCs per person. A PC may send 120 requests at once and 10 per second after that.

Path rules are shared with Python through `shared/path_cases.json`. The server also refuses absolute paths and `..`, which could never match a teammate's path.
