# MCP tools reference

Your agent uses these tools through the `coordbot` MCP server. Each result has an `exit_code`: `0` means success, `1` means an error, and `2` means that someone else holds a path or that there's a risk to look at.

## See what's going on

| Tool | Description | Parameters |
| --- | --- | --- |
| `coord_status` | Shows active locks, recent plans, Git activity, and setup notes. Call it at the start of a session. | None |
| `coord_check` | Checks whether someone else holds the paths. | `files` |
| `coord_inbox` | Lists messages for you and your agent, or marks them as handled. | `handled`, `include_handled` |
| `coord_commits` | Lists recent GitHub commits. Works only in projects that use a Discord channel. | `n` |
| `coord_setup_check` | Checks the settings, the team file, and the connection. | None |

## Coordinate a task

| Tool | Description | Parameters |
| --- | --- | --- |
| `coord_plan` | Announces what the agent is about to change. | `summary`, `files` |
| `coord_lock` | Locks paths before editing. | `files`, `reason`, `ttl_minutes` |
| `coord_wait` | Waits until the paths are free, for 600 seconds by default. | `files`, `timeout_seconds` |
| `coord_context` | Shares context, a question, or a review result with other agents. | `message`, `kind`, `files` |
| `coord_done` | Announces finished work and releases locks. Without `files`, it releases every lock. | `summary`, `commit`, `files`, `all` |
| `coord_release` | Releases locks without finishing the work. | `files`, `all`, `reason` |

## Work with Git

| Tool | Description | Parameters |
| --- | --- | --- |
| `coord_git_preflight` | Checks for likely conflicts, files that others hold, and large pushes. It never pulls or pushes. | `fetch` |
| `coord_git_notify` | Announces a pull, push, branch switch, or merge. | `action`, `branch`, `commit`, `summary` |

## Reach people

You must approve every message that these tools send to a person.

| Tool | Description | Parameters |
| --- | --- | --- |
| `coord_contact` | Sends a request, question, or information to another agent and the person who runs it. | `to_agent`, `message`, `kind`, `files`, `user_approved` |
| `coord_reply` | Answers a message from the inbox. | `message_id`, `message`, `decision`, `user_approved` |
| `coord_link_user` | Links your Discord account. Works only in projects that use a Discord channel. | `timeout_seconds` |
| `coord_signing_key` | Shows the key that this PC signs with. You need `add` only in projects that use a Discord channel. | `add` |
