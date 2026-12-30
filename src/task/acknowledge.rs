use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use super::blocked::{self, EndReason, OPEN_EPISODE};
use super::queue::Queued;
use super::{
    caller, finished, latest_finished, notice, outcome, owned, round_state, shown, snapshot, turns,
};
use crate::runtime::{Resolution, Runtime, Tracker, Turn, control};
use crate::store::{Store, now_ms};

pub fn abandon(state_dir: &Path, id: &str, round: Option<i64>) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let tx = store.write()?;
    owned(&tx, id, &caller)?;
    let round = abandon_round(&tx, id, round)?;
    tx.commit()?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, Some(round))
}

pub(super) fn abandon_round(tx: &Transaction, id: &str, round: Option<i64>) -> Result<i64> {
    super::remote::local_only(tx, id)?;
    let (round, state) = round_state(tx, id, round)?;
    if finished(&state) {
        bail!("task {id} round {round} has already finished as {state}");
    }
    let (state, note) = if state == "queued" {
        ("dropped", "the owner abandoned the round before it started")
    } else {
        ("abandoned", "the owner abandoned the round")
    };
    outcome::finish(tx, id, round, state, None, Some(note), Queued::Start)?;
    acknowledge(tx, id, round, "taken by task abandon")?;
    Ok(round)
}

pub fn ack(state_dir: &Path, id: &str, round: Option<i64>) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let tx = store.write()?;
    owned(&tx, id, &caller)?;
    let (round, state) = round_state(&tx, id, round)?;
    if !finished(&state) {
        bail!("task {id} is {state}; ack it once the round has finished");
    }
    acknowledge(&tx, id, round, "taken by task ack")?;
    tx.commit()?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, Some(round))
}

pub fn protect(state_dir: &Path, id: &str) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let owner = caller(&store)?;
    let tx = store.write()?;
    owned(&tx, id, &owner)?;
    let changed = tx.execute(
        "UPDATE task SET keep_pane = 1 WHERE id = ?1 AND pane_state = 'open'",
        [id],
    )?;
    if changed == 0 {
        bail!("cannot protect task {id} unless its pane is open");
    }
    tx.commit()?;
    shown(store.conn(), store.dir(), &owner.instance, id, None)
}

