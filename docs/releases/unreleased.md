## New

Restart Antigravity CLI after the upgrade to use its standalone `agy` TUI in Rex. Rexume reopens the conversation after a restart and continues a cut-off turn once. An agy worker returns answers, reports blocked turns and takes follow-ups. An agy owner receives notices.

The earliest version tested is agy 1.6.2. Start a turn after switching conversations so Rexume knows which one to reopen. Answer permissions and cancel in the pane, or use `rexume acp 'Review the diff' -- agy acp` for owner controls.

## Changed

The daemon now sets up, once, an agent you began to use after `rexume install` or one a new version begins to support: Pi, omp, OpenCode, or Antigravity CLI, with the skill file it reads. Such an agent no longer needs a second `rexume install`. A file of these that you deleted still stays deleted. Claude Code and Codex still need `rexume install` the first time, since their hooks live in your own settings.

`rexume uninstall --agent pi` removes Rexume from one agent and keeps it out across upgrades and later installs, while the daemon and the other agents go on; `rexume install --agent pi` sets it up again. The names are `claude`, `codex`, `pi`, `omp`, `opencode`, and `agy`. `rexume status` lists the disabled agents as `disabled_agents`, and `rexume skill show` names them to the orchestrator.

`rexume task start --interactive` now fails at once, naming the `rexume install --agent` that fixes it, for an agent Rexume is not set up for: one you disabled, or one installed since the daemon last started. Before, the task started and its round never ended.

## Fixed

Outside Rex, the Pi extension no longer starts `rexume report pi` with each session, and does nothing else either.

The Rexume skill tells orchestrators to preserve a worker's configured permission mode and sandbox unless the user specifies them. If an override chosen by the orchestrator causes prompts for routine work, it tells the orchestrator to restart the worker in its configured mode.

The skill starts an Antigravity CLI worker interactively for a single answer too. Its print mode denies whatever it would have asked for, and the task shows nothing of the refusal.
