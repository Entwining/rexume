use std::path::Path;

use anyhow::Result;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use crate::install;
use crate::store::Store;
use crate::task;

pub fn run(state_dir: &Path, dirs: &install::Dirs) -> Result<Value> {
    let conn = Store::open_read_only(state_dir)?;
    let restores: Vec<Value> = conn
        .prepare(
            "SELECT id, session_label, block_lineage, state, note, created_at, continuation_state
             FROM restore WHERE NOT (state = 'claimed'
                        OR (state = 'opened' AND COALESCE(continuation_state, 'sent') = 'sent'))
             ORDER BY created_at",
        )?
        .query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "session": row.get::<_, Option<String>>(1)?,
                "pane": row.get::<_, String>(2)?,
                "state": row.get::<_, String>(3)?,
                "note": row.get::<_, Option<String>>(4)?,
                "created_at": row.get::<_, i64>(5)?,
                "continuation": row.get::<_, Option<String>>(6)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let notices = task::undelivered(&conn, None)?;
    let epoch_error: Option<Value> = conn
        .query_row(
            "SELECT error, started_at, ended_at FROM epoch
             WHERE id = (SELECT MAX(id) FROM epoch) AND error IS NOT NULL",
            [],
            |row| {
                Ok(json!({
                    "error": row.get::<_, String>(0)?,
                    "started_at": row.get::<_, i64>(1)?,
                    "ended_at": row.get::<_, i64>(2)?,
                }))
            },
        )
        .optional()?;
    let claude_hooks_missing = install::missing_claude_hooks(dirs)
        .inspect_err(|e| log::warn!("{e:#}"))
        .ok();
    let disabled_agents = install::Record::load(state_dir)
        .inspect_err(|e| log::warn!("{e:#}"))
        .ok()
        .map(|record| record.unwrap_or_default().disabled());
    Ok(json!({
        "version": 3,
        "restores": restores,
        "undelivered_notices": notices,
        "epoch_error": epoch_error,
        "claude_hooks_missing": claude_hooks_missing,
        "disabled_agents": disabled_agents,
    }))
}

#[cfg(test)]
mod tests;
