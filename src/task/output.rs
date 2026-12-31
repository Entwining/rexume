use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    CURRENT_ROUND, OPEN, VERSION, blocked, caller, notice, queue, remote, snapshot, turns, unread,
};
use crate::runtime::{InputRequest, Runtime};
use crate::store::Store;

const LIST_VERSION: u32 = 2;

const COLUMNS: &str = "e.input_request, t.id, t.title, r.round, r.state,
  t.result_file IS NULL AS interactive, t.keep_pane, l.live_id, r.result_ref, r.note,
  r.finished_at, r.acked_at, t.released_at, t.worktree, t.worktree_note,
  CASE WHEN r.turn_start IS NOT NULL THEN
    (SELECT a.round FROM task_round a WHERE a.task_id = t.id AND a.turn_start IS NOT NULL
     ORDER BY a.turn_start DESC LIMIT 1) END AS latest_turn_round,
  (SELECT json_group_object(s.side, json_object(
       'tree', s.tree, 'note', s.note, 'created_at', s.created_at))
   FROM snapshot s WHERE s.task_id = t.id AND s.round = r.round) AS snapshots,
  CASE WHEN e.id IS NOT NULL THEN json_object(
    'id', e.id, 'kind', e.kind, 'message', e.message, 'started_at', e.started_at) END AS episode,
  CASE WHEN e.id IS NOT NULL THEN EXISTS (
    SELECT 1 FROM occupant w JOIN codex_side s USING (binding_id)
    WHERE w.block_lineage = l.lineage AND w.instance_id = l.instance_id) END AS shared_pane,
  CASE WHEN q.id IS NOT NULL THEN
    json_object('id', q.id, 'state', q.state, 'note', q.note) END AS request,
  json_object('state', t.pane_state, 'closed_at', t.pane_closed_at, 'note',
    CASE WHEN EXISTS (SELECT 1 FROM block WHERE lineage = t.worker_lineage AND missing_since IS NOT NULL)
         THEN 'the pane is missing and may return through Undo' ELSE t.pane_note END) AS pane";

static TASK_FROM: LazyLock<String> = LazyLock::new(|| {
    format!(
        "FROM task t JOIN task_round r ON r.task_id = t.id
         LEFT JOIN live l ON l.instance_id = ?1 AND l.lineage = t.worker_lineage AND t.pane_state != 'closed'
         LEFT JOIN request q ON q.task_id = r.task_id AND q.round = r.round
         LEFT JOIN blocked_episode e ON e.task_id = r.task_id AND {}",
        blocked::OPEN_EPISODE
    )
});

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
    blocked: Option<Value>,
    worker_blocked: Option<Value>,
    request: Value,
    pane: Value,
    snapshot: snapshot::Snapshots,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unacknowledged_rounds: Option<Value>,
}

impl Task {
    fn from_row(row: &rusqlite::Row, dir: &Path) -> rusqlite::Result<Self> {
        let id: String = row.get("id")?;
        let state: String = row.get("state")?;
        let mut worker_blocked: Option<Value> = row.get("episode")?;
        if let Some(episode) = &mut worker_blocked {
            episode["input_request"] = json!(blocked::recorded::<InputRequest>(row, 0)?);
            if row.get::<_, bool>("shared_pane")? {
                episode["pane_warning"] = json!(
                    "Codex reported a side chat in this pane. Send keys only if you can tell the dialog belongs to the worker."
                );
            }
        }
        Ok(Self {
            snapshot: snapshot::shown(row, dir, &id)?,
            id,
            title: row.get("title")?,
            round: row.get("round")?,
            latest_turn_round: row.get("latest_turn_round")?,
            blocked: worker_blocked
                .as_ref()
                .filter(|_| state == "blocked")
                .cloned(),
            worker_blocked,
            state,
            mode: if row.get("interactive")? {
                "interactive"
            } else {
                "non_interactive"
            },
            keep_pane: row.get("keep_pane")?,
            worker: row.get("live_id")?,
            result_ref: row.get("result_ref")?,
            note: row.get("note")?,
            finished_at: row.get("finished_at")?,
            acked_at: row.get("acked_at")?,
            released_at: row.get("released_at")?,
            unread: None,
            queued: Vec::new(),
            request: row.get("request")?,
            pane: row.get("pane")?,
            remote: None,
            unacknowledged_rounds: row.get("unacknowledged_rounds")?,
        })
    }

    fn details(&mut self, conn: &Connection) -> Result<()> {
        self.remote = remote::describe(conn, &self.id)?;
        self.queued = queue::rounds(conn, &self.id)?;
        Ok(())
    }
}

