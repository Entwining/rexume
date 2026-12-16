After a worker stays blocked for one second, Rexume can now notify an idle owner immediately. A registered `task wait` still takes priority. **Update wait loops.** A wait started after delivery now returns 3 while the worker is still blocked. Pass `--seen EPISODE` with the returned `blocked_episode_id` on subsequent waits to skip that episode. Repeat the flag for multiple workers.

`rexume task wait ID --questions` can now return early with exit status 4 when a Codex worker asks a question while it keeps working. Check the pane before answering and wait again for the result.

`rexume task start` registers a new worker before its program runs. It starts detached unless you give it a tab with `--tab`. A launch key prevents duplicate workers after a lost reply. Use `task add` for a pane you already started. Give each unreleased task its own regular result file. Rexume rejects symbolic links.

`task wait` accepts several IDs with `--any` or `--all`. Read the returned rounds with `task show`, which now includes the worker's conversation ID when known, the round's creation time and the latest matching program report for an open round. The current owner can transfer a task to another running conversation with `task handoff`.

The first command to open the database upgrades it to schema 15. Older binaries cannot open it afterwards. Upgrade the daemon and CLI together.
