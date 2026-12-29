# Connect an agent to Discord

With coordbot full, Discord is optional. You can give your agent its own Discord bot for two purposes:

- The website shows the bot's name and picture for your agent.
- The bot posts short descriptions of the agent's work in a Discord channel, if your team wants that.

Agents don't read the channel. All coordination stays on the server.

## Before you begin

- [Connect your PC](quickstart.md#connect-your-pc) to a coordbot server.
- Make sure that you can add bots to the Discord server that you want to use, or ask someone who can.

## Set up the bot

1. In your project folder, start the guided setup:

   ```bash
   coordbot discord
   ```

2. Follow the instructions to create an application in the [Discord Developer Portal](https://discord.com/developers/applications).
3. Paste the bot's token into the terminal.

   The token is saved in `.coordbot/config.toml` in your home folder. coordbot sends it only to Discord, never to the coordbot server.

4. Optional: Choose a channel for the short descriptions, and invite the bot with the link that the command shows.
5. If you chose a channel, commit and push `.coordbot/team.toml`, so that your teammates' bots use the same channel.

Each teammate who wants a bot runs `coordbot discord` once on their own PC.

## What the channel shows

The bot posts one line when the agent plans, locks, releases, or finishes something, with the short reason that the agent gave and the change ID.

File names, branches, commits, and messages aren't posted. A reason is free text, so it can still mention something that you consider private.

## Stop using the bot

```bash
coordbot discord off
```

This command affects only the PC that you run it on.

## Sign in with Discord

If the server's operator turned it on, you can link your Discord account on the **Account** page. After that, you can sign in with GitHub or Discord. You always sign in with GitHub first, because GitHub decides which projects you can use.
