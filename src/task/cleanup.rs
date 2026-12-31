mod untouched;

use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;

use super::{OPEN, block_gone};
use crate::proc;
use crate::rex::{CallError, Rex, items, root_status, str_at, time_at};
use crate::store::{Store, live_of};
use untouched::{Candidate, Untouched, idle_since, untouched};

pub fn occupant_changed(tx: &Transaction, lineage: &str, instance: &str, now: i64) -> Result<()> {
    // A switch can precede collection of the original result.
    tx.execute(
                "UPDATE task SET pane_state='kept', pane_note='the worker changed conversations or processes'
                 WHERE worker_lineage=?1 AND keep_pane=0 AND pane_state='open'
                   AND EXISTS (SELECT 1 FROM occupant o WHERE o.block_lineage=?1
                       AND o.instance_id=?2 AND o.bound_at<=?3 AND o.runtime=task.worker_runtime
                       AND o.native_id=task.worker_native_id)",
                params![lineage,instance,now],
            )?;
    Ok(())
}

pub fn protect_moved(
    tx: &Transaction,
    lineage: &str,
    session: &str,
    window: Option<&str>,
) -> Result<()> {
    tx.execute(
        "UPDATE task SET pane_state = 'kept', pane_note = 'the worker was moved to another session or window'
         WHERE worker_lineage = ?1 AND keep_pane = 0 AND pane_state IN ('open', 'closing')
           AND EXISTS (SELECT 1 FROM block WHERE lineage = ?1 AND session_id IS NOT NULL
                       AND (session_id != ?2 OR window_id IS NOT ?3))",
        params![lineage, session, window],
    )?;
    Ok(())
}

pub fn retired_workers(conn: &Connection, state_dir: &Path) -> Result<Vec<(String, String)>> {
    let mut retired: Vec<(String, String)> = Vec::new();
    for id in due(conn)? {
        match untouched(conn, state_dir, &id)? {
            Untouched::Yes(Candidate { worker, .. })
                if !retired.iter().any(|(_, w)| *w == worker) =>
            {
                retired.push((id, worker));
            }
            Untouched::Yes(_) | Untouched::No(_) => {}
            Untouched::Unreadable(e) => log::warn!("task {id}: keeping its worker's pane: {e}"),
        }
    }
    Ok(retired)
}

pub fn hold(store: &mut Store, id: &str) -> Result<bool> {
    let tx = store.write()?;
    let held = tx.execute(&CLAIM, params![id])? == 1;
    tx.commit()?;
    Ok(held)
}

pub fn release_held(tx: &Transaction) -> Result<()> {
    tx.execute(
        "UPDATE task SET pane_state = 'open' WHERE pane_state = 'closing'",
        [],
    )?;
    Ok(())
}

pub fn held(conn: &Connection) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare("SELECT id, worker_lineage FROM task WHERE pane_state = 'closing'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn keep(tx: &Transaction, id: &str, reason: &str) -> Result<()> {
    tx.execute(
        "UPDATE task SET pane_state = 'kept', pane_note = ?1 WHERE id = ?2 AND pane_state = 'closing'",
        params![reason, id],
    )?;
    Ok(())
}

// A remote wrapper publishes the file result before it exits. Wait for Rex before claiming its pane.
static DISPOSABLE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "t.keep_pane = 0 AND t.pane_state = 'open' AND t.released_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM block b WHERE b.lineage = t.worker_lineage
                           AND (b.missing_since IS NOT NULL
                                OR (b.last_exit IS NULL AND b.instance_id = t.worker_instance_id
                                    AND t.result_file IS NOT NULL
                                    AND EXISTS (SELECT 1 FROM remote_task WHERE task_id = t.id))))
           AND NOT EXISTS (SELECT 1 FROM task o JOIN task_round r ON r.task_id = o.id
                           WHERE o.worker_lineage = t.worker_lineage AND {OPEN})"
    )
});

pub(super) static DUE: LazyLock<String> =
    LazyLock::new(|| format!("SELECT t.id FROM task t WHERE {}", *DISPOSABLE));

pub(super) fn due(conn: &Connection) -> Result<Vec<String>> {
    Ok(conn
        .prepare_cached(&DUE)?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) static CLAIM: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE task AS t SET pane_state = 'closing' WHERE id = ?1 AND {}",
        *DISPOSABLE
    )
});

enum Check {
    Gone(String),
    Keep(String),
    Later(String),
}

