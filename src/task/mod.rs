mod acknowledge;
mod blocked;
mod caller;
mod cleanup;
mod control;
mod evidence;
mod follow;
mod gone;
mod handoff;
pub(crate) mod locks;
mod notice;
mod outcome;
mod output;
mod queue;
mod register;
pub(crate) mod remote;
mod request;
pub(crate) mod scope;
mod snapshot;
mod start;
#[cfg(test)]
pub(crate) mod tests;
mod wait;
mod watch;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::runtime::{InputRequest, Runtime, Tracker};
use crate::store::Store;

use caller::{caller, owned};
use output::shown;

pub use acknowledge::{abandon, ack, protect, release};
pub use blocked::{EndReason, end_blocked_episodes};
pub use cleanup::{
    close_unfocused, held, hold, keep, occupant_changed, protect_moved, release_held,
    retired_workers,
};
pub use control::{answer, cancel};
pub use evidence::{is_run, is_worker};
pub use follow::Follow;
pub use gone::{block_gone, end_left_to_server};
pub use handoff::handoff;
pub use notice::{orphaned_sends, undelivered};
pub use register::{MESSAGE_LIMIT, NewTask, add, next, refuse_too_large, send};
pub use snapshot::sweep as sweep_snapshots;
pub use start::{Launch, Remote, lookup, start, worker};
pub use wait::{Returned, WaitMode, wait};

pub const VERSION: u32 = 1;
const LIST_VERSION: u32 = 2;
static CURRENT_ROUND: LazyLock<String> = LazyLock::new(|| {
    format!(
        "COALESCE(
           (SELECT r.round FROM task_round r WHERE r.task_id = t.id AND {OPEN}),
           (SELECT MAX(r.round) FROM task_round r WHERE r.task_id = t.id AND r.state != 'dropped'))"
    )
});
const OPEN: &str = "r.state IN ('running', 'blocked')";

const COLUMNS: &str = "t.id, t.title, r.round, r.state, t.result_file IS NULL, t.keep_pane,
  l.live_id, r.result_ref, r.note, r.finished_at, r.acked_at, t.pane_state, t.pane_closed_at,
  CASE WHEN EXISTS (SELECT 1 FROM block WHERE lineage = t.worker_lineage AND missing_since IS NOT NULL)
       THEN 'the pane is missing and may return through Undo' ELSE t.pane_note END,
  t.released_at, q.id, q.state, q.note, e.started_at, e.kind, e.message, e.id,
  e.input_request,
  CASE WHEN r.turn_start IS NOT NULL THEN
    (SELECT a.round FROM task_round a WHERE a.task_id = t.id AND a.turn_start IS NOT NULL
     ORDER BY a.turn_start DESC LIMIT 1) END AS latest_turn_round";

static ROUND_REQUEST: LazyLock<String> = LazyLock::new(|| {
    format!(
        "LEFT JOIN request q ON q.task_id = r.task_id AND q.round = r.round
         LEFT JOIN blocked_episode e ON e.task_id = r.task_id AND {}",
        blocked::OPEN_EPISODE
    )
});

const LIVE_WORKER: &str = "LEFT JOIN live l ON l.instance_id = ?1 AND l.lineage = t.worker_lineage
  AND t.pane_state != 'closed'";

#[derive(Default)]
pub struct Interest {
    pub files: HashSet<PathBuf>,
    pub pids: HashSet<i64>,
}

#[derive(Serialize)]
struct Task {
    id: String,
    title: String,
    round: i64,
    latest_turn_round: Option<i64>,
    state: String,
    mode: &'static str,
    keep_pane: bool,
    worker: Option<String>,
    result_ref: Option<String>,
    note: Option<String>,
    finished_at: Option<i64>,
    acked_at: Option<i64>,
    released_at: Option<i64>,
    unread: Option<usize>,
    queued: Vec<i64>,
    blocked: Option<Blocked>,
    worker_blocked: Option<Blocked>,
    request: Option<Request>,
    pane: Pane,
    snapshot: snapshot::Snapshots,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote: Option<Value>,
}

#[derive(Clone, Serialize)]
struct Blocked {
    id: String,
    kind: Option<String>,
    message: Option<String>,
    started_at: i64,
    input_request: Option<InputRequest>,
}

#[derive(Serialize)]
struct Request {
    id: String,
    state: String,
    note: Option<String>,
}

#[derive(Serialize)]
struct Pane {
    state: String,
    closed_at: Option<i64>,
    note: Option<String>,
}

