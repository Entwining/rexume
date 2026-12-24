## New

- Group related delegations and outstanding decisions with `rexume task scope`. A new coordinator can inspect and accept the work in a visible local tab.
- Protect a worker with `task keep`, recover a launch ID with `task lookup`, or use `task start --once` for a detached file result that needs no follow-up after success.
- Try a single round on a [paired executor](https://github.com/Entwining/rexume/blob/v0.1.48/docs/cli.md#remote-workers) from the current session. This requires matching versions and an explicit `install --remote` on the executor. Interactive remote panes stay open. An active remote worker cannot delegate work through Rexume.

## Fixed

Repeated reports from the same conversation no longer prevent cleanup of an unused worker. Switching conversations, moving the pane or registering it again protects it. Rexume checks for a move or Undo before treating a missing pane as closed.
