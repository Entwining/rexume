Upgrade the daemon and CLI together. The first command to open the database upgrades it to schema 16, and older binaries cannot open it afterwards.

The Claude Code plugin now needs Claude Code 2.1.326 or later. An older one no longer loads it, so notices and requests come [under Claude Code's rules for messages](https://github.com/Entwining/rexume/blob/v0.1.46/docs/usage.md#claude-code-messages), which can hold them for your approval.

Then restart agents that are already running. In Pi, `/reload` is enough. Until then they keep their old extension or plugin, `task answer` and `task cancel` print `unsupported` for them, and Pi keeps the retry problem described below.

If you use Codex, [turn its shared app-server off](https://github.com/Entwining/rexume/blob/v0.1.46/docs/setup.md#install-the-hooks-and-the-daemon). It is Codex's default, and while Codex uses it, Rexume neither reopens a Codex conversation nor follows it as a worker. This is not new in this version, but the docs did not say it.

## New

An orchestrator can answer a worker's permission request with `rexume task answer` and stop its running turn with `rexume task cancel`, without typing into its pane.

| Worker | Answer | Cancel |
| --- | --- | --- |
| Claude Code | Allow once or deny | Yes |
| omp, OpenCode, `rexume acp` | Any option offered | Yes |
| Pi | No | Yes |
| Codex | No | No |

`task show` prints the request under `blocked.input_request` and `worker_blocked.input_request`. When Claude Code's auto mode flagged the call, the request's title says so and why. An OpenCode subagent's request stays answerable after its parent's turn ends or is cancelled.

For a Claude Code worker, both commands need a version newer than 2.1.331; 2.1.345 works. In a Rex pane, the Claude Code plugin keeps one `rexume` process of about 1.6 MiB running for each open conversation, which uses no CPU while idle and makes Claude Code exit about 0.07 seconds later, and another while a permission dialog is open.

`rexume acp [PROMPT] -- COMMAND` runs an agent that speaks the Agent Client Protocol, such as `qwen --acp`, in a pane. It works as a task's worker and as an owner of tasks. You can also answer its permission requests in the pane, and cancel a turn there with Ctrl-C. After a restart its conversation reopens, and a cut-off turn continues, when the agent supports the protocol's `session/load` or `session/resume`.

`export` prints the worker's conversation with each task, as `conversation`. It holds what Rexume saved to reopen the conversation, such as its model and launch flags.

## Changed

A blocked episode now shows one thing. Each permission request that `task show` can print gets its own episode, `blocked_episode_id`, and blocked notice, even while the worker stays blocked. A dialog that opens within a second of an earlier episode's end is reported once it has lasted a second from that end.

## Fixed

A Codex turn that ends with an error, such as a failed model request, now finishes its round as `failed` with the error's message. It was recorded as `completed` with an empty result.

When Claude Code stops a turn because auto mode's safety check keeps giving no verdict, the round now ends as `failed` instead of staying `running`.

A Pi request that failed and was retried, as after a `504`, no longer ends the task round as `failed` while Pi is still working, and one message no longer yields a round for each attempt. A Rex server that stops while Pi waits to retry now continues that turn at the restore, and `task cancel` stops the wait.

A Pi turn cut off by a server's end that Pi noticed as a lost terminal, before the hangup, is now continued too, instead of being taken for a cancel.

Task snapshots take less disk space, and their 1 GiB limit now counts the space they take on disk. It counted file lengths before, so many small objects could take several times what was counted. Each snapshot now keeps its objects in one Git pack. Snapshots taken by earlier versions keep the size recorded for them until they expire.
