A blocked episode now shows one thing. When the worker's integration records permission requests, each request gets its own episode, `blocked_episode_id`, and blocked notice, even while the worker stays blocked, and `task show` prints the request under `blocked.input_request` and `worker_blocked.input_request`. `rexume acp`, the omp extension, and the Claude Code and OpenCode plugins record them. A dialog that opens within a second of an earlier episode's end is reported once it has lasted a second from that end.

`task cancel` stops the running turn of a Claude Code, Pi, omp, or OpenCode worker, and `task answer` answers a Claude Code, omp, or OpenCode worker's permission request, without typing into its pane. An OpenCode subagent's request stays answerable after its parent's turn ends or is cancelled. Answering a Claude Code worker needs a newer Claude Code than 2.1.331; 2.1.345 works. While Claude Code shows a permission dialog in a Rex pane, its plugin keeps one `rexume` process running. An agent already running keeps its old extension or plugin, for which both commands print `unsupported`; restart it after the upgrade.

`export` prints the worker's conversation with each task, as `conversation`. It holds what Rexume saved to reopen the conversation, such as its model and launch flags.

The first command to open the database upgrades it to schema 16. Older binaries cannot open it afterwards. Upgrade the daemon and CLI together.

`rexume acp [PROMPT] -- COMMAND` runs an agent that speaks the Agent Client Protocol, such as `qwen --acp`, in a pane. It works as a task's worker and as an owner of tasks. A permission the agent asks for is answered in the pane or by the worker's owner with `rexume task answer`, and a turn is cancelled with Ctrl-C or `rexume task cancel`. After a restart its conversation reopens, and a cut-off turn continues, when the agent supports the protocol's `session/load` or `session/resume`.

A Pi request that failed and was retried, as after a `504`, no longer ends the task round as `failed` while Pi is still working, and one message no longer yields a round for each attempt. A Rex server that stops while Pi waits to retry now continues that turn at the restore, and `task cancel` stops the wait. A turn cut off by a server's end that Pi noticed as a lost terminal, before the hangup, is now continued too, instead of being taken for a cancel. A Pi already running keeps its old extension: run `/reload` in it, or restart it, after the upgrade.

A Codex turn that ends with an error, such as a failed model request, now finishes its round as `failed` with the error's message. It was recorded as `completed` with an empty result.

Rexume neither reopens a Codex conversation nor follows it as a worker while Codex uses its shared app-server, which is Codex's default. This is not new in this version, but the docs did not say it. If you use Codex with Rexume, [turn the shared server off](https://github.com/Entwining/rexume/blob/v0.1.46/docs/setup.md#install-the-hooks-and-the-daemon).

Task snapshots take less disk space, and their 1 GiB limit now counts the space they take on disk. It counted file lengths before, so many small objects could take several times what was counted. Each snapshot now keeps its objects in one Git pack. Snapshots taken by earlier versions keep the size recorded for them until they expire.
