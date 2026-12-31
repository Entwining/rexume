<h1 align="center"><a href="brand/logo/rexume-mark-color.svg"><img src="brand/logo/rexume-mark-readme.png" width="72" height="72" alt="View the Rexume logo as SVG"></a><br>Rexume</h1>

<p align="center"><a href="#install">Install</a> · <a href="#comparison">Comparison</a> · <a href="docs/usage.md">Usage</a></p>

<p align="center"><a href="https://groundbox.dev"><img src="https://groundbox.dev/brand/ci-sponsor.svg" width="150" alt="CI sponsored by Groundbox"></a></p>

Rexume lets one coding agent run others for you in [Rex](https://www.superlogical.com/rex). You stay in one conversation while each worker runs in a pane of its own, and the answers come back to the agent that asked, with nothing to paste between panes. You can step into any pane and take over. [See it in action](https://github.com/Entwining/rexume/issues/87).

Ask for things like:

- Fix this bug, have Codex review the fix, and keep going until it finds nothing.
- Let Pi read the release notes while Codex finds where we use the library.
- Get OpenCode to draft the announcement and Claude Code to question every claim.

When the Rex server restarts, your agents' conversations reopen in the same panes, and work that was cut off can continue.

Rexume supports the popular coding agents: Claude Code, Codex, Pi, omp, OpenCode, Antigravity CLI, and others through the Agent Client Protocol (ACP). Is yours missing? [Request it](https://github.com/Entwining/rexume/issues/new?template=agent-request.yml) or send a pull request. We'd love to add it.

## Install

Paste this into your coding agent, on macOS or Linux.

```text
Install Rexume on the machine running my Rex server.
Follow https://github.com/Entwining/rexume/blob/main/docs/setup.md
Run `rexume install` and check that the daemon is running.
```

This adds hooks, plugins, a skill, and a background job, and leaves your other settings alone. `rexume uninstall` removes them. If you use Codex, also trust Rexume's hook and turn off the shared app-server, as the [setup guide](docs/setup.md) shows. Agents that are already running are covered once you restart them.

## Comparison

Rexume works alongside Rex's own [Program Resume](https://www.superlogical.com/rex/docs/features/session-restore#programs-that-resume) (OSC 7577) and covers more agents.

| | Program Resume | Rexume |
| --- | :---: | :---: |
| Reopens Claude Code and Pi | ✅ | ✅ |
| Reopens Codex, OpenCode, omp, and Antigravity CLI | ❌ | ✅ |
| Reopens other agents | 🟡 If they report to Rex | 🟡 If they support ACP |
| Keeps model and effort changes in Claude Code | ❌ | ✅ |
| Continues a turn that was cut off | ❌ | ✅ |
| Returns workers' answers to your agent | ❌ | ✅ |

The two don't conflict. Rexume leaves the agents Rex can reopen to Rex, and reopens the ones Rex can't. Either way, Rexume continues the turn that was cut off. If you change Claude Code's model or effort mid-conversation, [let Rexume reopen it](docs/setup.md#server-and-terminal-settings) to keep the change.

## Known limits

Claude Code, Codex, and Antigravity CLI [may not reopen after a shutdown or logout](docs/usage.md#after-a-restart), another session on your machine [could fake a message from Rexume to Claude Code](docs/usage.md#claude-code-messages), and some agents have [limits of their own](docs/usage.md#known-limits).
