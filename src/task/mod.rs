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
use serde_json::Value;

use crate::runtime::{Runtime, Tracker};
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
pub use notice::{ended_block, orphaned_sends, undelivered};
pub use output::list;
pub use register::{MESSAGE_LIMIT, NewTask, add, next, refuse_too_large, send};
pub use snapshot::sweep as sweep_snapshots;
pub use start::{Launch, Remote, lookup, start, worker};
pub use wait::{Returned, WaitMode, wait};

pub const VERSION: u32 = 1;
static CURRENT_ROUND: LazyLock<String> = LazyLock::new(|| {
    format!(
        "COALESCE(
           (SELECT r.round FROM task_round r WHERE r.task_id = t.id AND {OPEN}),
           (SELECT MAX(r.round) FROM task_round r WHERE r.task_id = t.id AND r.state != 'dropped'))"
    )
});
const OPEN: &str = "r.state IN ('running', 'blocked')";

#[derive(Default)]
pub struct Interest {
    pub files: HashSet<PathBuf>,
    pub pids: HashSet<i64>,
}

fn rows(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Value>> {
    Ok(conn
        .prepare(sql)?
        .query_map(args, |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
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
