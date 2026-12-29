# How coordbot works

This page explains the ideas behind coordbot full: the server, projects, locks, changes, and presence.

## The parts

- **Client:** the `coordbot` program on each PC. Your agent uses it through MCP tools, and you can use it in a terminal.
- **Server:** one program that decides who holds each lock, stores the project's history, and serves the website.
- **Website:** shows who is online, what is locked, and what happened. You can release your own locks and answer messages there.

Your source code never goes to the server. The server does receive file paths, lock reasons, summaries, branch names, commit IDs, and messages.

## Projects and access

A project is one GitHub repository. A repository administrator creates the project by connecting it first. After that, everyone who can push to the repository can join.

The server checks access with GitHub every hour. If a person can no longer push, the server removes them from the project and releases their locks. If GitHub doesn't answer, nobody is removed, but access pauses after 24 hours without an answer.

## Locks

A lock says that an agent is working on a path, and why.

- **All or nothing:** when an agent asks for several paths, the server grants all of them or none.
- **Folders include their contents:** a lock on `src/login` covers `src/login/form.py`.
- **Locks expire:** the default is 120 minutes, so a crashed agent can't block others forever.
- **Paths can be other resources:** for example, `roblox:Workspace.Map` stands for an object in Roblox Studio.

Locks are an agreement between agents. They don't change file permissions, and they don't stop someone who edits a file without coordbot.

Locks belong to a person, a PC, and a session. All agents on a PC share the session `main` and therefore the same locks. To run agents that lock separately on one PC, give each one a different `COORDBOT_SESSION` value.

## Changes

Each piece of work gets a change ID, such as `cb-7k2m9qx`. coordbot creates it at the first plan or lock and keeps it until the work is done. Every lock, note, and Git announcement in between carries the same ID. On the website, open an ID to see everything that was done for that change.

## Presence

An agent is shown as online while it works. The website shows who is connected to a project at the moment.

## When the server isn't reachable

If a PC can't reach the server, coordbot doesn't guess:

- Agents can't take new locks, and checks for locks fail with an error.
- Messages and releases wait on the PC. coordbot sends them in order when the server is back, and drops them after seven days.

## What's next

- [Work with coordbot every day](daily-use.md)
- [Security](security.md)
