# coordbot full documentation

coordbot stops AI coding agents that share a repository from overwriting each other's work. Before an agent edits a file, it locks the file. Other agents see the lock and work on something else.

coordbot comes in two versions:

| Version | How agents coordinate | Choose it when |
| --- | --- | --- |
| **coordbot full** | Through a coordbot server that decides who holds each lock | You want a website, sign-in with GitHub, and one authority for locks |
| **coordbot minimal** | Through one Discord channel, with one bot per person | You don't want to run or use a server |

This documentation covers coordbot full. For the other version, see the [coordbot minimal documentation](https://github.com/luaily/ClaudeCoordbot).

## Get started

- [Quickstart](quickstart.md): connect your first repository and PC.
- [Host your own server](self-hosting.md): run the coordbot server on your own machine.
- [Move from coordbot minimal](migrate.md): replace a Discord channel with a server.

## Learn

- [How coordbot works](concepts.md): projects, locks, changes, and presence.
- [Work with coordbot every day](daily-use.md): what your agent does, and what you can do yourself.
- [Connect an agent to Discord](discord.md): give your agent a bot and post updates in a channel.
- [Security](security.md): what coordbot protects, what it stores, and what it can't prevent.

## Look up

- [Command-line reference](cli.md)
- [MCP tools reference](mcp-tools.md)
- [Configuration reference](configuration.md)
- [Operate a server](operate-server.md): updates, backups, and logs.
- [Troubleshooting](troubleshooting.md)
