-- Rexume state. One SQLite database (state.db) shared by the daemon and the short-lived
-- commands; Store::open sets the connection pragmas and applies this file to a new database.
-- Conventions: every table is STRICT; every closed set of states is a CHECK, and a state the
-- code adds is added to the CHECK, never loosened; every time is Unix milliseconds; an ID this
-- tool mints is UUIDv7 text; a lineage is the Rex ID a resource had when first seen, or a
-- minted ID when another resource holds that one already (store::ensure_lineage). A JSON
-- column is read and written whole by one module, whose serde types are its shape; its validity
-- CHECK is a column constraint so that the column can still be dropped. Table comments are the
-- only place a column's meaning lives.

-- One observation of one server instance, from a confirmed subscription until it ended.
-- 'server_gone': the connection ended and the server then no longer answered as the same
-- instance, so the last observed states are what the server held when it stopped.
-- 'disconnected': only the connection ended, or a daemon died while observing.
-- `error`: why the daemon stopped observing before the connection ended, which `status` shows
-- for the newest epoch; NULL for an epoch that is open, ended with its connection, or ended because
-- the daemon was stopped or replaced.
-- `host_id`: the machine and account the server runs as, as Rex reports it in its status, where
-- servers that see the same files report the same value; NULL when the server reported none, as
-- one without a state directory does, and for an epoch from before version 10.
-- `daemon_version`: the version of the Rexume daemon that observed the epoch; NULL for an epoch
-- from before version 10.
-- AUTOINCREMENT: readers take the newest epoch as MAX(id), and `archive` keeps an epoch under its
-- id, so an id is never reused.
CREATE TABLE IF NOT EXISTS epoch (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  instance_id    TEXT    NOT NULL,
  host_id        TEXT,
  daemon_version TEXT,
  started_at     INTEGER NOT NULL,
  ended_at       INTEGER,
  end_reason     TEXT    CHECK (end_reason IN ('disconnected', 'server_gone')),
  error          TEXT,
  CHECK ((ended_at IS NULL) = (end_reason IS NULL)),
  CHECK (error IS NULL OR ended_at IS NOT NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS epoch_instance ON epoch (instance_id, id);

-- What the server last said about each pane: a cache of the live server while its instance
-- runs, and after 'server_gone' the only record of what the server last said about the pane
-- (foreground and status for the decision to reopen and continue, status time and foreground
-- changes for the cleanup), which, when the system ends every process at once, can come after the
-- pane's programs already ended. `instance_id` is the server instance the row describes; a row on
-- the current instance was seen in that instance's open epoch. A pane the server restored itself
-- keeps its row, which moves to the new instance once the daemon reads the pane there, and its
-- foreground, status, and exit, which describe processes of one instance, start empty. The row
-- goes when the pane closes. Program states are Rex's vocabulary and are not constrained here.
-- `status_kind` and `status_message` are what a `blocked` status says the program waits for (Rex's
-- `kind`) and its one line of text (Rex's `msg`), as reported and unconstrained like the state;
-- NULL when the status gives none. `status_pid` and `status_name` are the process that reported the
-- status, which need not be the foreground, and `status_at` is the time Rex gives the status.
-- `last_exit` is the exit code of the program the terminal started (Rex's child_exited), which a
-- pane reports once, or -1 when a signal ended it; it is attributed to a task by the pane having
-- that program as its foreground when the task was registered. `fg_changes` counts the times the
-- daemon found a different foreground process, a foreground that
-- appeared or went included, or the exit of an occupant's `agent_pid`, since the row came to its
-- instance; a report about the same process, as when it changes directory or a client starts
-- receiving the terminal's output, does not count.
-- `fg_generation` is Rex's count of its process_changed events for the terminal, which moves on
-- those reports too, so it serves only to drop a report older than the one recorded and to tell a
-- waiting restore that the pane was reported again.
-- `fg_start` distinguishes reuse of `fg_pid` on this instance. Process start keys are kernel
-- start values (microseconds on macOS, ticks since boot on Linux), NULL when unavailable.
-- `session_id` and `window_id` are the last observed placement, retained through a possible
-- Undo. A known session with no window means detached. `child_pid` is the local process Rex
-- started for the terminal, used to wake a check when a hidden session stops. `missing_since`
-- and `missing_instance_id` record when and on which server a pane was first missing.
-- That server can be newer than the last foreground recorded above. `reopened_elsewhere`
-- means another pane reported this conversation on a later server before this pane returned.
CREATE TABLE IF NOT EXISTS block (
  lineage        TEXT    PRIMARY KEY,
  instance_id    TEXT    NOT NULL,
  fg_pid         INTEGER,
  fg_start       INTEGER,
  fg_generation  INTEGER,
  fg_changes     INTEGER NOT NULL DEFAULT 0,
  status         TEXT,
  status_kind    TEXT,
  status_message TEXT,
  status_pid     INTEGER,
  status_name    TEXT,
  status_at      INTEGER,
  last_exit      INTEGER,
  session_id     TEXT,
  window_id      TEXT,
  child_pid      INTEGER,
  missing_since  INTEGER,
  missing_instance_id TEXT,
  reopened_elsewhere INTEGER NOT NULL DEFAULT 0 CHECK (reopened_elsewhere IN (0, 1))
) STRICT;
CREATE INDEX IF NOT EXISTS block_session ON block (instance_id, session_id);

-- Which live Rex ID stands for which lineage on one server instance, bound the first time the
-- daemon, a hook, or a task command sees the ID there (store::ensure_lineage). A resource the
-- server brought back itself under an ID an earlier instance's row binds keeps that row's
-- lineage, so the earlier instance's rows stay until the current instance's sessions and blocks
-- are first read. A lineage that differs from its live ID comes from a session an earlier
-- version recreated. One lineage per live ID and one live ID per lineage on an instance; a
-- binding that would break that is an error, not a silent second row.
CREATE TABLE IF NOT EXISTS live (
  instance_id TEXT NOT NULL,
  live_id     TEXT NOT NULL,
  lineage     TEXT NOT NULL,
  PRIMARY KEY (instance_id, live_id)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS live_lineage ON live (instance_id, lineage);

-- A runtime's own conversation and what reopens it. `runtime` has no CHECK: the set of
-- runtimes grows in code (enum Runtime), which refuses an unknown name before writing.
-- `settings` is a JSON object owned by the runtime's module (model, effort, provider, ...,
-- whatever its resume command needs); a later report merges into it (json_patch), so a value
-- a resumed session's start omits is kept and one the report sets to null is removed.
-- `transcript` is the runtime's own file of the conversation, from which the runtime reopens it,
-- and which a later report without one leaves in place. Codex's and Pi's turns are read from that
-- file; the others' from a record in the state directory, written by Claude Code's or agy's turn hooks,
-- the omp extension, the OpenCode plugin, or `rexume acp` and named by `runtime` and `native_id`
-- (Runtime::record). OpenCode's and ACP agents' sessions have no file Rexume knows. An `acp`
-- conversation's `native_id` is Rexume's own; the agent's session ID is in `settings`.
-- `resumable` is 0 for a conversation its runtime cannot reopen, such as a run its runtime keeps
-- no record of or a Pi or omp session without a session file.
-- `reported_at` is when the conversation was last reported.
CREATE TABLE IF NOT EXISTS conversation (
  runtime     TEXT    NOT NULL,
  native_id   TEXT    NOT NULL,
  transcript  TEXT,
  resumable   INTEGER NOT NULL CHECK (resumable IN (0, 1)),
  settings    TEXT    NOT NULL DEFAULT '{}' CHECK (json_type(settings) = 'object'),
  reported_at INTEGER NOT NULL,
  PRIMARY KEY (runtime, native_id)
) STRICT, WITHOUT ROWID;

-- The conversation whose process last reported itself as a pane's foreground program, or that a
-- restore's gate started, recorded as the gate's process, or as the child of that process the
-- pane last showed in the foreground when a shell function runs the conversation, until it
-- reports itself:
-- the pane's current binding, not its history. A report may come before the daemon has seen the
-- pane, so there is no reference to `block`; store::forget_block deletes the occupant with the
-- block, and the sweep an earlier instance's occupant whose pane it forgot. `transport` is a
-- JSON object owned by the runtime's module: how a message or a control reaches this process. It
-- holds Claude Code's messaging socket, known only from its report, and `controls`, an array of the
-- controls the process handles, 'cancel' and 'answer', which each report replaces with the rest of
-- the object; without it the process handles none; and `steers`, true when the integration can
-- put a notice into the running turn. `pid`
-- and `pid_name` are the process and the name Rex reported for it, which tell whether a pane's
-- later status came from the same process; a process the gate recorded has no name until it
-- reports, and matches any name. `agent_pid` is the agent's own process when Rex reported another
-- as the foreground, as it may the login shell through which it resumed the agent: that shell runs
-- the agent in its own process group and goes on as an interactive shell under the same ID when the
-- agent exits, so Rex reports no foreground change then. The daemon reads on each of the pane's
-- events whether `agent_pid` still runs, and at its exit counts the foreground leaving `pid` and
-- moves `agent_pid` to `pid`, while `pid_name` still names the shell (`daemon::block::agent_gone`);
-- NULL when the agent's process is `pid`, and before version 14. `previous_pid` is the `pid` the
-- row held for the same conversation on the earlier server instance, kept when a report from a
-- later instance replaced the row while the pane's `block` row still described the earlier one, as
-- the report of a program Rex resumed does when it comes before the daemon plans the pane, so that
-- the plan can still tell whether the conversation was the pane's foreground there; a later report
-- of the same conversation on the same instance keeps it, and any other report clears it; NULL
-- otherwise, and before version 14. `instance_id` is the server
-- instance they are from, NULL for a report before version 3 that no epoch dates. `own_program`:
-- the conversation's process was the terminal's own program rather than one started from its shell,
-- so its exit is the terminal's, as a conversation an earlier version's restore started was; NULL,
-- unknown, before version 3.
-- `start_position`: the length of the conversation's record of turns when the process was
-- first recorded, where a task bound to this report starts reading, so that turns the record
-- already held, as a resumed conversation's does, never belong to a task; 0 before version 4, and
-- for Claude Code before version 8. A later report of the same conversation from the same
-- process, such as Claude Code's after a compaction or its first after the gate started it, keeps
-- it. `left_fg_changes`: the pane's `fg_changes` when the daemon last found the foreground move
-- off `pid`, so that a count that has not moved since shows that no other process took the pane's
-- foreground after it; NULL while the process has not left the foreground since it was recorded,
-- and before version 11.
-- `pid_start` and `agent_start` are the process start keys for `pid` and `agent_pid`.
-- `binding_id` identifies one execution of one conversation here, including across repeated
-- reports. `bound_at` dates its first report, `reported_at` the latest. Older rows have neither
-- a binding ID nor a first report time.
CREATE TABLE IF NOT EXISTS occupant (
  block_lineage     TEXT    PRIMARY KEY,
  runtime           TEXT    NOT NULL,
  native_id         TEXT    NOT NULL,
  instance_id       TEXT,
  pid               INTEGER NOT NULL,
  pid_start         INTEGER,
  pid_name          TEXT,
  agent_pid         INTEGER,
  agent_start       INTEGER,
  binding_id        TEXT,
  bound_at          INTEGER,
  previous_pid      INTEGER,
  own_program       INTEGER CHECK (own_program IN (0, 1)),
  transport         TEXT    CHECK (transport IS NULL OR json_type(transport) = 'object'),
  start_position    INTEGER NOT NULL DEFAULT 0,
  left_fg_changes   INTEGER,
  reported_at       INTEGER NOT NULL,
  FOREIGN KEY (runtime, native_id) REFERENCES conversation (runtime, native_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS occupant_conversation ON occupant (runtime, native_id, reported_at);

-- A saved Codex side chat can issue task commands alongside its parent. Only the execution
-- that reported it hosts it, even if another pane or a later launch resumes the same parent.
-- A side chat resumed on its own becomes an occupant and loses this association.
CREATE TABLE IF NOT EXISTS codex_side (
  native_id  TEXT PRIMARY KEY,
  parent_id  TEXT NOT NULL,
  binding_id TEXT NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS codex_side_binding ON codex_side (binding_id);

-- The conversation that runs a task command or receives a notice (`caller_id`) and the
-- foreground that hosts it. Only the occupant itself is a worker or a restore target.
CREATE VIEW IF NOT EXISTS task_host AS
  SELECT c.native_id AS caller_id, o.*
  FROM conversation c
  LEFT JOIN codex_side s ON c.runtime = 'codex' AND s.native_id = c.native_id
  JOIN occupant o ON o.runtime = c.runtime AND o.native_id = COALESCE(s.parent_id, c.native_id)
    AND (s.binding_id IS NULL OR s.binding_id = o.binding_id);

-- A conversation reopened in a pane the server restored itself, one row per pane and server
-- instance, planned from the pane's record on the earlier instance. The conversation comes to run
-- there in one of two ways, and `state` says which. Rexume starts it: Rex starts a login shell in a
-- pane where it resumes no program, the daemon types `rexume gate ID` into that shell once, and the
-- gate claims the row before it starts the conversation, so the line runs the conversation at most
-- once however often it is typed or run again. Or it runs there before anything is typed, started
-- without Rexume, as Rex's Program Resume starts a program that reported its resume command.
-- `start` is what the plan starts and `plan` holds the launch details the gate consumes whole
-- (restore::Plan). `session_label` is the label of the pane's session when the row was planned,
-- which `status` shows. `created_at` is taken before the planner reads the conversation's record,
-- so a report that arrives while it reads counts as later than the plan.
-- `state`: 'planned' until the line is typed, `note` saying why it still waits; 'typed' once the
-- daemon is about to type it, committed with `typed_at` before the write, so it is never typed
-- again; 'claimed' once the gate claimed the row, with `claimed_at`, `pid`, the gate's process,
-- which the shell it becomes keeps and whose foreground children the daemon takes for the
-- conversation until it reports itself, and `started`, what the gate starts, committed before it
-- starts it: 'shell' when the conversation had reported from another pane since the plan, which
-- leaves the pane's shell as it is, and 'agent' instead of 'continue' when the conversation's
-- record showed a prompt or a turn's end after what the plan read. 'unknown' when no gate claimed
-- the row soon after the write, which may not have reached the shell; a gate that starts later
-- still claims it. 'opened' when, before anything was typed, the conversation was the pane's
-- occupant on this instance: nothing is typed from then on, the pane keeps that conversation, and
-- the row does not record whether Rex or a person started it; `typed_at`, `claimed_at`, `pid`, and
-- `started` are the gate's and stay NULL. 'skipped' when nothing was typed because the pane was in
-- use, closed, or the conversation reported from another pane, and 'failed' when the server refused
-- the write; `note` says which. A row that ends 'skipped' or 'failed' started no conversation and
-- found none in the pane.
-- `continuation_state`: how the plan's prompt goes to a conversation found 'opened' whose `start`
-- is 'continue', through its runtime's transport instead of the gate's command line. 'pending'
-- until the conversation can take it, `note` saying why it still waits or why a send failed before
-- anything left; 'sending' once the daemon claimed the send, committed before it; 'sent' once the
-- transport took it; 'unknown' when the send may have happened, also when a daemon that started
-- found the row 'sending', so it is never sent again; 'skipped' when it is never sent, because the
-- conversation's record showed a prompt or a turn's end after what the plan read, the turn's cancel
-- was requested or it waits on a request, the conversation could not take it within the time a pane
-- is waited for, or Rexume sends none to its runtime, `note` saying which. NULL on every other row.
CREATE TABLE IF NOT EXISTS restore (
  id                 TEXT    PRIMARY KEY,
  instance_id        TEXT    NOT NULL,
  block_lineage      TEXT    NOT NULL,
  session_label      TEXT,
  start              TEXT    NOT NULL CHECK (start IN ('agent', 'continue')),
  runtime            TEXT    NOT NULL,
  native_id          TEXT    NOT NULL,
  plan               TEXT    NOT NULL CHECK (json_valid(plan)),
  state              TEXT    NOT NULL
    CHECK (state IN ('planned', 'typed', 'claimed', 'unknown', 'opened', 'skipped', 'failed')),
  note               TEXT,
  created_at         INTEGER NOT NULL,
  typed_at           INTEGER,
  claimed_at         INTEGER,
  started            TEXT    CHECK (started IN ('shell', 'agent', 'continue')),
  pid                INTEGER,
  continuation_state TEXT
    CHECK (continuation_state IN ('pending', 'sending', 'sent', 'unknown', 'skipped')),
  CHECK ((typed_at IS NOT NULL) = (state IN ('typed', 'claimed', 'unknown'))),
  CHECK ((claimed_at IS NOT NULL) = (state = 'claimed')),
  CHECK ((pid IS NULL) = (claimed_at IS NULL)),
  CHECK ((started IS NULL) = (claimed_at IS NULL)),
  CHECK (started IS NULL OR started = start OR started = 'shell'
         OR (start = 'continue' AND started = 'agent')),
  CHECK ((continuation_state IS NOT NULL) = (state = 'opened' AND start = 'continue')),
  FOREIGN KEY (runtime, native_id) REFERENCES conversation (runtime, native_id)
) STRICT;
-- One plan per pane and instance.
CREATE UNIQUE INDEX IF NOT EXISTS restore_pane ON restore (instance_id, block_lineage);
-- One process per conversation: on one server instance a conversation is reopened in at most one
-- pane. A second plan for it conflicts here and that pane keeps its shell. The foreign key
-- (runtime, native_id) has no index of its own: its parent rows are deleted only by the retention
-- sweep, which filters with NOT EXISTS first.
CREATE UNIQUE INDEX IF NOT EXISTS restore_executor ON restore (instance_id, runtime, native_id);

-- Work an orchestrator's conversation handed to a worker pane: which conversation owns it, which
-- pane does it, and what happens to the pane afterwards. Panes are named by lineage, not
-- referenced: a task outlives its pane's row. A task with `result_file` is a non-interactive run
-- whose result is that file; without one it is an interactive worker whose rounds take turns
-- from one conversation's record. `worker_pid` is the pane's foreground process when the task was
-- registered, which is the program whose exit ends a non-interactive run, and `worker_instance_id`
-- the server instance it ran on: a PID names a process only there, so a pane recorded on another
-- instance shows nothing of the run. It is NULL for a task registered before version 3 when no
-- epoch showed the instance, and such a task's run counts as the recorded pane's. `worker_runtime`
-- and `worker_native_id` are the worker's conversation, a run's as an interactive worker's, bound
-- once (at registration when the pane's foreground process had reported, else by the daemon, while
-- a round is open, once the pane's occupant reported after registration or is its foreground
-- process) and never moved to a conversation that takes over the pane later; NULL for a worker
-- that reported none, as a run that is no agent does, and for a run from before version 10.
-- `position`: byte offset into that conversation's record of turns up to which every finished turn
-- has been taken by a round; it starts at the bound report's `occupant.start_position` and moves
-- in the transaction that takes a turn, so a run's, whose rounds take no turn, stays where its
-- conversation's record began; 0 for a Claude Code worker's task upgraded from before version 8.
-- `released_at`: when the orchestrator released the worker; a released task starts no more rounds,
-- and only its pane may be closed. `pane_state`: 'open' while the pane exists and Rexume has
-- neither closed nor given it up; 'closing' while the daemon, the only closer, holds the pane for
-- one close attempt, or while a restore holds a retired worker's pane the server restored until it
-- closes or keeps it (add and new rounds refuse it); 'closed' once the pane is gone, by Rexume or
-- by the user; 'kept' when the pane was found in use, or the server restored it and it did not
-- show its shell with nothing typed, and is left to whoever uses it, `pane_note` saying why, which
-- a kept pane that closes later keeps. A close the daemon put off writes its reason to `pane_note`
-- and leaves 'open'; any other close clears the note. A pane the orchestrator asked to keep is
-- never 'closing' or 'kept'. `meta`: a JSON object `task add` took from `REXUME_TASK_META`, stored
-- and exported whole; Rexume defines no key of it and reads none. `worktree`: the top level of the
-- Git working tree the pane's foreground program stood in when the task was registered, as
-- `git rev-parse --show-toplevel` resolved Rex's `cwd` for it, fixed then: the tree the task's
-- snapshots are of. When it is NULL, `worktree_note` says why there was none, and both are NULL for
-- a task registered before version 10.
CREATE TABLE IF NOT EXISTS task (
  id                 TEXT    PRIMARY KEY,
  title              TEXT    NOT NULL,
  owner_runtime      TEXT    NOT NULL,
  owner_native_id    TEXT    NOT NULL,
  worker_lineage     TEXT    NOT NULL,
  worker_pid         INTEGER,
  worker_instance_id TEXT,
  result_file        TEXT,
  keep_pane          INTEGER NOT NULL CHECK (keep_pane IN (0, 1)),
  worker_runtime     TEXT,
  worker_native_id   TEXT,
  position           INTEGER NOT NULL DEFAULT 0,
  released_at        INTEGER,
  pane_state         TEXT    NOT NULL DEFAULT 'open'
    CHECK (pane_state IN ('open', 'closing', 'closed', 'kept')),
  pane_note          TEXT,
  pane_closed_at     INTEGER,
  created_at         INTEGER NOT NULL,
  meta               TEXT    NOT NULL DEFAULT '{}' CHECK (json_type(meta) = 'object'),
  worktree           TEXT,
  worktree_note      TEXT,
  CHECK ((worker_runtime IS NULL) = (worker_native_id IS NULL)),
  CHECK (worktree IS NULL OR worktree_note IS NULL),
  CHECK ((pane_state = 'closed') = (pane_closed_at IS NOT NULL)),
  CHECK (pane_state != 'kept' OR pane_note IS NOT NULL),
  CHECK (pane_state NOT IN ('closing', 'kept') OR keep_pane = 0),
  CHECK (pane_state != 'closing' OR released_at IS NOT NULL),
  FOREIGN KEY (owner_runtime, owner_native_id) REFERENCES conversation (runtime, native_id),
  FOREIGN KEY (worker_runtime, worker_native_id) REFERENCES conversation (runtime, native_id)
) STRICT;
CREATE INDEX IF NOT EXISTS task_owner ON task (owner_runtime, owner_native_id);
CREATE INDEX IF NOT EXISTS task_worker ON task (worker_lineage);
CREATE INDEX IF NOT EXISTS task_worker_conversation ON task (worker_runtime, worker_native_id);

-- One round of a task: one result the orchestrator collects. A new round is a new row and an
-- earlier round keeps its result, so the rounds are the task's history. An interactive round takes
-- at most one turn from the task's worker record: `turn_start` is the byte offset where that turn
-- starts, which identifies it however often the record is read again, and an answered turn's
-- `result_ref` identifies it too, also for a round upgraded from version 1 without a `turn_start`;
-- so no two rounds of a task take the same turn. A Claude Code worker's round from before version
-- 8 names no turn in the record its turn hooks write, which starts after it. A round with a
-- `request` row takes the turn that took its request in; any other takes the earliest turn after
-- the task's `position` that no round took. A request round sent while the task has an open round
-- is 'queued' behind it: it starts in the transaction that finishes the open round, or ends there
-- as 'dropped' when the worker can take no further request, as it does when its owner abandons it;
-- a dropped round never ran, so it never stands for the task's latest result.
-- `waiter_pid`: the `task wait` process that takes the round's finished notice, and while the round
-- is open its task's blocked notice, itself while it runs; a wait takes its place whenever it is
-- empty or names a process that is gone.
-- An open round is 'blocked' exactly while its task has a `blocked_episode` that has not ended,
-- so a round that starts during an episode starts as 'blocked'. A round is
-- 'completed' exactly when its result is saved here, in the transaction that also writes its
-- finished notice; every final state sets `finished_at`. A round is 'abandoned' when its owner
-- stopped waiting for it with `task abandon`, which acknowledges it in the same transaction and
-- leaves the worker as it is.
-- `finished_instance_id`, `finished_status_at`, and `finished_fg_changes` are the worker pane's
-- record when the round finished, to tell later activity in the pane apart: its server instance,
-- NULL when the pane was not recorded or the round finished before version 3 and no epoch dates
-- it, and its status time and `fg_changes`, which mean something only on that instance.
-- `finished_fg_changes` is NULL when the pane was not recorded, and for a round finished before
-- version 10 unless its pane's `fg_generation` was recorded then and has not moved since: whether
-- a program ran there is unknown.
-- `finished_binding_id` records the worker conversation's binding when the round ended. NULL
-- for older rounds and when no matching execution was known. Neither authorizes disposal.
-- `acked_at`: when the owner acknowledged the result. `result_ref` is the record ID of an
-- interactive worker's answer (for Claude Code, agy and omp, the ID of the `stop` or `end` line that
-- ends its turn in their record; for OpenCode, its message ID; for `acp`, the turn's number), or a
-- non-interactive run's result file; `note` says why a round ended without a result. `result` is
-- last: the one large column, so reads of the others never cross its overflow pages.
CREATE TABLE IF NOT EXISTS task_round (
  task_id              TEXT    NOT NULL REFERENCES task (id) ON DELETE CASCADE,
  round                INTEGER NOT NULL,
  waiter_pid           INTEGER,
  state                TEXT    NOT NULL CHECK (state IN ('queued', 'running', 'blocked', 'completed',
                                                         'cancelled', 'failed', 'terminated',
                                                         'worker_closed', 'abandoned', 'dropped')),
  note                 TEXT,
  finished_at          INTEGER,
  finished_instance_id TEXT,
  finished_status_at   INTEGER,
  finished_fg_changes  INTEGER,
  finished_binding_id  TEXT,
  acked_at             INTEGER,
  created_at           INTEGER NOT NULL,
  turn_start           INTEGER,
  result_ref           TEXT,
  result               TEXT,
  PRIMARY KEY (task_id, round),
  CHECK ((state IN ('queued', 'running', 'blocked')) = (finished_at IS NULL)),
  CHECK ((state = 'completed') = (result IS NOT NULL)),
  CHECK ((state = 'completed') = (result_ref IS NOT NULL)),
  CHECK (turn_start IS NULL OR state IN ('completed', 'cancelled', 'failed')),
  CHECK (acked_at IS NULL OR finished_at IS NOT NULL)
) STRICT;
-- A task has at most one open round, which the rounds queued behind it wait for.
CREATE UNIQUE INDEX IF NOT EXISTS task_round_open ON task_round (task_id) WHERE state IN ('running', 'blocked');
CREATE UNIQUE INDEX IF NOT EXISTS task_round_turn ON task_round (task_id, turn_start);

-- One thing an interactive task's worker waited on, as its owner was shown it, from `task add`
-- until the task is released, whether or not a round is open; before version 16, everything it
-- waited on while its status stayed `blocked`. An episode begins while the task's own conversation,
-- or the registered worker process until a conversation is bound, reports `blocked` from the
-- worker's pane on the observed server instance: at once when the worker's record shows a request
-- pending, and otherwise once that status has lasted a grace, which starts again when an earlier
-- episode ends. The row is inserted in the transaction that
-- makes the open round, if any, 'blocked' and writes the episode's notice, whose `round` says
-- which round was open. `kind`, `message`, and `status_at` are the pane's `status_kind`,
-- `status_message`, and `status_at` at that moment and stay as they are when a later status, still
-- `blocked`, says otherwise. `started_at` is that transaction's time, which is also the notice's
-- `created_at`; `status_at` is when Rex says the worker began to wait. A round finishing does not
-- end the episode. It ends once, in the transaction that ends it: 'status_changed' when the pane's
-- status was replaced by one that is not `blocked` or was removed; 'input_request_changed' when
-- the status stayed `blocked` and the pending request became another, none, or the first;
-- 'server_gone' when the pane was first recorded on a later server instance or a pass found its
-- record on an earlier one; 'occupant_changed' when a pass found the status no longer reported by
-- the task's conversation in the pane; 'task_released' when the owner released the task;
-- 'pane_closed' when the worker's pane closed, which also removes its status. 'round_finished',
-- the round's end, is in episodes ended before version 12. A later block is another row.
-- `input_request` is the request the worker's integration recorded, written with the row and never
-- again; NULL when only the status told of the block, and before version 16. Its keys: `type`,
-- what is asked, so far only 'permission'; `id`, which the integration mints for this one
-- occurrence, since agents reuse their own; `title`; `kind`, the tool's category; `input_preview`,
-- what the tool would do, as text, with `truncated` true when it was cut; `answerable`, false when
-- the integration shows the request but cannot answer it; and `options`, each with the `id` that
-- stands for the agent's own decision, a `name`, and a `kind`. The integration leaves out what it
-- does not know and bounds the rest: 256 bytes for the title, 4096 for the preview, 16 options,
-- and 128 bytes for each of their IDs and names. An ID is never cut: options that do not fit are
-- left out, with `answerable` false.
-- `input_response` is how that request ended, as the integration recorded it, written once and
-- also into an episode that has ended: `outcome`, 'selected' or 'cancelled'; `option`, the chosen
-- option's `id`; and `by`, who settled it: the task's 'owner', someone in the 'pane', a 'cancel'
-- of the turn, or the 'agent', which withdrew it. NULL until then, when the integration recorded no
-- outcome, and when, with no round open, the pane closed or the task was released before the
-- daemon read the outcome and the daemon stopped before its next pass. Kept here because the
-- worker's record is deleted with its conversation.
CREATE TABLE IF NOT EXISTS blocked_episode (
  id             TEXT    PRIMARY KEY,
  task_id        TEXT    NOT NULL REFERENCES task (id) ON DELETE CASCADE,
  kind           TEXT,
  message        TEXT,
  status_at      INTEGER,
  started_at     INTEGER NOT NULL,
  ended_at       INTEGER,
  end_reason     TEXT    CHECK (end_reason IN ('status_changed', 'round_finished', 'server_gone',
                                               'occupant_changed', 'task_released', 'pane_closed',
                                               'input_request_changed')),
  input_request  TEXT    CHECK (input_request IS NULL OR json_type(input_request) = 'object'),
  input_response TEXT    CHECK (input_response IS NULL OR json_type(input_response) = 'object'),
  CHECK ((ended_at IS NULL) = (end_reason IS NULL)),
  CHECK (input_response IS NULL OR input_request IS NOT NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS blocked_episode_task ON blocked_episode (task_id);
-- A task has at most one episode that has not ended.
CREATE UNIQUE INDEX IF NOT EXISTS blocked_episode_open ON blocked_episode (task_id)
  WHERE ended_at IS NULL;

-- The prompt a request round hands to the worker, which the daemon, the only sender, delivers to
-- the worker's conversation. It moves through a notice's states with their meanings, aimed at the
-- worker: 'pending' until sent, with `note` saying why it still waits or why a send failed before
-- anything left; 'sending' as the daemon's claim; 'sent', 'accepted', or 'unknown' after the send,
-- never sent again; 'delivered' once the worker's record shows it received; 'superseded' when its
-- round ended before it was sent, or during a send that failed before anything left, so it is never
-- sent. `id` is the token the request's text carries and the worker's record is searched for.
-- `attempts`: how often the daemon claimed the request as 'sending', a claim whose send failed
-- before anything left included; 0 for one claimed only before version 10. `sent_at`: when the
-- daemon claimed it for a send that may have left, kept through every state after 'sending' and
-- cleared when a send that failed before anything left returns it to 'pending' or 'superseded';
-- NULL for one sent before version 10. `delivered_at`: when the daemon saw the worker's record
-- show it received, which for Claude Code is when the turn that took it in ended; NULL before
-- version 10. `text` is the message, last.
CREATE TABLE IF NOT EXISTS request (
  id           TEXT    PRIMARY KEY,
  task_id      TEXT    NOT NULL,
  round        INTEGER NOT NULL,
  state        TEXT    NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending', 'sending', 'sent', 'accepted', 'delivered', 'unknown',
                     'superseded')),
  note         TEXT,
  attempts     INTEGER NOT NULL DEFAULT 0,
  sent_at      INTEGER,
  delivered_at INTEGER,
  text         TEXT    NOT NULL,
  UNIQUE (task_id, round),
  CHECK (sent_at IS NULL OR state NOT IN ('pending', 'superseded')),
  CHECK (delivered_at IS NULL OR state = 'delivered'),
  FOREIGN KEY (task_id, round) REFERENCES task_round (task_id, round) ON DELETE CASCADE
) STRICT;

-- What a task's owner is told about its worker. `kind` 'finished': a round finished; one per round,
-- written in the transaction that finishes it. 'blocked': the worker began a blocked episode; one
-- per episode, written in the transaction that inserts the episode, which `blocked_episode_id`
-- names; NULL for a blocked notice from before version 10 whose episode had ended. 'unread': while
-- the task had no open round and was not released, the worker finished a turn no round took after
-- the turns the task's notices had reported; the daemon writes it, and a task has at most one
-- 'pending'. `round`: for 'finished', the round that finished; for 'blocked', the round open when
-- the episode began, NULL when none was; NULL for 'unread'. `created_at`: when the notice was
-- written, the time that transaction gives the round's `finished_at` or the episode's
-- `started_at`, and what the notice is due from. Exactly one claimant, the daemon or the owner's
-- own `task wait` or acknowledgement, moves a notice out of 'pending'. 'sending' is the running
-- daemon's claim and every state after it is the daemon's.
-- 'unknown': the send may have happened, so only the owner's own record settles it, never a resend.
-- 'superseded': the notice is never sent, because before anything was sent the owner took it
-- through `task wait`, acknowledged the round, the blocked episode ended, or, for 'unread', a round
-- started, the task was released, or an earlier notice had reported its turns (`note` says which).
-- A 'pending' notice with a `note` is one whose send failed before anything left. `id` is the token
-- the notice text carries and the owner's record is searched for. `sent_at`: when the daemon
-- claimed the notice for a send that may have left, kept through every state after 'sending'. A
-- send that failed before anything left clears `sent_at` and returns the notice to 'pending', or to
-- 'superseded' if it was no longer needed by then. A 'pending' or 'superseded' notice therefore has
-- no `sent_at`; neither does one sent before version 5. `unread_end`: the offset into the worker's
-- record of turns just after the last unread turn the notice's text reports, counted as
-- `task.position` is, set by the claim that fixes the text and cleared with `sent_at`; NULL when
-- the text reports none and for a notice claimed before version 12. The owner has been told of
-- every turn before the largest `unread_end` among the task's notices. An owner gets its next
-- notice only once none is still on its way ('sending', 'sent', or 'accepted') that was sent after
-- the owner's pane last reported a status (`block.status_at`), except that a working owner that
-- `steers` gets a stopped worker's at once. `attempts`: as a request's.
-- `delivered_at`: when the daemon saw the owner's record show it received; `superseded_at`: when it
-- became 'superseded', which for one `task wait` took is when the owner's wait returned with it;
-- both NULL before version 10. The foreign key `blocked_episode_id` has no index of its own: an
-- episode is deleted only with its task, by the retention sweep, in the statement that deletes the
-- task's notices.
CREATE TABLE IF NOT EXISTS notice (
  id                 TEXT    PRIMARY KEY,
  task_id            TEXT    NOT NULL REFERENCES task (id) ON DELETE CASCADE,
  round              INTEGER,
  kind               TEXT    NOT NULL CHECK (kind IN ('finished', 'blocked', 'unread')),
  blocked_episode_id TEXT    REFERENCES blocked_episode (id),
  state              TEXT    NOT NULL CHECK (state IN ('pending', 'sending', 'sent', 'accepted',
                                                       'delivered', 'unknown', 'superseded')),
  note               TEXT,
  attempts           INTEGER NOT NULL DEFAULT 0,
  created_at         INTEGER NOT NULL,
  sent_at            INTEGER,
  delivered_at       INTEGER,
  superseded_at      INTEGER,
  unread_end         INTEGER,
  CHECK (kind != 'finished' OR round IS NOT NULL),
  CHECK (kind != 'unread' OR round IS NULL),
  CHECK (blocked_episode_id IS NULL OR kind = 'blocked'),
  CHECK (sent_at IS NULL OR state NOT IN ('pending', 'superseded')),
  CHECK (unread_end IS NULL OR state NOT IN ('pending', 'superseded')),
  CHECK (kind != 'unread' OR state IN ('pending', 'superseded') OR unread_end IS NOT NULL),
  CHECK (delivered_at IS NULL OR state = 'delivered'),
  CHECK (superseded_at IS NULL OR state = 'superseded'),
  FOREIGN KEY (task_id, round) REFERENCES task_round (task_id, round) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS notice_round ON notice (task_id, round);
-- Every daemon pass reads the pending notices, and a task that is not released keeps its notices.
CREATE INDEX IF NOT EXISTS notice_pending ON notice (created_at, id) WHERE state = 'pending';
-- One finished notice per round, at most one blocked notice per task that may still be sent, and
-- at most one unread notice per task that is not claimed. The second holds because only the daemon
-- begins an episode, ending the earlier one first, and it sends a claimed notice within the same
-- pass, while a stopped daemon's 'sending' rows become 'unknown' when the next one starts: no
-- blocked notice is 'sending' when an episode begins.
CREATE UNIQUE INDEX IF NOT EXISTS notice_finished ON notice (task_id, round) WHERE kind = 'finished';
CREATE UNIQUE INDEX IF NOT EXISTS notice_blocked_unsent ON notice (task_id)
  WHERE kind = 'blocked' AND state IN ('pending', 'sending');
CREATE UNIQUE INDEX IF NOT EXISTS notice_unread_pending ON notice (task_id)
  WHERE kind = 'unread' AND state = 'pending';

-- The worker's tree at one side of a round: what `git add -A` would stage in the task's
-- `worktree`, as the ID of the Git tree object that holds it. 'before' is taken by the command that
-- started the round, `task add`, `task next`, or a `task send` that started it at once, before that
-- command's transaction, and recorded in it; a round that started from the queue has none. 'after'
-- is taken by the first of the owner's commands on the task after the round finished, while the
-- round is still the task's latest; a round a queued one followed has none, since its worker went
-- on with the next round first. A snapshot is the tree when its command ran: a round's snapshots do
-- not bound its turn, as its times do not, and two equal trees show equal endpoints, not that
-- nothing changed between them. `tree` is NULL when the snapshot could not be taken, `note` saying
-- why. `created_at` is when the snapshot began. The objects a tree names that the repository did
-- not hold are in the state directory's `snapshots/TASK_ID/objects` until the sweep deletes
-- `snapshots/TASK_ID`, once the task is archived and nothing was written there for 30 days.
CREATE TABLE IF NOT EXISTS snapshot (
  task_id    TEXT    NOT NULL,
  round      INTEGER NOT NULL,
  side       TEXT    NOT NULL CHECK (side IN ('before', 'after')),
  tree       TEXT,
  note       TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (task_id, round, side),
  CHECK ((tree IS NULL) != (note IS NULL)),
  FOREIGN KEY (task_id, round) REFERENCES task_round (task_id, round) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- The space the snapshots' objects take in the state directory, which all rows' `bytes` together
-- keep within the limit `docs/cli.md` gives: one row per capture that may have written objects to
-- `snapshots/TASK_ID`. `id` names the capture's lock file `snapshots/TASK_ID/ID.lock`, on which
-- every process of the capture holds a `flock`, and its objects directory `snapshots/TASK_ID/ID`,
-- created after the row and deleted before the lock file. A 'reserved' row's capture has not
-- finished, and `bytes` is the size of the files it listed, or, once the capture ended without
-- deleting all it wrote, the space what it left takes, or the whole limit when that could not be
-- measured: whoever can take the lock deletes the directory and then the row, and a row whose lock
-- file is gone is one a capture or reclaimer killed in between left. A 'kept' row's objects are the
-- task's, and `bytes` is the disk space they take: they are in `snapshots/TASK_ID/objects`, or
-- still in the capture's directory while its lock file exists, and whoever can take the lock moves
-- them there. There is no foreign key to `task`: `task add` takes its snapshot before the task row
-- exists, and a task's directory outlives the task until the sweep deletes it and then its rows.
-- Neither archived nor exported.
CREATE TABLE IF NOT EXISTS snapshot_space (
  task_id TEXT    NOT NULL,
  id      TEXT    NOT NULL,
  state   TEXT    NOT NULL CHECK (state IN ('reserved', 'kept')),
  bytes   INTEGER NOT NULL CHECK (bytes >= 0),
  PRIMARY KEY (task_id, id)
) STRICT, WITHOUT ROWID;

-- This database's identity, one row. `source_id` is minted when the database is created or
-- upgraded to version 10 and never changes. `export` gives it in its header, so that a reader of
-- several databases' exports can tell their entities apart: `epoch.id` counts from 1 in each.
CREATE TABLE IF NOT EXISTS store (
  id        INTEGER PRIMARY KEY CHECK (id = 1),
  source_id TEXT    NOT NULL
) STRICT;

-- What the retention sweep removed, kept as it stood: one row per task, restore, or epoch, inserted
-- in the transaction that deletes the entity's rows and never updated or deleted, which `export`
-- relies on. `entity_id` is the entity's `id`, an epoch's as decimal text. `version` is the
-- `user_version` whose tables `data` describes; an upgrade leaves `data` as it is. `data` is an
-- object keyed by table name: the entity's own row and, for a task, its `task_round`,
-- `blocked_episode`, `request`, `notice`, and `snapshot` rows as arrays in primary-key order and,
-- from version 16 on, its worker's `conversation` as last reported before the archival, an array of
-- one row, or of none when the task was never bound to one. A row is an object of every column by
-- name, each value as the column holds it. `data` is last: the one large column, so reads of the
-- others never cross its overflow pages.
CREATE TABLE IF NOT EXISTS archive (
  entity_type TEXT    NOT NULL CHECK (entity_type IN ('epoch', 'restore', 'task')),
  entity_id   TEXT    NOT NULL,
  version     INTEGER NOT NULL,
  archived_at INTEGER NOT NULL,
  data        TEXT    NOT NULL CHECK (json_type(data) = 'object'),
  PRIMARY KEY (entity_type, entity_id)
) STRICT;

-- A caller reserves its request key before asking Rex to create a worker. Keep the original
-- identity across handoff and the reservation across archival. A missing task can mean the
-- launcher died before binding a pane. Reusing the key must never run the program again.
-- A detached file run with release_on_result releases on successful collection. Its answer
-- and finished notice still belong to the owner until acknowledged.
CREATE TABLE IF NOT EXISTS task_start (
  owner_runtime   TEXT NOT NULL,
  owner_native_id TEXT NOT NULL,
  request_key     TEXT NOT NULL CHECK (length(CAST(request_key AS BLOB)) BETWEEN 1 AND 128),
  task_id         TEXT NOT NULL UNIQUE,
  release_on_result INTEGER NOT NULL DEFAULT 0 CHECK (release_on_result IN (0, 1)),
  PRIMARY KEY (owner_runtime, owner_native_id, request_key)
) STRICT;

-- A named coordinator owns the work and its direct tasks. Each accepted replacement
-- increments generation. Only explicit finish seals the scope against new work.
CREATE TABLE IF NOT EXISTS work_scope (
  id              TEXT PRIMARY KEY,
  goal            TEXT NOT NULL,
  coordinator     TEXT NOT NULL,
  owner_runtime   TEXT NOT NULL,
  owner_native_id TEXT NOT NULL,
  generation      INTEGER NOT NULL DEFAULT 1 CHECK (generation > 0),
  finished_at     INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS work_scope_owner ON work_scope (owner_runtime, owner_native_id);

-- Membership starts at reservation for a launch and survives task archival. A parent
-- attributes a delegation without granting its own owner control over the child.
-- dismissed_at retires only an unregistered reservation, never its deduplication key.
CREATE TABLE IF NOT EXISTS scope_member (
  task_id        TEXT PRIMARY KEY,
  scope_id       TEXT NOT NULL REFERENCES work_scope (id),
  parent_task_id TEXT REFERENCES scope_member (task_id),
  dismissed_at   INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS scope_members ON scope_member (scope_id, parent_task_id);
CREATE INDEX IF NOT EXISTS scope_children ON scope_member (parent_task_id);

-- The latest revision of an item names the coordinator's next action, a trigger to
-- check, or an explicit outcome. Keep prior evidence and the responsible generation.
CREATE TABLE IF NOT EXISTS scope_item (
  scope_id   TEXT NOT NULL REFERENCES work_scope (id),
  item       TEXT NOT NULL,
  revision   INTEGER NOT NULL,
  generation INTEGER NOT NULL,
  state      TEXT NOT NULL CHECK (state IN ('open', 'waiting', 'resolved')),
  detail     TEXT NOT NULL,
  evidence   TEXT,
  PRIMARY KEY (scope_id, item, revision)
) STRICT;

-- A prepared offer freezes dispatch. The recipient must accept from the named local
-- conversation in the verified pane. Keep the receipt after either side ends the offer.
-- incoming records assignments the outgoing coordinator owes to other owners. Those
-- owners retain their rights and no such assignment moves with this scope.
CREATE TABLE IF NOT EXISTS scope_transfer (
  id                TEXT PRIMARY KEY,
  scope_id          TEXT NOT NULL REFERENCES work_scope (id),
  generation        INTEGER NOT NULL,
  from_runtime      TEXT NOT NULL,
  from_native_id    TEXT NOT NULL,
  from_name         TEXT NOT NULL,
  to_runtime        TEXT NOT NULL,
  to_native_id      TEXT NOT NULL,
  to_lineage        TEXT NOT NULL,
  to_name           TEXT NOT NULL,
  context           TEXT NOT NULL,
  incoming          TEXT NOT NULL DEFAULT '[]' CHECK (json_type(incoming) = 'array'),
  state             TEXT NOT NULL DEFAULT 'prepared' CHECK (state IN ('prepared', 'accepted', 'aborted')),
  decided_at        INTEGER,
  CHECK ((state = 'prepared') = (decided_at IS NULL))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS scope_offer ON scope_transfer (scope_id) WHERE state = 'prepared';

-- Test the same fence when a command, the queue or the sender claims work.
CREATE VIEW IF NOT EXISTS frozen_task AS
  SELECT m.task_id FROM scope_member m JOIN scope_transfer x ON x.scope_id = m.scope_id
  WHERE x.state = 'prepared';

-- A notice already sent still needs a receipt from the original conversation.
CREATE TABLE IF NOT EXISTS scope_notice (
  notice_id   TEXT PRIMARY KEY REFERENCES notice (id) ON DELETE CASCADE,
  transfer_id TEXT NOT NULL REFERENCES scope_transfer (id)
) STRICT;

-- The layout host's single-round worker. The route names the executor's immutable
-- binding and paired label. Only the session carrying the socket can change.
-- cursor is the last applied receipt. A note suspends the channel after a disconnect.
-- The conversation and current turn are scoped to that host, never local foreign keys.
CREATE TABLE IF NOT EXISTS remote_task (
  task_id    TEXT PRIMARY KEY REFERENCES task (id) ON DELETE CASCADE,
  route      TEXT NOT NULL CHECK (json_type(route) = 'object'),
  cursor     INTEGER NOT NULL DEFAULT 0 CHECK (cursor >= 0),
  note       TEXT,
  native_id  TEXT,
  turn       TEXT
) STRICT;

-- Executor's immutable launch claim, including the two Rex instances, operation,
-- process birth, local block, directory, revision and program. No argv or transcript.
-- Only unfinished claims are observed. An operation survives result collection.
CREATE TABLE IF NOT EXISTS remote_execution (
  operation TEXT PRIMARY KEY,
  task_id   TEXT NOT NULL UNIQUE,
  lineage   TEXT NOT NULL,
  binding   TEXT NOT NULL CHECK (json_type(binding) = 'object'),
  file      TEXT,
  ended_at  INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS remote_execution_open
  ON remote_execution (lineage) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS remote_execution_file
  ON remote_execution (file) WHERE ended_at IS NULL;

-- Ordered executor evidence. The terminal event and ended_at commit together.
CREATE TABLE IF NOT EXISTS remote_receipt (
  operation TEXT NOT NULL REFERENCES remote_execution (operation),
  sequence  INTEGER NOT NULL CHECK (sequence > 0),
  event     TEXT NOT NULL CHECK (json_valid(event)),
  PRIMARY KEY (operation, sequence)
) STRICT, WITHOUT ROWID;

-- 'rexu' in ASCII, which Store::open checks before it uses a database.
PRAGMA application_id = 0x72657875;
PRAGMA user_version = 18;
