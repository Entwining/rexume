## New

Restart Antigravity CLI after the upgrade to use its standalone `agy` TUI in Rex. Rexume reopens the conversation after a restart and continues a cut-off turn once. An agy worker returns answers, reports blocked turns and takes follow-ups. An agy owner receives notices.

The earliest version tested is agy 1.6.2. Start a turn after switching conversations so Rexume knows which one to reopen. Answer permissions and cancel in the pane, or use `rexume acp 'Review the diff' -- agy acp` for owner controls.

## Changed

The daemon now installs what an agent needs when it starts, as it does after every upgrade: the Pi and omp extensions, the OpenCode and Antigravity CLI plugins, and the skill files, for each of those agents that is set up. An agent you set up later, or one a new version begins to support, no longer needs a second `rexume install`. A file of these that you deleted comes back; `rexume uninstall` removes them for good. Claude Code and Codex still need `rexume install` the first time, since their hooks live in your own settings.

## Fixed

The Rexume skill tells orchestrators to preserve a worker's configured permission mode and sandbox unless the user specifies them. If an override chosen by the orchestrator causes prompts for routine work, it tells the orchestrator to restart the worker in its configured mode.

The skill starts an Antigravity CLI worker interactively for a single answer too. Its print mode denies whatever it would have asked for, and the task shows nothing of the refusal.
