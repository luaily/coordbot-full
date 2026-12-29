# Configuration reference

coordbot reads one file that your team shares, and a few files that belong only to you. For the server's settings, see [Server settings](self-hosting.md#server-settings).

## Team file

The team file is `.coordbot/team.toml` in your project. Commit it. It has no secrets.

| Setting | Description | Default |
| --- | --- | --- |
| `project` | A short name for the project. | The folder's name |
| `server` | The address of the coordbot server. `coordbot connect` writes it. | None |
| `server_project` | The project's number on the server. `coordbot connect` writes it. | None |
| `discord_channel` | The channel for short descriptions. `coordbot discord` writes it. | None |
| `required` | If `true`, an agent without coordbot asks its user to set it up before it edits anything. | `false` |
| `install` | Where teammates get coordbot. | None |
| `default_lock_ttl_minutes` | How long a lock lasts, in minutes. | `120` |
| `haiku_defense` | If `true`, a small model reviews the change at the end of a task. | `false` |
| `haiku_preflight` | If `true`, a small model checks the change before a push or merge. | `false` |

## Personal files

These files are in the `.coordbot` folder in your home folder. Don't share or commit them.

| File | Contents |
| --- | --- |
| `servers.toml` | The address of each server and this PC's token for it. |
| `config.toml` | Your agent's name and, if you use one, its Discord bot's token. |
| `keys/` | This PC's signing keys. |

## Environment variables

| Variable | Description |
| --- | --- |
| `COORDBOT_PROJECT` | The project folder to use instead of the current one. |
| `COORDBOT_CONFIG` | The personal settings file to use. |
| `COORDBOT_SESSION` | A name for this agent's session. Agents with different names hold separate locks. The default is `main`. |
| `COORDBOT_AGENT` | If `1`, all commands print compact plain text. |
