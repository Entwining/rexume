use anyhow::Result;
use rusqlite::{Transaction, params};

use super::{Process, Report, Runtime};
use crate::store::new_id;

pub(super) fn save(
    tx: &Transaction,
    lineage: &str,
    runtime: Runtime,
    report: &Report,
    process: &Process,
    same: bool,
    side: Option<(String, String)>,
) -> Result<()> {
    let now = process.observed_at;
    // A new server can accept reports before the daemon notices the old one's end.
    tx.execute(
        "UPDATE block SET reopened_elsewhere = 1
         WHERE instance_id != ?1 AND reopened_elsewhere = 0 AND lineage IN (
             SELECT block_lineage FROM occupant WHERE runtime = ?2 AND native_id = ?3
               AND block_lineage != ?4 AND reported_at <= ?5)",
        params![
            process.instance,
            runtime.as_str(),
            report.native_id,
            lineage,
            now
        ],
    )?;
    // The update patches with the report's own settings: `excluded.settings` is the inserted
    // value, which no longer holds the `null`s that remove a key.
    let updated = tx.execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, settings, reported_at)
           VALUES (?1, ?2, ?3, ?4, json_patch('{}', ?5), ?6)
         ON CONFLICT (runtime, native_id) DO UPDATE SET
           transcript = COALESCE(excluded.transcript, transcript), resumable = excluded.resumable,
           settings = json_patch(settings, ?5), reported_at = excluded.reported_at
         WHERE reported_at <= excluded.reported_at",
        params![
            runtime.as_str(),
            report.native_id,
            report.transcript,
            report.resumable,
            serde_json::to_string(&report.settings)?,
            now,
        ],
    )?;
    if let Some((parent, binding)) = side {
        if updated == 1 {
            tx.execute(
                "INSERT OR REPLACE INTO codex_side (native_id, parent_id, binding_id)
                 VALUES (?1, ?2, ?3)",
                params![report.native_id, parent, binding],
            )?;
        }
        return Ok(());
    }
    if updated == 1 && runtime == Runtime::Codex {
        tx.execute(
            "DELETE FROM codex_side WHERE native_id = ?1",
            [&report.native_id],
        )?;
    }
    let transport = (!process.transport.is_empty())
        .then(|| serde_json::to_string(&process.transport))
        .transpose()?;
    tx.execute(
        "INSERT INTO occupant (block_lineage, runtime, native_id, instance_id, pid, pid_name,
           agent_pid, own_program, transport, start_position, reported_at, pid_start, agent_start,
           binding_id, bound_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?11)
         ON CONFLICT (block_lineage) DO UPDATE SET
           start_position = CASE WHEN ?15 THEN start_position ELSE excluded.start_position END,
           left_fg_changes = CASE WHEN ?15 THEN left_fg_changes END,
           binding_id = CASE WHEN ?15 AND pid_start IS excluded.pid_start
             AND agent_start IS excluded.agent_start THEN COALESCE(binding_id, excluded.binding_id)
             ELSE excluded.binding_id END,
           bound_at = CASE WHEN ?15 THEN COALESCE(bound_at, reported_at) ELSE excluded.bound_at END,
           pid_start = excluded.pid_start, agent_start = excluded.agent_start,
           previous_pid = CASE
             WHEN (runtime, native_id) != (excluded.runtime, excluded.native_id) THEN NULL
             WHEN ?15 THEN previous_pid
             WHEN instance_id != excluded.instance_id AND EXISTS (
               SELECT 1 FROM block WHERE lineage = ?1 AND block.instance_id = occupant.instance_id
                 AND (fg_start IS NULL OR pid_start IS NULL OR fg_start = pid_start)) THEN pid END,
           runtime = excluded.runtime, native_id = excluded.native_id,
           instance_id = excluded.instance_id, pid = excluded.pid, pid_name = excluded.pid_name,
           agent_pid = excluded.agent_pid, own_program = excluded.own_program,
           transport = excluded.transport, reported_at = excluded.reported_at",
        params![
            lineage,
            runtime.as_str(),
            report.native_id,
            process.instance,
            process.pid,
            process.name,
            process.agent_pid,
            process.own_program,
            transport,
            i64::try_from(process.start_position)?,
            now,
            process.pid_start,
            process.agent_start,
            new_id(),
            same,
        ],
    )?;
    Ok(())
}
