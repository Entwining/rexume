## New

- Add `--results` to `rexume task wait` with `--any` or `--all` to collect finished rounds in one command. Each finished entry includes the same task as `task show ID --round N`, even when the wait times out. Acknowledge each round after reading it.

## Changed

- Task commands and reports can skip starting a `rex` process to identify the server. Rexume reuses the answer in `server.json` only while both the socket file and the listening process match.
- Snapshots can reuse unchanged Git trees. When Rexume verifies that the working tree and index match `HEAD`, it records that tree without storing new objects.

## Fixed

- Rexume can take a snapshot when the index on disk is still sparse after the repository's settings have changed.
