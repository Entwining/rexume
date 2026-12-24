use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::remote::ACTIVE;
use super::{caller, owned};
use crate::runtime::Runtime;
use crate::store::Store;

#[derive(PartialEq)]
pub(super) struct Recipient {
    pub(super) lineage: String,
    pub(super) runtime: Runtime,
    pub(super) native_id: String,
    pid: i64,
}

pub fn handoff(dir: &Path, id: &str, to: &str) -> Result<Value> {
    let mut store = Store::open(dir)?;
    let mut owner = caller(&store)?;
    owned(store.conn(), id, &owner)?;
    super::remote::local_only(store.conn(), id)?;
    let (target, _) = verify(store.conn(), &mut owner, to)?;
    ensure!(
        target.lineage != owner.lineage,
        "pass a different pane to receive task {id}"
    );
    let stale = stale_waiters(store.conn(), id)?;
    let tx = store.write()?;
    clear_waiters(&tx, id, stale)?;
    owned(&tx, id, &owner)?;
    ensure!(
        target == recipient(&tx, &owner.instance, to)?,
        "the conversation in pane {to} changed during handoff"
    );
    transfer(&tx, id, &target)?;
    tx.commit()?;
    Ok(json!({
        "version": 1, "id": id, "to": to,
        "owner": {"runtime": target.runtime.as_str(), "native_id": target.native_id}
    }))
}

pub(super) fn verify(
    conn: &Connection,
    owner: &mut super::caller::Caller,
    to: &str,
) -> Result<(Recipient, Option<String>)> {
    let target = recipient(conn, &owner.instance, to)?;
    let (process, window) = owner.local_pane(to)?;
    ensure!(
        process.pointer("/foreground/pid").and_then(Value::as_i64) == Some(target.pid),
        "pane {to} no longer runs the recorded conversation in the foreground"
    );

    Ok((target, window))
}

pub(super) fn stale_waiters(conn: &Connection, id: &str) -> Result<Vec<(i64, i64)>> {
    // An interrupted wait can leave a PID even on an earlier, finished round.
    let mut waiters = conn
        .prepare(
            "SELECT round, waiter_pid FROM task_round WHERE task_id = ?1 AND waiter_pid IS NOT NULL",
        )?
        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    waiters.retain(|&(_, pid)| !crate::proc::alive(pid));
    Ok(waiters)
}

pub(super) fn clear_waiters(tx: &Transaction, id: &str, stale: Vec<(i64, i64)>) -> Result<()> {
    for (round, pid) in stale {
        tx.execute(
            "UPDATE task_round SET waiter_pid = NULL
                    WHERE task_id = ?1 AND round = ?2 AND waiter_pid = ?3",
            params![id, round, pid],
        )?;
    }
    Ok(())
}

pub(super) fn recipient(conn: &Connection, instance: &str, block: &str) -> Result<Recipient> {
    conn.query_row(
        "SELECT l.lineage, o.runtime, o.native_id, o.pid
         FROM live l JOIN epoch e ON e.id = (SELECT MAX(id) FROM epoch)
         JOIN block b ON b.lineage = l.lineage AND b.instance_id = l.instance_id
         JOIN occupant o ON o.block_lineage = b.lineage AND o.instance_id = b.instance_id
         JOIN conversation c ON c.runtime = o.runtime AND c.native_id = o.native_id
         WHERE l.instance_id = ?1 AND l.live_id = ?2 AND e.instance_id = l.instance_id
           AND e.ended_at IS NULL AND b.missing_since IS NULL AND o.pid = b.fg_pid
           AND (b.fg_start IS NULL OR o.pid_start IS NULL OR b.fg_start = o.pid_start) AND c.resumable = 1
           AND NOT EXISTS (SELECT 1 FROM occupant other JOIN block p ON p.lineage = other.block_lineage
                           WHERE other.runtime = o.runtime AND other.native_id = o.native_id
                             AND p.instance_id = e.instance_id AND p.fg_pid = other.pid
                             AND (other.instance_id IS NULL OR other.instance_id = e.instance_id)
                             AND p.lineage != b.lineage)",
        params![instance, block],
        |row| Ok(Recipient {
            lineage: row.get(0)?,
            runtime: row.get(1)?,
            native_id: row.get(2)?,
            pid: row.get(3)?,
        }),
    ).optional()?.with_context(|| format!(
        "pane {block} needs a resumable foreground conversation unique to that pane on the current server"
    ))
}

pub(super) fn eligible(conn: &Connection, target: &Recipient) -> Result<()> {
    let busy: bool = conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM task w WHERE
               (w.worker_lineage = ?1 OR (w.worker_runtime = ?2 AND w.worker_native_id = ?3))
               AND (w.released_at IS NULL OR (w.keep_pane = 0 AND w.pane_state IN ('open', 'closing'))))
             OR EXISTS (SELECT 1 FROM remote_execution WHERE lineage = ?1 AND {ACTIVE})"
        ),
        params![target.lineage, target.runtime.as_str(), target.native_id],
        |row| row.get(0),
    )?;
    ensure!(!busy, "the recipient is a worker or awaiting cleanup");
    Ok(())
}

fn transfer(tx: &Transaction, id: &str, target: &Recipient) -> Result<()> {
    eligible(tx, target)?;
    // The daemon looks up the owner before claiming a pending notice. Its receipt lookup
    // follows the current owner until delivery. Neither lookup may straddle an owner change.
    let refusal: Option<String> = tx.query_row(
        "SELECT CASE
           WHEN t.released_at IS NOT NULL THEN 'the task is released'
           WHEN t.owner_runtime = ?2 AND t.owner_native_id = ?3 THEN 'already owned by that conversation'
           WHEN EXISTS (SELECT 1 FROM scope_member WHERE task_id = ?1)
             THEN 'use task scope prepare to hand off the whole scope'
           WHEN EXISTS (SELECT 1 FROM task_round WHERE task_id = ?1 AND waiter_pid IS NOT NULL)
             THEN 'a round has a registered waiter'
           WHEN EXISTS (SELECT 1 FROM request WHERE task_id = ?1 AND state NOT IN ('delivered', 'superseded'))
             THEN 'a request has not settled'
           WHEN EXISTS (SELECT 1 FROM notice WHERE task_id = ?1 AND state NOT IN ('delivered', 'superseded'))
             THEN 'a notice has not settled'
         END FROM task t WHERE t.id = ?1",
        params![id, target.runtime.as_str(), target.native_id],
        |row| row.get(0)
    )?;
    if let Some(reason) = refusal {
        anyhow::bail!("cannot hand off task {id}: {reason}");
    }
    tx.execute(
        "UPDATE task SET owner_runtime = ?2, owner_native_id = ?3 WHERE id = ?1",
        params![id, target.runtime.as_str(), target.native_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
