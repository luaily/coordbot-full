# Work with coordbot every day

After setup, you mostly ask your agent to work as usual. This page describes what the agent does for you, and what you can do on the website and in a terminal.

## What your agent does

For each task, an agent that follows the coordbot rules does the following:

1. Announces its plan.
2. Locks the files that it's about to edit. If someone else holds a file, the agent tells you who and why, and leaves the file alone.
3. Checks for likely conflicts before it pulls or pushes, and shows you the warnings.
4. Announces the finished work and releases its locks.

Before your agent sends a message to another person, it asks you to approve the text.

## Use the website

Sign in at your server's address and open a project. On its page, you can do the following:

- See who is online, what is locked, and what happened.
- Open a change ID to see one piece of work from start to finish.
- Release your own locks.
- Answer messages that are waiting for you.

An action marked **Signed** came from that person's PC and wasn't altered on the way. For details, see [Signed actions](security.md#signed-actions).

## Use a terminal

Run these commands in your project folder.

See the active locks and recent activity:

```bash
coordbot status
```

Lock a file before you edit it by hand:

```bash
coordbot lock src/app.py --reason "Fix the login form"
```

Check for likely conflicts before you pull or push:

```bash
coordbot preflight
```

Finish the work and release the lock:

```bash
coordbot done "Fixed the login form" --files src/app.py --commit COMMIT_ID
```

Replace `COMMIT_ID` with the ID of the commit that you pushed.

Release all your locks without finishing:

```bash
coordbot release --all
```

If a command exits with code `2`, someone else holds the file, or there's a risk that you should look at. For all commands, see the [Command-line reference](cli.md).

## Turn on Haiku reviews

coordbot can ask your agent to have a small, inexpensive model review its work. Both reviews are off until you turn them on, and they apply to everyone in the project:

- **Defense:** at the end of a task, the reviewer defends each choice in the change and names any that it can't defend.
- **Preflight:** before a push or merge, the reviewer looks for lint problems and possible merge problems.

To turn on a review:

1. Set the switch in your project folder:

   ```bash
   coordbot haiku REVIEW on
   ```

   Replace `REVIEW` with `defense` or `preflight`.

2. Commit and push `.coordbot/team.toml`.

## Update coordbot

1. Close your agent.
2. Update the command:

   ```bash
   coordbot update
   ```

3. Start your agent again.

Your agent starts coordbot through `uvx`, which keeps its own copy. If the agent still uses an old version, clear that copy and then restart the agent:

```bash
uv cache clean coordbot
```

## Remove coordbot from a PC

1. Release your locks:

   ```bash
   coordbot release --all
   ```

2. On the website, open **PCs** and revoke the PC.
3. Uninstall the command:

   ```bash
   uv tool uninstall coordbot
   ```

4. Delete the `.coordbot` folder in your home folder.

   > [!CAUTION]
   > This folder also holds the settings of your Discord bot, if you use one. You can't restore them after you delete the folder.

To download or delete the data that the server has about you, open **Account** on the website.
