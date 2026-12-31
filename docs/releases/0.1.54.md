## New

- After collecting several workers' results with `task wait`, run `rexume task release ID1 ID2` to acknowledge their rounds and release them together. The command prints just the IDs for multiple workers and keeps the full reply for one.
- For a lookup such as checking a version on another host, `rexume skill show inspect` prints just the part of the guide the agent needs. `rexume skill show` still prints the full guide.
- If you lose a wait's output, `rexume task list` now shows every finished round you still need to acknowledge, even after a follow-up starts. Use `rexume task list ID` to check just one worker.

## Fixed

- After switching back from a Codex `/side` chat, the main conversation can answer requests and collect results from workers it starts. Existing tasks stay with their recorded owners. If an open conversation reports `no current report` after the upgrade, run `/compact` in the main conversation or exit Codex and run `codex resume ID` for the side chat.
- Codex task commands now require `CODEX_THREAD_ID`. If `CODEX_SESSION_ID` is set, it must match. When a worker shares a pane with a saved side chat, `worker_blocked` warns that either conversation could have opened the dialog.
- When the executor detects a symlink in the parent path of a remote `--result-file`, Rexume now refuses the launch before opening a pane. For a scoped task, dismiss the reservation as prompted. Retry with the physical path and a new `--key`.
- Antigravity CLI now reads the shared `rexume` skill. Once that copy is in place, Rexume removes its duplicate `rexume:rexume` skill from the plugin and keeps the hooks.
- A worker can move on while a notice waits in your agent's queue. Blocked and unread notices now direct the agent to check the worker's current state. Claude Code can also tell the agent when a reported block has already ended.
