use crate::runtime::Runtime;
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub(super) fn refuse_shared_result(conn: &Connection, path: Option<&Path>) -> Result<()> {
    if let Some(path) = path
        && conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM task WHERE result_file = ?1 AND released_at IS NULL)",
            [path.to_string_lossy().as_ref()],
            |r| r.get::<_, bool>(0),
        )?
    {
        bail!("another task still uses this result file");
    }
    Ok(())
}

pub(super) fn occupant_of(
    conn: &Connection,
    lineage: &str,
    instance: &str,
    pid: i64,
) -> Result<Option<(Runtime, String, i64)>> {
    Ok(conn
        .query_row(
            "SELECT runtime, native_id, start_position FROM occupant
             WHERE block_lineage = ?1 AND pid = ?2 AND (instance_id IS NULL OR instance_id = ?3)",
            params![lineage, pid, instance],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

pub(super) fn refuse_taken(conn: &Connection, lineage: &str, block: &str) -> Result<()> {
    let holder: Option<(String, bool)> = conn
        .query_row(
            "SELECT id, released_at IS NULL FROM task
             WHERE worker_lineage = ?1 AND (released_at IS NULL OR pane_state = 'closing')",
            params![lineage],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match holder {
        Some((id, true)) => bail!(
            "pane {block} is the worker of task {id}, which is not released; send that task another \
             round, or release it first"
        ),
        Some((_, false)) => bail!("rexume is closing pane {block}"),
        None => Ok(()),
    }
}
