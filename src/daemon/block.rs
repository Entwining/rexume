use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::proc;
use crate::rex::{str_at, time_at};
use crate::store::ensure_lineage;
use crate::task::{self, EndReason};

pub(super) fn touch_block(tx: &Transaction, instance: &str, block: &str) -> Result<String> {
    let lineage = ensure_lineage(tx, instance, block)?;
    let written = tx.execute(
        "INSERT INTO block (lineage, instance_id) VALUES (?1, ?2)
         ON CONFLICT (lineage) DO UPDATE SET fg_pid = NULL, fg_start = NULL,
           fg_generation = NULL, fg_changes = 0,
           last_exit = NULL, status = NULL, status_kind = NULL, status_message = NULL,
           status_pid = NULL, status_name = NULL, status_at = NULL,
           child_pid = NULL, missing_since = NULL, missing_instance_id = NULL,
           reopened_elsewhere = 0, instance_id = excluded.instance_id
         WHERE instance_id != excluded.instance_id",
        params![lineage, instance],
    )?;
    if written == 1 {
        task::end_blocked_episodes(tx, &lineage, EndReason::ServerGone)?;
    }
    Ok(lineage)
}

pub(super) fn set_foreground(
    tx: &Transaction,
    lineage: &str,
    foreground: Option<&Value>,
    generation: Option<i64>,
    identity: Option<(i64, i64)>,
) -> Result<()> {
    let (previous, prior_start, stored): (Option<i64>, Option<i64>, Option<i64>) = tx.query_row(
        "SELECT fg_pid, fg_start, fg_generation FROM block WHERE lineage = ?1",
        params![lineage],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if generation.is_some_and(|generation| stored.is_some_and(|s| s >= generation)) {
        return Ok(());
    }
    let pid = foreground_pid(foreground);
    let (parent, start) = identity.unzip();
    let changed = pid != previous || start.zip(prior_start).is_some_and(|(a, b)| a != b);
    let recorded_start = if changed {
        start
    } else {
        start.or(prior_start)
    };
    tx.execute(
        "UPDATE block SET fg_changes = fg_changes + ?4, fg_pid = ?1, fg_start = ?5,
           fg_generation = COALESCE(?2, fg_generation)
         WHERE lineage = ?3",
        params![pid, generation, lineage, changed, recorded_start],
    )?;
    if changed && let Some(previous) = previous {
        tx.execute(
            "UPDATE occupant SET left_fg_changes = (SELECT fg_changes FROM block WHERE lineage = ?1)
             WHERE block_lineage = ?1 AND pid = ?2
               AND (pid_start IS NULL OR ?3 IS NULL OR pid_start = ?3)
               AND (instance_id IS NULL
                    OR instance_id = (SELECT instance_id FROM block WHERE lineage = ?1))",
            params![lineage, previous, prior_start],
        )?;
    }
    // Requests and notices wait for the occupant's PID to be the foreground, and Codex reports
    // itself only once its first turn starts.
    if let (Some(pid), Some(parent)) = (pid, parent) {
        tx.execute(
            "UPDATE occupant SET pid = ?1, pid_start = ?4,
               left_fg_changes = CASE WHEN pid = ?1 THEN left_fg_changes END
             WHERE block_lineage = ?2 AND pid_name IS NULL
               AND (pid != ?1 OR pid_start IS NULL OR pid_start = ?4)
               AND EXISTS (SELECT 1 FROM restore r JOIN block b
                             ON b.lineage = r.block_lineage AND b.instance_id = r.instance_id
                           WHERE r.instance_id = occupant.instance_id AND r.block_lineage = ?2
                             AND r.pid IN (?1, ?3))",
            params![pid, lineage, parent, start],
        )?;
    }
    Ok(())
}

/// The occupant's agent process when Rex reported another as the foreground, once it is gone: the
/// login shell Rex resumed it through keeps its ID and Rex's foreground when it exits, so its exit
/// shows only here, read on each of the pane's events.
pub(super) struct Exited {
    pid: i64,
    binding: Option<String>,
}

pub(super) fn exited_agent(
    conn: &Connection,
    instance: &str,
    block: &str,
) -> Result<Option<Exited>> {
    let agent = conn
        .query_row(
            "SELECT o.agent_pid, o.agent_start, o.binding_id
             FROM live l JOIN occupant o ON o.block_lineage = l.lineage
             WHERE l.instance_id = ?1 AND l.live_id = ?2 AND o.instance_id = ?1 AND o.agent_pid IS NOT NULL",
            params![instance, block],
            |row| Ok((Exited { pid: row.get(0)?, binding: row.get(2)? }, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    Ok(agent.and_then(|(agent, start)| {
        let current = proc::start_key(agent.pid);
        (current.is_none() || start.is_some_and(|key| Some(key) != current)).then_some(agent)
    }))
}

/// Counts the agent's exit as the foreground leaving the occupant, which then stands for the agent,
/// as one whose own process Rex reported does once it leaves; nothing, when a report replaced the
/// occupant since `exited_agent` read it outside this transaction.
pub(super) fn agent_gone(tx: &Transaction, lineage: &str, agent: Exited) -> Result<()> {
    let moved = tx.execute(
        "UPDATE block SET fg_changes = fg_changes + 1
         WHERE lineage = ?1
           AND EXISTS (SELECT 1 FROM occupant WHERE block_lineage = ?1 AND agent_pid = ?2
                       AND binding_id IS ?3)",
        params![lineage, agent.pid, agent.binding],
    )?;
    if moved == 1 {
        tx.execute(
            "UPDATE occupant SET pid = agent_pid, pid_start = agent_start,
               agent_pid = NULL, agent_start = NULL,
               left_fg_changes = (SELECT fg_changes FROM block WHERE lineage = ?1)
             WHERE block_lineage = ?1 AND agent_pid = ?2",
            params![lineage, agent.pid],
        )?;
    }
    Ok(())
}

pub(super) fn foreground_pid(foreground: Option<&Value>) -> Option<i64> {
    foreground
        .and_then(|f| f.get("pid"))
        .and_then(Value::as_i64)
}

pub(super) fn set_status(tx: &Transaction, lineage: &str, record: Option<&Value>) -> Result<()> {
    let state = record.and_then(|r| str_at(r, "/state"));
    let changed = tx.execute(
        "UPDATE block SET status = ?1, status_kind = ?2, status_message = ?3, status_pid = ?4,
           status_name = ?5, status_at = ?6
         WHERE lineage = ?7 AND (status_at IS NULL OR ?6 IS NULL OR ?6 >= status_at)",
        params![
            state,
            record.and_then(|r| str_at(r, "/kind")),
            record.and_then(|r| str_at(r, "/msg")),
            record
                .and_then(|r| r.pointer("/owner/pid"))
                .and_then(Value::as_i64),
            record.and_then(|r| str_at(r, "/owner/name")),
            record.and_then(|r| time_at(r, "/updated_at")),
            lineage
        ],
    )?;
    if changed == 1 && state != Some("blocked") {
        task::end_blocked_episodes(tx, lineage, EndReason::StatusChanged)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
