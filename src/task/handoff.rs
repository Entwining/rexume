use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::{caller, owned};
use crate::runtime::Runtime;
use crate::store::Store;

#[derive(PartialEq)]
struct Recipient {
    lineage: String,
    runtime: Runtime,
    native_id: String,
    pid: i64,
}

pub fn handoff(dir: &Path, id: &str, to: &str) -> Result<Value> {
    let mut store = Store::open(dir)?;
    let mut owner = caller(&store)?;
    owned(store.conn(), id, &owner)?;
    let target = recipient(store.conn(), &owner.instance, to)?;
    ensure!(
        target.lineage != owner.lineage,
        "pass a different pane to receive task {id}"
    );
    let session = owner.local_session(Some(to))?;
    let process = owner.rex.block_method(&session, to, "process")?;
    ensure!(
        process.pointer("/foreground/pid").and_then(Value::as_i64) == Some(target.pid),
        "pane {to} no longer runs the recorded conversation in the foreground"
    );

    // An interrupted wait can leave a PID even on an earlier, finished round.
    let mut stale = Vec::new();
    {
        let mut stmt = store.conn().prepare(
            "SELECT round, waiter_pid FROM task_round WHERE task_id = ?1 AND waiter_pid IS NOT NULL"
        )?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let pid = row.get(1)?;
            if !crate::proc::alive(pid) {
                stale.push((row.get::<_, i64>(0)?, pid));
            }
        }
    }
    let tx = store.write()?;
    for (round, pid) in stale {
        tx.execute(
            "UPDATE task_round SET waiter_pid = NULL
                    WHERE task_id = ?1 AND round = ?2 AND waiter_pid = ?3",
            params![id, round, pid],
        )?;
    }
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

fn recipient(conn: &Connection, instance: &str, block: &str) -> Result<Recipient> {
    conn.query_row(
        "SELECT l.lineage, o.runtime, o.native_id, o.pid
         FROM live l JOIN epoch e ON e.id = (SELECT MAX(id) FROM epoch)
         JOIN block b ON b.lineage = l.lineage AND b.instance_id = l.instance_id
         JOIN occupant o ON o.block_lineage = b.lineage AND o.instance_id = b.instance_id
         JOIN conversation c ON c.runtime = o.runtime AND c.native_id = o.native_id
         WHERE l.instance_id = ?1 AND l.live_id = ?2 AND e.instance_id = l.instance_id
           AND e.ended_at IS NULL AND o.pid = b.fg_pid AND c.resumable = 1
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

fn transfer(tx: &Transaction, id: &str, target: &Recipient) -> Result<()> {
    // The daemon looks up the owner before claiming a pending notice. Its receipt lookup
    // follows the current owner until delivery. Neither lookup may straddle an owner change.
    let refusal: Option<String> = tx.query_row(
        "SELECT CASE
           WHEN t.released_at IS NOT NULL THEN 'the task is released'
           WHEN t.owner_runtime = ?2 AND t.owner_native_id = ?3 THEN 'already owned by that conversation'
           WHEN EXISTS (SELECT 1 FROM task w WHERE
                  (w.worker_lineage = ?4 OR (w.worker_runtime = ?2 AND w.worker_native_id = ?3))
                  AND (w.released_at IS NULL OR (w.keep_pane = 0 AND w.pane_state IN ('open', 'closing'))))
             THEN 'the recipient is a worker or awaiting cleanup'
           WHEN EXISTS (SELECT 1 FROM task_round WHERE task_id = ?1 AND waiter_pid IS NOT NULL)
             THEN 'a round has a registered waiter'
           WHEN EXISTS (SELECT 1 FROM request WHERE task_id = ?1 AND state NOT IN ('delivered', 'superseded'))
             THEN 'a request has not settled'
           WHEN EXISTS (SELECT 1 FROM notice WHERE task_id = ?1 AND state NOT IN ('delivered', 'superseded'))
             THEN 'a notice has not settled'
         END FROM task t WHERE t.id = ?1",
        params![id, target.runtime.as_str(), target.native_id, target.lineage],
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