pub(super) fn close(rex: &mut Rex, store: &mut Store, instance: &str, id: &str) -> Result<String> {
    let worker: String = store.conn().query_row(
        "SELECT worker_lineage FROM task WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    let block = live_of(store.conn(), instance, &worker)?;
    if !hold(store, id)? {
        return Ok("not closed: its pane is working again or no longer due".into());
    }
    let check = attempt(rex, store.conn(), store.dir(), id, block)
        .unwrap_or_else(|e| Check::Later(format!("{e:#}")));
    let tx = store.write()?;
    let outcome = match check {
        // Recorded now: the close event does not arrive when the server stops first.
        Check::Gone(lineage) => {
            block_gone(&tx, &lineage)?;
            "closed".to_owned()
        }
        Check::Keep(reason) => {
            keep(&tx, id, &reason)?;
            format!("kept: {reason}")
        }
        Check::Later(reason) => {
            tx.execute(
                "UPDATE task SET pane_state = 'open', pane_note = ?1 WHERE id = ?2 AND pane_state = 'closing'",
                params![reason, id],
            )?;
            format!("put off: {reason}")
        }
    };
    tx.commit()?;
    Ok(outcome)
}

fn attempt(
    rex: &mut Rex,
    conn: &Connection,
    state_dir: &Path,
    id: &str,
    block: Option<String>,
) -> Result<Check> {
    let taken = match untouched(conn, state_dir, id)? {
        Untouched::Yes(candidate) => candidate,
        Untouched::No(reason) => return Ok(Check::Keep(reason)),
        Untouched::Unreadable(reason) => return Ok(Check::Later(reason)),
    };
    let Some(block) = block else {
        return Ok(Check::Later("the pane has no current block ID".into()));
    };
    let Some(session) = rex.block_session(&block)? else {
        return Ok(Check::Later("the pane is missing".into()));
    };
    if taken.binding.is_some() {
        let process = rex.block_method(&session, &block, "process")?;
        let foreground = process
            .pointer("/foreground/pid")
            .and_then(serde_json::Value::as_i64);
        if !still_running(conn, &taken, foreground)? {
            return Ok(Check::Keep(
                "the worker's conversation no longer runs in its pane".into(),
            ));
        }
        let status = rex.block_method(&session, &block, "program_status")?;
        let root = root_status(&status);
        if let Err(reason) = idle_since(
            root.and_then(|r| str_at(r, "/state")),
            root.and_then(|r| time_at(r, "/updated_at")),
            taken.status_at,
        ) {
            return Ok(Check::Keep(reason.into()));
        }
    }
    Ok(
        match close_unfocused(rex, conn, &taken.worker, &session, &block)? {
            None => Check::Gone(taken.worker),
            Some(reason) => Check::Later(reason),
        },
    )
}

fn still_running(conn: &Connection, taken: &Candidate, foreground: Option<i64>) -> Result<bool> {
    let identity = conn
        .query_row(
            "SELECT pid, pid_start, agent_pid, agent_start FROM occupant
             WHERE block_lineage = ?1 AND binding_id = ?2 AND pid = ?3
               AND NOT EXISTS (SELECT 1 FROM codex_side WHERE binding_id = ?2)",
            params![taken.worker, taken.binding, foreground],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get(3)?,
                ))
            },
        )
        .optional()?;
    let Some((pid, start, agent, agent_start)) = identity else {
        return Ok(false);
    };
    Ok(proc::start_key(pid) == Some(start)
        && agent.is_none_or(|pid| proc::start_key(pid).is_some_and(|key| Some(key) == agent_start)))
}

pub fn close_unfocused(
    rex: &mut Rex,
    conn: &Connection,
    lineage: &str,
    session: &str,
    block: &str,
) -> Result<Option<String>> {
    // A transfer can have completed before its event reaches the daemon.
    let placement: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT session_id, window_id FROM block WHERE lineage = ?1 AND session_id IS NOT NULL",
            [lineage],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((previous, window)) = placement
        && (previous != session
            || str_at(&rex.listed_block(session, block)?, "/window_id") != window.as_deref())
    {
        return Ok(Some(
            "the worker was moved to another session or window".into(),
        ));
    }
    let view = rex.call("session.view", &json!({ "session_id": session }))?;
    let active = str_at(&view, "/active_window_id");
    let focused = items(&view, "/windows")
        .iter()
        .find(|w| str_at(w, "/window_id") == active)
        .and_then(|w| str_at(w, "/focused_block_id"));
    let placed: usize = items(&view, "/windows")
        .iter()
        .flat_map(|w| items(w, "/layers"))
        .map(|l| items(l, "/blocks").len())
        .sum();
    // A session's only placed pane has focus whether or not an app shows the session.
    if focused == Some(block) && placed != 1 {
        return Ok(Some("the worker's pane has focus".into()));
    }
    // Rex has no conditional close, so the pane can change between the last check and this close.
    Ok(
        match rex.call(
            "block.close",
            &json!({ "session_id": session, "block_id": block }),
        ) {
            Ok(_) => None,
            Err(e @ (CallError::Unsent(_) | CallError::Rejected { .. })) => {
                Some(format!("the close failed: {e}"))
            }
            // Whether a close without an answer took effect shows in the next check.
            Err(e @ CallError::Unknown(_)) => Some(format!("the close was not answered: {e}")),
        },
    )
}

#[cfg(test)]
mod tests;
