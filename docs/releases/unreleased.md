## New

- After collecting several workers' results with `task wait`, run `rexume task release ID1 ID2` to acknowledge their rounds and release them together. The command prints just the IDs for multiple workers and keeps the full reply for one.
- For a lookup such as checking a version on another host, `rexume skill show inspect` prints just the part of the guide the agent needs. `rexume skill show` still prints the full guide.

## Fixed

- After switching back from a Codex `/side` chat, the main conversation can answer requests and collect results from workers it starts. Each conversation keeps its own tasks. Upgrading leaves existing tasks with their recorded owners.
- When the executor detects a symlink in the parent path of a remote `--result-file`, Rexume now refuses the launch before opening a pane. For a scoped task, dismiss the reservation as prompted. Retry with the physical path and a new `--key`.
- Antigravity CLI now reads the shared `rexume` skill. Once that copy is in place, Rexume removes its duplicate `rexume:rexume` skill from the plugin and keeps the hooks.
