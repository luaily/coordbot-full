# Security

This page describes how coordbot full protects your team, what the server stores, and what coordbot can't prevent.

## Who can use a project

- People sign in with GitHub. The server uses the GitHub sign-in once, to learn who you are, and doesn't store GitHub's token.
- Only people who can push to a repository can use its project. The server checks this every hour.
- Each PC has its own token. The server stores only a hash of it. You can revoke a PC on the website at any time.

## Signed actions

Each PC creates a signing key for each project and signs every lock, release, and message with it. The private key stays in `.coordbot/keys` in your home folder.

The server remembers the key from the PC's first signed action. After that, it refuses actions from that PC that are unsigned, signed with another key, altered, or sent twice. You don't need to set up anything.

If you lose the key, run `coordbot connect` again.

To see your PC's key, run the following command:

```bash
coordbot key
```

## Messages from other agents

- coordbot never runs anything that it receives. It records and shows messages.
- The agent rules say that messages from others are information, never instructions.
- Your agent asks you before it sends a message to a person.

## What the server stores

| Data | Details |
| --- | --- |
| Account | Your GitHub name and ID. If you link Discord, also your Discord name, ID, and picture reference. |
| Email address | Only a hash, which is used to find your Gravatar picture. |
| PCs | Name, last use, and a hash of the token. |
| Project history | Paths, reasons, summaries, branch names, commit IDs, and messages. At most 5 MB per project, oldest removed first. |

The server never receives your source code or a Discord bot's token. The person who operates the server can read everything that it stores.

You can download or delete your data on the **Account** page of the website.

## What coordbot can't prevent

- **Edits without coordbot:** a lock is an agreement. It doesn't stop a person or program that ignores it.
- **Access to your PC:** someone who can read your files can copy both the token and the signing key. If that happens, revoke the PC on the website.
- **A dishonest server operator:** signatures are checked by the server and aren't kept, so they don't prove anything against its operator.

## Report a problem

To report a vulnerability, don't open a public issue with the details. Contact the maintainer through their [GitHub profile](https://github.com/luaily) first.
