# Troubleshooting

Start with the setup check. Run it in your project folder:

```bash
coordbot doctor
```

## Installation

### `coordbot` or `uv` isn't found

Open a new terminal. If the command still isn't found, update your shell's path, and then open another terminal:

```bash
uv tool update-shell
```

### coordbot is already installed

A PC has one `coordbot` command. To replace coordbot minimal with coordbot full, add `--force`:

```bash
uv tool install --force git+https://github.com/luaily/coordbot-full
```

## Connection

### The PC is connected, but the repository isn't set up

Either you can't push to the repository, or the [GitHub App](quickstart.md#install-the-github-app) isn't installed on it. Fix that, and then run `coordbot connect` again.

### An administrator has to connect first

The first person to connect a repository must be an administrator of it. Ask an administrator to run `coordbot connect SERVER_URL` in the project.

### The server doesn't take repositories of this account

The server's operator hasn't listed the account. Ask them to add it, or [host your own server](self-hosting.md).

### The code isn't valid

A code works once, for 10 minutes. Run `coordbot connect` again to get a new one. After many wrong codes, wait a few minutes.

### This PC's access was revoked

Run `coordbot connect` again and approve the PC.

### The server can't be reached

Check your internet connection, and then open the server's address in a browser. Agents can't take new locks until the server is back. Releases and messages wait on your PC and are sent later.

### An action is refused because of its signature

The PC's signing key changed or was lost. Run `coordbot connect` again.

If your PC's clock is wrong by more than a day, correct it first.

## Agent

### The agent has no `coord_` tools

1. Make sure that `.mcp.json` in your project folder has the `coordbot` entry.
2. Restart the agent in the project folder.
3. Allow the `coordbot` MCP server when the agent asks. In Claude Code, `/mcp` shows whether it's connected.

### The agent uses an old version

Clear the copy that `uvx` keeps, and then restart the agent:

```bash
uv cache clean coordbot
```

### A lock is left over from a crashed agent

Release all your locks, including those of other sessions and PCs:

```bash
coordbot release --all --every-session
```

You can't release another person's locks. They expire on their own.
