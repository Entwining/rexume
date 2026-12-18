<h1 align="center"><a href="brand/logo/rexume-mark-color.svg"><img src="brand/logo/rexume-mark-readme.png" width="72" height="72" alt="View the Rexume logo as SVG"></a><br>Rexume</h1>

<p align="center"><a href="#install">Install</a> · <a href="#try-it">Try it</a> · <a href="#rexume-and-program-resume">Program Resume</a></p>

**Work with several coding agents from one conversation in [Rex](https://www.superlogical.com/rex).** Your agent can ask for a review, fix the bug, and send the patch back to the same reviewer. Rexume brings both answers back to your chat.

If the Rex server restarts, Rexume brings Claude Code, Codex, Pi, omp, and OpenCode conversations back to their panes and keeps tracking their tasks.

In the [26-second demo](https://github.com/Entwining/rexume/issues/87), Claude Code asks Pi for a draft, gets a review from Codex, and gives Pi the feedback. You get the revision in the same chat.

## Install

Paste this into your coding agent.

```text
Install Rexume on the machine running my Rex server.
Follow https://github.com/Entwining/rexume/blob/main/docs/setup.md
Run `rexume install` and check that the daemon is running.
```

<details>
<summary>Install manually</summary>

On the machine running your Rex server, check the [requirements](docs/setup.md) and make sure `rex` is on your `PATH`.

On macOS, run both commands.

```sh
brew install entwining/tap/rexume
rexume install
```

On Linux, download and verify a [static build](docs/setup.md#linux) or build from [source](docs/setup.md#from-source), then run `rexume install`.

Rexume adds [hooks, plugins, a skill, and a background job](docs/setup.md#install-the-hooks-and-the-daemon). You can [check the installation](docs/setup.md#check-the-installation) without restarting Rex. [Uninstalling](docs/setup.md#uninstall) keeps your saved results.

</details>

## Try it

Sign in to Codex, open `/hooks`, and trust `rexume report codex`. In a Rex pane, start Claude Code in a Git repository with at least one commit.

```text
Use Rexume to ask Codex what changed in the last commit.
Then ask the same Codex session how to test it. Don’t edit files.
```

Claude [follows up with Codex](docs/usage.md#more-work-for-the-same-worker) and brings both answers back to your chat. Codex runs in a [detached pane](docs/usage.md#hand-work-to-a-worker) by default. Ask Claude to show it if you want to take over.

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
