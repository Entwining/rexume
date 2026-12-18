Pi's chat shows a Rexume message under its `[rexume]` label without repeating the `[rexume ID]` token at its start. The model and the session file still get the whole text. A Pi that was running before the upgrade shows the old form until it restarts or reloads its extensions.

Notices are worded more precisely: each `task next` takes the earliest unread turn as a new round, a blocked notice asks the owner to read the pane before answering also while a round is open, and one with no round open names the `worker_blocked` field of `task show`.
