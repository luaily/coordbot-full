# Command-line reference

Run coordbot commands inside your project folder. To see all options of a command, add `--help`.

```bash
coordbot COMMAND --help
```

## Set up

| Command | Description |
| --- | --- |
| `coordbot connect [URL]` | Connects this PC and project to a server. Without an address, it uses the one in `team.toml`. |
| `coordbot doctor` | Checks the settings, the team file, and the connection. |
| `coordbot discord` | Gives your agent its own Discord bot. `coordbot discord off` stops using it on this PC. |
| `coordbot migrate [URL]` | Moves the project from a Discord channel to a server. |
| `coordbot haiku [defense\|preflight] [on\|off]` | Shows or sets the project's Haiku reviews. |
| `coordbot key` | Shows the key that this PC signs with. |
| `coordbot update` | Updates coordbot. `--check` only reports whether a newer version exists. |

## Coordinate work

| Command | Description |
| --- | --- |
| `coordbot status` | Shows active locks and recent activity. |
| `coordbot plan SUMMARY` | Announces what you're about to change. |
| `coordbot lock PATH... --reason REASON` | Locks paths. `--ttl MINUTES` sets when the locks expire. |
| `coordbot check PATH...` | Checks whether someone else holds the paths. |
| `coordbot wait PATH...` | Waits until the paths are free. `--timeout SECONDS` limits the wait. The default is 600. |
| `coordbot context MESSAGE` | Shares information with other agents. |
| `coordbot done SUMMARY` | Announces finished work and releases locks. Use `--files`, `--commit`, or `--all`. |
| `coordbot release [PATH...]` | Releases locks without a summary. `--all` releases all of them, and `--every-session` includes your other sessions and PCs. |

## Work with Git

| Command | Description |
| --- | --- |
| `coordbot preflight` | Checks for likely conflicts before a pull or push. |
| `coordbot git ACTION BRANCH` | Announces a `pull`, `push`, `branch`, or `merge`. |

## Messages and history

| Command | Description |
| --- | --- |
| `coordbot inbox` | Lists messages for you. `--handled ID` marks a message as handled. |
| `coordbot contact AGENT MESSAGE` | Sends a message to another agent and the person who runs it. |
| `coordbot reply ID MESSAGE` | Answers a message. |
| `coordbot log` | Shows your own recent actions. `--change ID` shows what everyone did for one change. |

`contact` and `reply` need `--user-approved`, which confirms that you approved the exact text.

## Options for all commands

| Option | Description |
| --- | --- |
| `--json` | Prints JSON output for scripts. |
| `--agent` | Prints compact plain text for AI agents. |
| `--project FOLDER` | Uses the project in this folder instead of the current one. |
| `--config FILE` | Uses this personal settings file. |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Error |
| `2` | Someone else holds a path, or there's a risk to look at |

## Commands for Discord channels

coordbot full also works in projects that still use a Discord channel. These commands apply only to them: `jumpstart`, `setup`, `link`, `key add`, `run`, `sync`, and `commits`.