pub fn list(state_dir: &Path, id: Option<&str>) -> Result<Value> {
    let store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let owner = (caller.runtime, caller.native_id.as_str(), id);
    list_for(&store, &caller.instance, owner)
}

pub(super) fn list_for(
    store: &Store,
    instance: &str,
    selection: (Runtime, &str, Option<&str>),
) -> Result<Value> {
    let (runtime, owner, id) = selection;
    let conn = store.conn();
    let version = store.data_version()?;
    let tx = conn.unchecked_transaction()?;
    let filter = if id.is_some() { "AND t.id = ?4" } else { "" };
    let mut tasks: Vec<Task> = tx
        .prepare(&format!(
            "SELECT {COLUMNS},
               (SELECT json_group_array(json_object('round', z.round, 'state', z.state) ORDER BY z.round)
                FROM task_round z WHERE z.task_id = t.id AND z.finished_at IS NOT NULL
                  AND z.acked_at IS NULL) AS unacknowledged_rounds
             {task}
             WHERE t.owner_runtime = ?2 AND t.owner_native_id = ?3 AND r.round = {current}
             {filter} ORDER BY t.created_at",
            task = *TASK_FROM,
            current = *CURRENT_ROUND
        ))?
        .query_map(
            params_from_iter([instance, runtime.as_str(), owner].into_iter().chain(id)),
            |row| Task::from_row(row, store.dir()),
        )?
        .collect::<rusqlite::Result<_>>()?;
    for task in &mut tasks {
        task.details(&tx)?;
    }
    let notices = notice::undelivered(&tx, Some(selection))?;
    tx.commit()?;
    // Read files outside the transaction. A handoff can commit while we do.
    for task in &mut tasks {
        if task.released_at.is_none() && task.mode == "interactive" {
            task.unread = unread(conn, store.dir(), &task.id)?;
        }
    }
    if store.data_version()? != version {
        let tx = conn.unchecked_transaction()?;
        let mut owned = tx.prepare(
            "SELECT 1 FROM task WHERE id = ?1 AND owner_runtime = ?2 AND owner_native_id = ?3",
        )?;
        for task in &tasks {
            ensure!(
                owned.exists(params![task.id, runtime.as_str(), owner])?,
                "the task list changed ownership"
            );
        }
    }
    Ok(json!({ "version": LIST_VERSION, "tasks": tasks, "undelivered_notices": notices }))
}

#[derive(Serialize)]
struct Shown {
    version: u32,
    #[serde(flatten)]
    task: Task,
    result: Option<String>,
    worker_conversation: Value,
    round_created_at: i64,
    worker_status: Value,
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
                "SELECT {COLUMNS}, r.result, r.created_at, NULL AS unacknowledged_rounds,
                   CASE WHEN t.worker_runtime IS NOT NULL THEN
                     json_object('runtime', t.worker_runtime, 'native_id', t.worker_native_id) END AS worker_conversation,
                   CASE WHEN b.status IS NOT NULL THEN
                     json_object('state', b.status, 'updated_at', b.status_at) END AS worker_status
                 {task}
                 LEFT JOIN occupant o ON o.block_lineage = l.lineage AND o.instance_id = l.instance_id
                   AND o.runtime = t.worker_runtime AND o.native_id = t.worker_native_id
                 LEFT JOIN block b ON b.lineage = o.block_lineage AND b.instance_id = o.instance_id
                   AND b.fg_pid = o.pid AND b.missing_since IS NULL
                   AND (b.fg_start IS NULL OR o.pid_start IS NULL OR b.fg_start = o.pid_start)
                   AND ((b.status_pid = o.pid AND (o.pid_name IS NULL OR b.status_name = o.pid_name))
                        OR b.status_pid = o.agent_pid)
                   AND b.status_at >= COALESCE(o.bound_at, o.reported_at) AND {OPEN}
                   AND (t.result_file IS NULL OR
                     (b.instance_id = t.worker_instance_id AND b.status_pid = t.worker_pid))
                 WHERE t.id = ?2
                   AND r.round = COALESCE(?3, {current})",
                task = *TASK_FROM,
                current = *CURRENT_ROUND
            ),
            params![instance, id, round],
            |row| {
                Ok(Shown {
                    version: VERSION,
                    task: Task::from_row(row, state_dir)?,
                    result: row.get("result")?,
                    worker_conversation: row.get("worker_conversation")?,
                    round_created_at: row.get("created_at")?,
                    worker_status: row.get("worker_status")?,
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
    found.task.details(conn)?;
    if let Some(remote) = &found.task.remote {
        found.open_turn = remote["turn"].as_str().map(str::to_owned);
    }
    Ok(serde_json::to_value(found)?)
}
