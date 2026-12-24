use crate::runtime::Runtime;
use crate::task::remote::ACTIVE;
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;

pub(in crate::task) fn refuse_shared_result(conn: &Connection, path: Option<&Path>) -> Result<()> {
    if let Some(path) = path
        && conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM task WHERE result_file = ?1 AND released_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM remote_task WHERE task_id = task.id))
                 OR EXISTS (SELECT 1 FROM remote_execution WHERE file = ?1 AND {ACTIVE})"
            ),
            [path.to_string_lossy().as_ref()],
            |r| r.get::<_, bool>(0),
        )?
    {
        bail!("another task still uses this result file");
    }
    Ok(())
}

pub(in crate::task) fn refuse_taken(conn: &Transaction, lineage: &str, block: &str) -> Result<()> {
    if conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM remote_execution WHERE lineage = ?1 AND {ACTIVE})"),
        [lineage],
        |r| r.get::<_, bool>(0),
    )? {
        bail!("pane {block} already runs a remote task");
    }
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
        None => {
            conn.execute("UPDATE task SET pane_state='kept', pane_note='the pane was registered again'
             WHERE worker_lineage=?1 AND keep_pane=0 AND pane_state='open' AND released_at IS NOT NULL", [lineage])?;
            Ok(())
        }
    }
}

pub(in crate::task) struct Pane<'a> {
    pub lineage: &'a str,
    pub session: &'a str,
    pub windows: (Option<&'a str>, Option<&'a str>),
    pub foreground: Option<i64>,
    pub child: Option<i64>,
    pub worktree: Option<String>,
    pub worktree_note: Option<String>,
}

pub(in crate::task) fn insert(
    tx: &Transaction,
    caller: &crate::task::caller::Caller,
    id: &str,
    now: i64,
    new: &super::NewTask,
    pane: Pane<'_>,
) -> Result<()> {
    let instance = &caller.instance;
    let (runtime, native_id, position): (Option<Runtime>, Option<String>, i64) = tx
        .query_row(
            "SELECT runtime, native_id, start_position FROM occupant
             WHERE block_lineage = ?1 AND pid = ?2 AND (instance_id IS NULL OR instance_id = ?3)",
            params![pane.lineage, pane.foreground, instance],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or_default();
    tx.execute(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
               worker_pid, worker_instance_id, result_file, keep_pane, worker_runtime,
               worker_native_id, position, created_at, meta, worktree, worktree_note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            id,
            new.title,
            caller.runtime.as_str(),
            caller.native_id,
            pane.lineage,
            pane.foreground,
            caller.instance,
            new.result_file.map(|f| f.to_string_lossy()),
            new.keep_pane,
            runtime.map(Runtime::as_str),
            native_id,
            position,
            now,
            new.meta,
            pane.worktree,
            pane.worktree_note,
        ],
    )?;
    // A worker can move before the daemon observes its first layout.
    let (expected, window) = pane.windows;
    tx.execute(
        "INSERT INTO block(lineage,instance_id,session_id,window_id,child_pid) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(lineage) DO UPDATE SET session_id=COALESCE(session_id,?3),
           window_id=CASE WHEN session_id IS NULL THEN ?4 ELSE window_id END,
           child_pid=COALESCE(child_pid,?5)
           WHERE instance_id=?2 AND (session_id IS NULL OR (child_pid IS NULL AND ?5 IS NOT NULL))",
        params![pane.lineage, instance, pane.session, expected, pane.child],
    )?;
    tx.execute(
        "UPDATE task SET pane_state='kept',pane_note='the worker moved during registration'
         WHERE id=?1 AND keep_pane=0 AND (?2 IS NOT ?3 OR EXISTS (
           SELECT 1 FROM block WHERE lineage=task.worker_lineage AND
             (instance_id!=?4 OR session_id IS NOT ?5 OR window_id IS NOT ?2)))",
        params![id, expected, window, instance, pane.session],
    )?;
    Ok(())
}