impl Task {
    fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        let interactive: bool = row.get(4)?;
        let state: String = row.get(3)?;
        let worker_blocked = row
            .get::<_, Option<i64>>(18)?
            .map(|started_at| -> rusqlite::Result<Blocked> {
                Ok(Blocked {
                    id: row.get(21)?,
                    kind: row.get(19)?,
                    message: row.get(20)?,
                    started_at,
                    input_request: blocked::recorded(row, 22)?,
                })
            })
            .transpose()?;
        Ok(Self {
            id: row.get(0)?,
            title: row.get(1)?,
            round: row.get(2)?,
            latest_turn_round: row.get("latest_turn_round")?,
            // An open round is blocked exactly while its task's worker is.
            blocked: worker_blocked.clone().filter(|_| state == "blocked"),
            worker_blocked,
            state,
            mode: if interactive {
                "interactive"
            } else {
                "non_interactive"
            },
            keep_pane: row.get(5)?,
            worker: row.get(6)?,
            result_ref: row.get(7)?,
            note: row.get(8)?,
            finished_at: row.get(9)?,
            acked_at: row.get(10)?,
            released_at: row.get(14)?,
            unread: None,
            queued: Vec::new(),
            request: row
                .get::<_, Option<String>>(15)?
                .map(|id| -> rusqlite::Result<Request> {
                    Ok(Request {
                        id,
                        state: row.get(16)?,
                        note: row.get(17)?,
                    })
                })
                .transpose()?,
            pane: Pane {
                state: row.get(11)?,
                closed_at: row.get(12)?,
                note: row.get(13)?,
            },
            snapshot: snapshot::Snapshots::default(),
            remote: None,
        })
    }
}

fn unread(conn: &Connection, state_dir: &Path, id: &str) -> Result<Option<usize>> {
    Ok(turns(conn, state_dir, id)?.map(|turns| turns.unread()))
}

/// The worker's turns after the task's position, read whole, while the task is interactive and not
/// released and its record can still be read as it was.
fn turns(conn: &Connection, state_dir: &Path, id: &str) -> Result<Option<Tracker>> {
    let found: Option<(Runtime, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT t.worker_runtime, t.worker_native_id, c.transcript, t.position FROM task t
             JOIN conversation c ON c.runtime = t.worker_runtime AND c.native_id = t.worker_native_id
             WHERE t.id = ?1 AND t.result_file IS NULL AND t.released_at IS NULL",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((runtime, native_id, transcript, position)) = found else {
        return Ok(None);
    };
    let Some(path) = runtime.record(state_dir, &native_id, transcript.as_deref()) else {
        return Ok(None);
    };
    let position = u64::try_from(position)?;
    let taken = evidence::taken(conn, id)?;
    let mut tracker = Tracker::new(runtime, &path, position, taken, None);
    if let Err(e) = evidence::update(conn, id, runtime, &mut tracker) {
        log::debug!("task {id}: the worker's record could not be read: {e:#}");
        return Ok(None);
    }
    Ok((!tracker.replaced()).then_some(tracker))
}

pub fn list(state_dir: &Path) -> Result<Value> {
    let store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let mut tasks: Vec<Task> = store
        .conn()
        .prepare(&format!(
            "SELECT {COLUMNS} FROM task t JOIN task_round r ON r.task_id = t.id {LIVE_WORKER}
             {request}
             WHERE t.owner_runtime = ?2 AND t.owner_native_id = ?3 AND r.round = {current}
             ORDER BY t.created_at",
            request = *ROUND_REQUEST,
            current = *CURRENT_ROUND
        ))?
        .query_map(
            params![caller.instance, caller.runtime.as_str(), caller.native_id],
            Task::from_row,
        )?
        .collect::<rusqlite::Result<_>>()?;
    for task in &mut tasks {
        task.remote = remote::describe(store.conn(), &task.id)?;
        task.unread = unread(store.conn(), store.dir(), &task.id)?;
        task.queued = queue::rounds(store.conn(), &task.id)?;
        task.snapshot = snapshot::shown(store.conn(), store.dir(), &task.id, task.round)?;
    }
    let notices = notice::undelivered(store.conn(), Some((caller.runtime, &caller.native_id)))?;
    Ok(json!({ "version": LIST_VERSION, "tasks": tasks, "undelivered_notices": notices }))
}

pub fn show(state_dir: &Path, id: &str, round: Option<i64>) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    owned(store.conn(), id, &caller)?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, round)
}

pub(crate) fn distinct_ids(ids: &[String]) -> Result<()> {
    let mut unique = HashSet::new();
    for id in ids {
        ensure!(unique.insert(id), "task {id} was given twice");
    }
    Ok(())
}

fn round_state(conn: &Connection, id: &str, round: Option<i64>) -> Result<(i64, String)> {
    conn.query_row(
        &format!(
            "SELECT r.round, r.state FROM task t JOIN task_round r ON r.task_id = t.id
             WHERE t.id = ?1 AND r.round = COALESCE(?2, {current})",
            current = *CURRENT_ROUND
        ),
        params![id, round],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .with_context(|| format!("task {id} has no round {}", round.unwrap_or_default()))
}

fn finished(state: &str) -> bool {
    !matches!(state, "queued" | "running" | "blocked")
}

fn latest_finished(conn: &Connection, id: &str) -> Result<i64> {
    let (round, state) = round_state(conn, id, None)?;
    if !finished(&state) {
        bail!("task {id} is {state}; wait until the round has finished");
    }
    Ok(round)
}

pub fn unacknowledged(conn: &Connection, runtime: Runtime, native_id: &str) -> Result<Vec<String>> {
    Ok(conn
        .prepare(
            "SELECT t.id, t.title, r.round, r.state FROM task t JOIN task_round r ON r.task_id = t.id
             WHERE t.owner_runtime = ?1 AND t.owner_native_id = ?2 AND r.acked_at IS NULL
             ORDER BY t.created_at, r.round",
        )?
        .query_map(params![runtime.as_str(), native_id], |row| {
            Ok(format!(
                "{} \"{}\": round {} is {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}
