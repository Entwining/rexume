<h1 align="center"><a href="brand/logo/rexume-mark-color.svg"><img src="brand/logo/rexume-mark-readme.png" width="72" height="72" alt="View the Rexume logo as SVG"></a><br>Rexume</h1>

<p align="center"><a href="#install">Install</a> · <a href="#how-it-works">How it works</a> · <a href="#rexume-and-program-resume">Program Resume</a></p>

**Give your coding agent a team in [Rex](https://www.superlogical.com/rex).**

Work with Claude Code, Codex, Pi, omp, OpenCode, [Antigravity CLI](docs/usage.md#antigravity-cli), and [other agents that speak the Agent Client Protocol](docs/usage.md#other-agents) from one conversation. Your agent can delegate work in parallel, collect the results, and follow up without you passing messages between terminals.

If the Rex server restarts, Rexume reopens your conversations and keeps tracking their tasks.

Watch Claude Code, Codex, and Pi [fix a bug and revise a launch announcement](https://github.com/Entwining/rexume/issues/87).

## Install

Paste this into your coding agent.

```text
Install Rexume on the machine running my Rex server.
Follow https://github.com/Entwining/rexume/blob/main/docs/setup.md
Run `rexume install` and check that the daemon is running.
```

Rexume installs [hooks, plugins, a skill, and a background job](docs/setup.md#install-the-hooks-and-the-daemon). You can [check the installation](docs/setup.md#check-the-installation) without restarting Rex.

<details>
<summary>Install manually</summary>
<br>

On the machine running your Rex server, check the [requirements](docs/setup.md) and make sure `rex` is on your `PATH`.

On macOS, run both commands.

```sh
brew install entwining/tap/rexume
rexume install
```

On Linux, [install the static build](docs/setup.md#linux) or [build from source](docs/setup.md#from-source), then run `rexume install`.

[Uninstalling Rexume](docs/setup.md#uninstall) keeps your saved results.

</details>

## How it works

Say you’re upgrading a library. Codex finds where you call its API while Pi reads the release notes. Your agent can send Pi’s list of breaking changes to [the same Codex session](docs/usage.md#more-work-for-the-same-worker) and ask, “Which of these affect us?”

Rexume routes each reply to the agent that asked. The other agents [run in their own Rex panes](docs/usage.md#hand-work-to-a-worker), out of sight by default. Ask your agent to show you a pane whenever you want to watch or take over.

For most workers, your agent can also [answer a permission request or cancel a turn](docs/usage.md#answer-or-cancel-a-worker).

## Rexume and Program Resume

Rex restores your panes. Its [Program Resume](https://www.superlogical.com/rex/docs/features/session-restore#programs-that-resume) can also reopen conversations when an agent reports a resume command through OSC 7577 and Rex trusts it. Rexume keeps tracking those conversations and uses the agents' own records to reopen the rest. The same conversation never reopens in two panes.

| After a server restart | Program Resume | Rexume |
| --- | --- | --- |
| Reopen agents that report to Rex | Yes | Yes |
| Reopen agents that don't report to Rex | No | Yes |
| Keep Claude Code's last model and effort | No | Yes |
| Continue an interrupted turn | No | Yes |
| Return worker results to the orchestrator | Out of scope | Yes |

Rexume can [continue an interrupted turn](docs/usage.md#rexs-program-resume) once, even in some conversations that Rex reopened. Finished, cancelled, or waiting conversations reopen without a new turn. Panes you closed stay closed.

Rexume restores the last model and effort for conversations it reopens. For Claude Code, it also restores the last recorded [permission mode](docs/usage.md#conversation-settings), including bypass mode. To have Rexume reopen Claude Code, turn off Claude Code’s [resume rule](docs/setup.md#server-and-terminal-settings) in Rex.

## Known limits

Rex does not restore scrollback, and Rexume does not restart other programs. To reopen a conversation, Rexume types a line into the pane's shell, which can race with your typing.

Claude Code's plugin treats Rexume-tagged messages as your prompts. Another session can forge those tags, and [runtime restrictions](docs/usage.md#known-limits) can hold or drop messages.

If Rexume can't confirm delivery, it [avoids sending a duplicate](docs/design.md#notices). Check `rexume status` for notices that still need attention.

## Contributing

`make check` runs the [Rust checks used in CI](AGENTS.md#develop-and-validate). Rexume is released under the [MIT License](LICENSE).
