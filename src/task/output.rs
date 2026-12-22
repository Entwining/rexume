use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use super::{
    COLUMNS, CURRENT_ROUND, LIVE_WORKER, OPEN, ROUND_REQUEST, Task, VERSION, queue, snapshot, turns,
};

#[derive(Serialize)]
struct WorkerConversation {
    runtime: String,
    native_id: String,
}

#[derive(Serialize)]
struct WorkerStatus {
    state: String,
    updated_at: i64,
}

#[derive(Serialize)]
struct Shown {
    version: u32,
    #[serde(flatten)]
    task: Task,
    result: Option<String>,
    worker_conversation: Option<WorkerConversation>,
    round_created_at: i64,
    worker_status: Option<WorkerStatus>,
    open_turn: Option<String>,
}

pub(super) fn shown(
    conn: &Connection,
    state_dir: &Path,
    instance: &str,
    id: &str,
    round: Option<i64>,
) -> Result<Value> {
    let mut found = conn
        .query_row(
            &format!(
                "SELECT {COLUMNS}, r.result, t.worker_runtime, t.worker_native_id, r.created_at,
                   b.status, b.status_at
                 FROM task t JOIN task_round r ON r.task_id = t.id
                 {LIVE_WORKER} {request}
                 LEFT JOIN occupant o ON o.block_lineage = l.lineage AND o.instance_id = l.instance_id
                   AND o.runtime = t.worker_runtime AND o.native_id = t.worker_native_id
                 LEFT JOIN block b ON b.lineage = o.block_lineage AND b.instance_id = o.instance_id
                   AND b.fg_pid = o.pid
                   AND ((b.status_pid = o.pid AND (o.pid_name IS NULL OR b.status_name = o.pid_name))
                        OR b.status_pid = o.agent_pid)
                   AND b.status_at >= o.reported_at AND {OPEN}
                   AND (t.result_file IS NULL OR
                     (b.instance_id = t.worker_instance_id AND b.status_pid = t.worker_pid))
                 WHERE t.id = ?2
                   AND r.round = COALESCE(?3, {current})",
                request = *ROUND_REQUEST,
                current = *CURRENT_ROUND
            ),
            params![instance, id, round],
            |row| {
                Ok(Shown {
                    version: VERSION,
                    task: Task::from_row(row)?,
                    result: row.get(23)?,
                    worker_conversation: match row.get(24)? {
                        Some(runtime) => Some(WorkerConversation {
                            runtime,
                            native_id: row.get(25)?,
                        }),
                        None => None,
                    },
                    round_created_at: row.get(26)?,
                    worker_status: match row.get(27)? {
                        Some(state) => Some(WorkerStatus {
                            state,
                            updated_at: row.get(28)?,
                        }),
                        None => None,
                    },
                    open_turn: None,
                })
            },
        )
        .optional()?
        .with_context(|| format!("task {id} has no round {}", round.unwrap_or_default()))?;
    if let Some(turns) = turns(conn, state_dir, id)? {
        found.task.unread = Some(turns.unread());
        found.open_turn = turns.open_turn();
    }
    found.task.queued = queue::rounds(conn, id)?;
    found.task.snapshot = snapshot::shown(conn, state_dir, id, found.task.round)?;
    Ok(serde_json::to_value(found)?)
}
