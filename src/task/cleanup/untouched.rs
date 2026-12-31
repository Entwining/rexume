use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;

use super::super::CURRENT_ROUND;
use crate::runtime::{Runtime, Tracker};

pub(super) struct Candidate {
    pub worker: String,
    pub binding: Option<String>,
    pub status_at: Option<i64>,
}

pub(super) enum Untouched {
    Yes(Candidate),
    No(String),
    Unreadable(String),
}

pub(super) fn untouched(conn: &Connection, state_dir: &Path, id: &str) -> Result<Untouched> {
    let no = |reason: &str| Ok(Untouched::No(reason.to_owned()));
    // An undated pre-v3 round falls back to the task's instance, which may keep an extra pane.
    let mut statement = conn.prepare_cached(&format!(
        "SELECT t.worker_lineage, t.result_file IS NULL AS interactive, t.position,
                t.worker_runtime, t.worker_native_id, r.finished_at, r.finished_status_at,
                r.finished_binding_id, b.instance_id, b.last_exit, b.status, b.status_at,
                b.instance_id != COALESCE(r.finished_instance_id, t.worker_instance_id, b.instance_id) AS restored,
                b.fg_changes IS NOT r.finished_fg_changes AS changed,
                c.native_id IS NOT NULL AS original, c.transcript
         FROM task t JOIN task_round r ON r.task_id = t.id
         LEFT JOIN block b ON b.lineage = t.worker_lineage
         LEFT JOIN occupant o ON o.block_lineage = b.lineage AND o.instance_id = b.instance_id
           AND o.binding_id = r.finished_binding_id AND o.runtime = t.worker_runtime
           AND o.native_id = t.worker_native_id AND o.pid = b.fg_pid
           AND NOT EXISTS (SELECT 1 FROM codex_side s WHERE s.binding_id = o.binding_id)
           AND (b.fg_start IS NULL OR b.fg_start = o.pid_start)
         LEFT JOIN conversation c ON c.runtime = o.runtime AND c.native_id = o.native_id
         WHERE t.id = ?1 AND r.round = {current}",
        current = *CURRENT_ROUND
    ))?;
    let mut rows = statement.query([id])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    if row.get::<_, Option<i64>>("finished_at")?.is_none() {
        return no("the task has no result");
    }
    if row.get::<_, Option<String>>("instance_id")?.is_none() {
        return no("the worker's pane is not recorded");
    }
    if row.get("restored")? {
        return no("the worker's pane was restored after its result");
    }
    let worker = row.get("worker_lineage")?;
    // Rex starts nothing else in a terminal after its program exits.
    if !row.get::<_, bool>("interactive")? {
        if row.get::<_, Option<i64>>("last_exit")?.is_none() {
            return no("the worker's pane does not show its run's exit");
        }
        return Ok(Untouched::Yes(Candidate {
            worker,
            binding: None,
            status_at: None,
        }));
    }
    if row.get("changed")? {
        return no("another program ran in the worker's pane after its result");
    }
    let status_at = row.get("finished_status_at")?;
    let status: Option<String> = row.get("status")?;
    if let Err(reason) = idle_since(status.as_deref(), row.get("status_at")?, status_at) {
        return no(reason);
    }
    let Some(runtime) = row.get::<_, Option<Runtime>>("worker_runtime")? else {
        return no("the worker's conversation is not recorded");
    };
    let binding = row.get::<_, Option<String>>("finished_binding_id")?;
    if binding.is_none() {
        return no("the worker's execution was not identified when the round ended");
    }
    if !row.get::<_, bool>("original")? {
        return no("the pane no longer shows the worker's original execution");
    }
    let native_id: String = row.get("worker_native_id")?;
    let transcript: Option<String> = row.get("transcript")?;
    let position: i64 = row.get("position")?;
    drop(rows);
    let Some(record) = runtime.record(state_dir, &native_id, transcript.as_deref()) else {
        return no("there is no record to check for later activity");
    };
    match Tracker::unused_since(runtime, &record, u64::try_from(position)?) {
        Ok(true) => Ok(Untouched::Yes(Candidate {
            worker,
            binding,
            status_at,
        })),
        Ok(false) => no("the record does not establish that the worker stayed idle"),
        Err(e) => Ok(Untouched::Unreadable(format!("{e:#}"))),
    }
}

/// Claude Code reports `done` after its Stop hooks, which can be after the round took the turn.
pub(super) fn idle_since(
    state: Option<&str>,
    at: Option<i64>,
    finished: Option<i64>,
) -> Result<(), &'static str> {
    match state {
        Some("working" | "blocked") => Err("the worker is still working after its result"),
        _ if at == finished => Ok(()),
        Some("done") => Ok(()),
        _ => Err("the worker's status changed after its result"),
    }
}
