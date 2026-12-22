A blocked episode now shows one thing. When the worker's integration records permission requests, each request gets its own episode, `blocked_episode_id`, and blocked notice, even while the worker stays blocked, and `task show` prints the request under `blocked.input_request` and `worker_blocked.input_request`. `rexume acp` is the only integration that records requests so far. A dialog that opens within a second of an earlier episode's end is reported once it has lasted a second from that end.

`export` prints the worker's conversation with each task, as `conversation`. It holds what Rexume saved to reopen the conversation, such as its model and launch flags.

The first command to open the database upgrades it to schema 16. Older binaries cannot open it afterwards. Upgrade the daemon and CLI together.

`rexume acp [PROMPT] -- COMMAND` runs an agent that speaks the Agent Client Protocol, such as `qwen --acp`, in a pane. It works as a task's worker and as an owner of tasks. A permission the agent asks for is answered in the pane or by the worker's owner with `rexume task answer`, and a turn is cancelled with Ctrl-C or `rexume task cancel`. After a restart its conversation reopens, and a cut-off turn continues, when the agent supports the protocol's `session/load` or `session/resume`.
