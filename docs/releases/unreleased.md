## New

Run `rexume install` again and restart Antigravity CLI to use its standalone `agy` TUI in Rex. Rexume reopens the conversation after a restart and continues a cut-off turn once. An agy worker returns answers, reports blocked turns and takes follow-ups. An agy owner receives notices.

The earliest version tested is agy 1.6.2. Start a turn after switching conversations so Rexume knows which one to reopen. Answer permissions and cancel in the pane, or use `rexume acp 'Review the diff' -- agy acp` for owner controls.

## Fixed

The Rexume skill tells orchestrators to preserve a worker's configured permission mode and sandbox unless the user specifies them. If an override chosen by the orchestrator causes prompts for routine work, it tells the orchestrator to restart the worker in its configured mode.

The skill starts an Antigravity CLI worker interactively for a single answer too. Its print mode denies whatever it would have asked for, and the task shows nothing of the refusal.
