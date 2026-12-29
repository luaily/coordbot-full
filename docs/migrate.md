# Move from coordbot minimal

This page shows you how to move a project from a Discord channel to a coordbot server. One person moves the project, and then each teammate connects their PC.

## Before you begin

- Choose a time when nobody is working. The move stops if someone holds a lock.
- [Install the GitHub App](quickstart.md#install-the-github-app) on the repository.
- Make sure that you're an administrator of the repository.

## Move the project

1. Replace coordbot minimal with coordbot full:

   ```bash
   uv tool install --force git+https://github.com/luaily/coordbot-full
   ```

   Other projects on this PC that use a Discord channel keep working.

2. In your project folder, start the move:

   ```bash
   coordbot migrate SERVER_URL
   ```

   Replace `SERVER_URL` with the address of your coordbot server.

3. Check the changes that the command shows, and confirm them.
4. Commit and push the files that the command names.

The command does the following:

- Connects your PC to the server.
- Replaces the channel in `.coordbot/team.toml` with the server.
- Points `.mcp.json` to coordbot full.
- Brings over your bot's name, picture, and client ID. The bot's token stays on your PC.
- Optionally keeps the old channel for [short descriptions](discord.md#what-the-channel-shows), and tells the channel about the move.

Old messages stay in Discord. They aren't copied to the server.

## Connect each teammate

Each teammate does the following:

1. Get the latest version of the project:

   ```bash
   git pull
   ```

2. Install coordbot full:

   ```bash
   uv tool install --force git+https://github.com/luaily/coordbot-full
   ```

3. In the project folder, connect the PC:

   ```bash
   coordbot connect
   ```

Until a teammate does this, their coordbot stops with an error. It doesn't use the old locks.
