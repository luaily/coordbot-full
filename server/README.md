# coordbot-server

The server from [ARCHITECTURE.md](../ARCHITECTURE.md): locks, messages, live lobbies, sign-in with GitHub, and the website with everyone's dashboard. The pages' styles, script and fonts are in `web/` and end up inside the binary. How to put it on a server is under [Deploy](#deploy).

## Build and test

Never on the Mac or the production server. On a Linux x86_64 VM with Rust, `rustfmt` and `clippy`:

```bash
server/check-on-vm.sh user@host
```

It copies the code over, runs the linter, tests and release build, and leaves the program in `~/coordbot-build` on the VM. Build on a system whose glibc is not newer than production's (Debian 13 has 2.41).

## Register the GitHub App (once)

Open <https://github.com/settings/apps/new> with the account that will own it.

| Field | Value |
| --- | --- |
| GitHub App name | anything unused, like `coordbot-yourname` |
| Homepage URL | the repository or your server's address |
| Callback URL | `https://your-server/callback`, and `http://127.0.0.1:8787/callback` for testing |
| Expire user authorization tokens | leave on |
| Request user authorization during installation, Enable Device Flow | off |
| Webhook: Active | off |
| Repository permissions | **Metadata: Read-only**. Nothing else |
| Where can this GitHub App be installed? | **Any account**, or teammates may be unable to sign in. `COORDBOT_REPO_OWNERS` decides whose repositories the server takes |

After creating it: note the **Client ID**, press **Generate a new client secret**, and under *Private keys* press **Generate a private key** (it downloads a `.pem` file). Optional: under *Permissions*, *Account permissions*, set **Email addresses** to *Read-only*. Then people whose GitHub address is private get their Gravatar too. Then use **Install App** to add it to the repositories that should use coordbot. Signing in doesn't do that: until it's installed, `coordbot connect` can't set up the project.

The secret and the key belong only on the server, in files only its user can read (`chmod 600`). Never commit them or paste them into a chat.

## Sign-in with Discord (optional)

People always start with GitHub, because it decides which projects they can use. On their account page they can link Discord, and after that either one signs them in. To turn it on, make an application at <https://discord.com/developers/applications>. Under **OAuth2**, add the redirect `https://your-server/callback/discord` and copy the client ID and client secret. It needs no bot and no other permission. Discord tells us the person's name, id and picture (scope `identify`).

## Run

| Setting | Meaning |
| --- | --- |
| `COORDBOT_DB` | database file (default `coordbot.db`) |
| `COORDBOT_LISTEN` | loopback address (default `127.0.0.1:8787`) |
| `COORDBOT_URL` | the address people open, like `https://coordbot.example.com`. Without it, sign-in is off |
| `COORDBOT_REPO_OWNERS` | GitHub accounts whose repositories may use this server, like `alice,my-team` (`*` = everyone's) |
| `COORDBOT_GITHUB_APP` | the name in the App's `github.com/apps/<name>` address |
| `COORDBOT_GITHUB_CLIENT_ID` | the App's client ID |
| `COORDBOT_GITHUB_SECRET_FILE` | file with the client secret |
| `COORDBOT_GITHUB_KEY_FILE` | the downloaded `.pem` file |
| `COORDBOT_DISCORD_CLIENT_ID` | optional: a Discord application's client ID, to let people sign in with Discord too |
| `COORDBOT_DISCORD_SECRET_FILE` | file with that application's client secret |

To try it on a VM, add `COORDBOT_DEV=1`, set `COORDBOT_URL=http://127.0.0.1:8787`, and forward the port from your own computer: `ssh -N -L 8787:127.0.0.1:8787 user@vm`.

## Deploy

For a Debian 13 server with `cloudflared` from [Cloudflare's packages](https://pkg.cloudflare.com/) and a login that may use `sudo`. From your own computer, with everything committed:

```bash
server/deploy/deploy.sh user@build-vm server
```

It checks and builds on the VM, copies the program over, saves the database, switches versions and waits for an answer. If none comes, it goes back to the version and data from before. The last three versions stay in `/opt/coordbot/releases`.

The first time, three secrets are missing. Create a tunnel in the Cloudflare dashboard whose public hostname points to `http://127.0.0.1:8787`, copy the App's `.pem` file to the server, then run this there yourself:

```bash
sudo coordbot-secrets
```

| What | Where on the server |
| --- | --- |
| Settings and secrets | `/etc/coordbot` |
| Database, and a copy per day for a week | `/var/lib/coordbot`, `/var/lib/coordbot/backups` |
| Messages | `journalctl -u coordbot` (also `coordbot-tunnel`, `coordbot-backup`) |

The copies are on the same disk: they help against mistakes, not against losing the server. To go back to one:

```bash
sudo systemctl stop coordbot
sudo -u coordbot sh -c 'cd /var/lib/coordbot && rm -f coordbot.db-wal coordbot.db-shm && cp backups/<copy>.db coordbot.db'
sudo systemctl start coordbot
```

The server takes no new projects once the database reaches 1 GB, so everything stays under 10 GB.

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
