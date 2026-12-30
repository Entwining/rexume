## New

- After collecting several workers' results with `task wait`, run `rexume task release ID1 ID2` to acknowledge their rounds and release them together. The command prints just the IDs for multiple workers and keeps the full reply for one.

## Fixed

- When the executor detects a symlink in the parent path of a remote `--result-file`, Rexume now refuses the launch before opening a pane. For a scoped task, dismiss the reservation as prompted. Retry with the physical path and a new `--key`.
