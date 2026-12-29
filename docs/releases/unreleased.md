## Fixed

- When the executor detects a symlink in the parent path of a remote `--result-file`, Rexume now refuses the launch before opening a pane. For a scoped task, dismiss the reservation as prompted. Retry with the physical path and a new `--key`.