pub(super) fn settled_controls(conn: &Connection, dir: &Path, task: &str) -> Result<()> {
    let worker: Option<(Runtime, String)> = conn.query_row(
        "SELECT t.worker_runtime, t.worker_native_id FROM task t JOIN scope_member m ON m.task_id = t.id
         WHERE t.id = ?1 AND t.worker_runtime IS NOT NULL AND t.result_file IS NULL
           AND t.released_at IS NULL",
        [task], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    if let Some((runtime, native_id)) = worker
        && let Some(operation) = control::unsettled(&runtime.control_dir(dir, &native_id))?
    {
        bail!("task {task} has an unsettled control: {operation}");
    }
    Ok(())
}

pub(super) fn can_release(
    conn: &Connection,
    task: &str,
    record: Option<&Tracker>,
    explicit: bool,
) -> Result<()> {
    // A closed pane can leave its last turn open forever. A cancelled turn can leave a
    // sent request without a receipt. Only task release can retire those records as-is.
    let active = record
        .is_some_and(|r| matches!(r.turn(), Turn::Open { .. }) || r.pending_request().is_some());
    let reason: Option<String> = conn.query_row(
        &format!("SELECT CASE
          WHEN EXISTS (SELECT 1 FROM scope_member m LEFT JOIN task child ON child.id = m.task_id
                       WHERE m.parent_task_id = t.id AND m.dismissed_at IS NULL AND (child.released_at IS NULL OR EXISTS
                         (SELECT 1 FROM task_round WHERE task_id = child.id AND acked_at IS NULL)))
            OR EXISTS (SELECT 1 FROM task child WHERE child.owner_runtime = t.worker_runtime
                       AND child.owner_native_id = t.worker_native_id AND child.released_at IS NULL
                       AND EXISTS (SELECT 1 FROM scope_member m WHERE m.task_id IN (t.id, child.id)))
            OR EXISTS (SELECT 1 FROM work_scope s WHERE s.owner_runtime = t.worker_runtime
                       AND s.owner_native_id = t.worker_native_id AND s.finished_at IS NULL)
            THEN 'its worker still owns outstanding work'
          WHEN NOT EXISTS (SELECT 1 FROM scope_member m WHERE m.task_id = t.id) THEN NULL
          WHEN ?2 AND (NOT ?3 OR t.pane_state != 'closed') THEN 'the worker is still active'
          WHEN t.result_file IS NOT NULL AND t.pane_state != 'closed'
            AND EXISTS (SELECT 1 FROM task_round r WHERE r.task_id = t.id AND r.state = 'abandoned')
            AND NOT EXISTS (SELECT 1 FROM block b WHERE b.lineage = t.worker_lineage
                            AND (b.instance_id != t.worker_instance_id OR
                                 (b.last_exit IS NOT NULL AND (b.fg_pid IS NULL OR b.fg_pid IS NOT t.worker_pid))))
            THEN 'the abandoned run has not exited'
          WHEN EXISTS (SELECT 1 FROM blocked_episode e WHERE e.task_id = t.id AND {OPEN_EPISODE})
            THEN 'the worker is blocked'
          WHEN EXISTS (SELECT 1 FROM request q JOIN task_round r ON r.task_id = q.task_id AND r.round = q.round
                       WHERE q.task_id = t.id AND q.state NOT IN ('delivered','superseded')
                         AND NOT (?3 AND r.finished_at IS NOT NULL AND q.state IN ('sent','accepted')))
            THEN 'a request is unsettled'
          WHEN EXISTS (SELECT 1 FROM notice WHERE task_id = t.id AND state = 'sending')
            THEN 'a notice is being sent'
         END FROM task t
         WHERE t.id = ?1 AND t.released_at IS NULL"),
        params![task, active, explicit], |r| r.get::<_, Option<String>>(0),
    ).optional()?.flatten();
    if let Some(reason) = reason {
        bail!("cannot release task {task}: {reason}");
    }
    Ok(())
}

pub fn release(state_dir: &Path, ids: &[String]) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let mut workers = Vec::with_capacity(ids.len());
    for id in ids {
        owned(store.conn(), id, &caller)?;
        settled_controls(store.conn(), store.dir(), id)?;
        workers.push((id.as_str(), turns(store.conn(), store.dir(), id)?));
    }
    release_workers(&mut store, workers)?;
    for id in ids {
        snapshot::after(&mut store, id)?;
    }
    if let [id] = ids {
        return shown(store.conn(), store.dir(), &caller.instance, id, None);
    }
    Ok(serde_json::json!({"version": super::VERSION, "released": ids}))
}

fn release_workers(store: &mut Store, mut workers: Vec<(&str, Option<Tracker>)>) -> Result<()> {
    // Catch turns appended while later workers' records were being read.
    if let Some((_, earlier)) = workers.split_last_mut() {
        for (id, record) in earlier {
            if let Some(record) = record {
                record.update()?;
                if record.replaced() {
                    bail!("task {id} changed records during release; check it again");
                }
            }
        }
    }
    let tx = store.write()?;
    for (id, record) in &workers {
        latest_finished(&tx, id)?;
        if let Some(count @ 1..) = record.as_ref().map(Tracker::unread) {
            bail!("task {id} has unread turns ({count}); take them with `task next` first");
        }
        if workers.len() > 1 {
            notice::check_batch_release(&tx, id)?;
        }
        can_release(&tx, id, record.as_ref(), true)?;
    }
    for (id, record) in workers {
        release_task(&tx, id, record.as_ref().map_or(&[], Tracker::resolutions))?;
    }
    tx.commit()?;
    Ok(())
}

/// `resolutions`: how requests ended by the worker's record, which nothing reads after the release.
pub(super) fn release_task(tx: &Transaction, id: &str, resolutions: &[Resolution]) -> Result<()> {
    let now = now_ms();
    blocked::respond(tx, id, resolutions)?;
    tx.execute(
        "UPDATE task SET released_at = COALESCE(released_at, ?1) WHERE id = ?2",
        params![now, id],
    )?;
    let by = "taken by task release";
    acknowledge_all(tx, id, by)?;
    blocked::end(tx, id, now, EndReason::TaskReleased)?;
    notice::supersede_unread(tx, id, by, now)
}

pub(super) fn acknowledge(tx: &Transaction, id: &str, round: i64, by: &str) -> Result<()> {
    let now = now_ms();
    tx.execute(
        "UPDATE task_round SET acked_at = COALESCE(acked_at, ?1) WHERE task_id = ?2 AND round = ?3",
        params![now, id, round],
    )?;
    notice::supersede_finished(tx, id, round, by, now)?;
    Ok(())
}

pub(super) fn acknowledge_all(tx: &Transaction, id: &str, by: &str) -> Result<()> {
    let rounds: Vec<i64> = tx
        .prepare("SELECT round FROM task_round WHERE task_id = ?1 AND acked_at IS NULL")?
        .query_map(params![id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for round in rounds {
        acknowledge(tx, id, round, by)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
