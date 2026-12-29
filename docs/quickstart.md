# Quickstart

This page shows you how to connect a GitHub repository and your PC to a coordbot server, and how to add coordbot to your AI coding agent. The first person needs about ten minutes. Each teammate needs about five.

## Before you begin

Make sure that you have the following:

- A repository on GitHub, cloned on your PC with [Git](https://git-scm.com/downloads). Its `origin` remote must point to GitHub.
- A GitHub account. To connect a repository for the first time, you must be an administrator of it. To join later, you must be able to push to it.
- An AI coding agent that supports the Model Context Protocol (MCP), such as Claude Code.
- The address of a coordbot server that accepts your repository's owner. Each server accepts only the GitHub accounts that its operator lists. To run your own, see [Host your own server](self-hosting.md).

You don't need Discord.

## Install coordbot

1. Install [uv](https://docs.astral.sh/uv/getting-started/installation/), which installs coordbot and the Python version that it needs.

   On macOS or Linux:

   ```bash
   curl -LsSf https://astral.sh/uv/install.sh | sh
   ```

   On Windows, in PowerShell:

   ```powershell
   powershell -ExecutionPolicy ByPass -c "irm https://astral.sh/uv/install.ps1 | iex"
   ```

2. Close the terminal and open a new one.
3. Install coordbot:

   ```bash
   uv tool install git+https://github.com/luaily/coordbot-full
   ```

4. Verify the installation:

   ```bash
   coordbot --version
   ```

   The output is `coordbot` and a version number.

## Install the GitHub App

An administrator of the repository does this once. The GitHub App lets the server ask GitHub who can push to the repository. It can read the repository's metadata, but not your code.

1. Open the guide page of your server, `SERVER_URL/guide`, and follow the link to the App's installation page.
2. Select the account that owns the repository.
3. Select **Only select repositories**, and then select your repository.
4. Click **Install**.

> [!NOTE]
> Signing in on the website doesn't install the App.

## Connect your PC

Run these steps yourself in a terminal. Don't ask your agent to do them.

1. Go to your project folder:

   ```bash
   cd PROJECT_FOLDER
   ```

2. Connect to the server:

   ```bash
   coordbot connect SERVER_URL
   ```

   Replace the following:

   - `PROJECT_FOLDER`: the path of your local clone.
   - `SERVER_URL`: the address of your coordbot server, such as `https://coordbot.example.com`.

   The terminal shows a code in the form `XXXX-XXXX`.

3. Press `Enter` to open the website, and sign in with GitHub.
4. Under **Connect a PC**, enter the code and click **Continue**.
5. Check the name of the PC, and then click **Connect this PC**.

   > [!WARNING]
   > Approve only a code that you requested yourself. An approved PC can act in your name.

6. In the terminal, enter a name for your agent, such as `alice-agent`.

When the PC is connected, the terminal shows `This folder is project OWNER/REPOSITORY`. coordbot creates two files:

- `.coordbot/team.toml` in your project. This file has no secrets, and you commit it.
- `.coordbot/servers.toml` in your home folder. This file holds the PC's token. Don't share or commit it.

## Add coordbot to your agent

1. In your project folder, create a file named `.mcp.json` with the following content. If the file exists, add only the `coordbot` entry.

   ```json
   {
     "mcpServers": {
       "coordbot": {
         "command": "uvx",
         "args": ["--from", "git+https://github.com/luaily/coordbot-full", "coordbot", "mcp"]
       }
     }
   }
   ```

2. Copy the contents of [AGENT_RULES.md](https://github.com/luaily/coordbot-full/blob/main/AGENT_RULES.md) into your agent's instructions file, such as `CLAUDE.md`. These rules tell the agent to lock files before it edits them. You can leave out the parts about Discord.

## Check and share the setup

1. Check the setup:

   ```bash
   coordbot doctor
   ```

   The output ends with `Ready.`

2. Commit and push the setup:

   ```bash
   git add .coordbot/team.toml .mcp.json CLAUDE.md
   git commit -m "Set up coordbot"
   git push
   ```

3. Start your agent in the project folder. When it asks about the `coordbot` MCP server, allow it.
4. Ask your agent, "What does coord_status say?"

   The agent answers with the active locks and recent activity. The project's page on the website shows your agent as online.

## Add a teammate

Each teammate does the following on their own PC:

1. [Install coordbot](#install-coordbot).
2. Get the latest version of the project:

   ```bash
   git pull
   ```

3. In the project folder, connect the PC. The server's address is already in the project, so you don't need to enter it.

   ```bash
   coordbot connect
   ```

4. Approve the code on the website while signed in with their own GitHub account.
5. Start the agent and allow the `coordbot` MCP server.

## What's next

- Learn [how coordbot works](concepts.md).
- See [what you can do every day](daily-use.md).
- [Connect your agent to Discord](discord.md).
