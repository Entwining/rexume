use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use crate::event::{Fired, Queue, Token};
use crate::runtime::{self, Lines};

const TRANSCRIPT: Token = 2;

#[derive(PartialEq, Eq)]
pub(super) struct Worker {
    thread: String,
    path: PathBuf,
    pid: i64,
    agent: Option<i64>,
    changes: i64,
    start: i64,
    owner_pid: i64,
    epoch: i64,
}

/// Check both ends again under the lock that releases the wait. A request still in
/// transit may have an unrelated turn in front of it.
pub(super) fn worker(
    conn: &Connection,
    id: &str,
    round: i64,
    (instance, owner): (&str, &str),
) -> Result<Option<Worker>> {
    Ok(conn
        .prepare_cached(
            "SELECT o.native_id, c.transcript, o.pid, o.agent_pid, b.fg_changes,
                o.start_position, parent.pid, e.id
         FROM task t JOIN task_round r ON r.task_id = t.id
         JOIN epoch e ON e.id = (SELECT MAX(id) FROM epoch)
           AND e.instance_id = ?3 AND e.ended_at IS NULL
         JOIN live l ON l.instance_id = ?3 AND l.lineage = t.worker_lineage
         JOIN block b ON b.lineage = l.lineage AND b.instance_id = ?3
         JOIN occupant o ON o.block_lineage = b.lineage AND o.instance_id = ?3
           AND o.runtime = t.worker_runtime AND o.native_id = t.worker_native_id
         JOIN conversation c ON c.runtime = o.runtime AND c.native_id = o.native_id
         JOIN live a ON a.instance_id = ?3 AND a.lineage = ?4
         JOIN task_host parent ON parent.block_lineage = a.lineage AND parent.instance_id = ?3
           AND parent.runtime = t.owner_runtime AND parent.caller_id = t.owner_native_id
         JOIN block caller ON caller.lineage = a.lineage AND caller.instance_id = ?3
           AND caller.fg_pid = parent.pid AND (caller.fg_start IS NULL OR parent.pid_start IS NULL OR caller.fg_start = parent.pid_start)
         LEFT JOIN request q ON q.task_id = t.id AND q.round = r.round
         WHERE t.id = ?1 AND r.round = ?2 AND r.state = 'running'
           AND (q.id IS NULL OR q.state = 'delivered')
           AND t.result_file IS NULL AND t.released_at IS NULL AND t.pane_state IN ('open', 'kept')
           AND b.missing_since IS NULL AND caller.missing_since IS NULL
           AND o.runtime = 'codex' AND c.transcript IS NOT NULL
           AND b.status = 'working' AND b.fg_pid = o.pid
           AND (b.fg_start IS NULL OR o.pid_start IS NULL OR b.fg_start = o.pid_start) AND b.status_pid IN (o.pid, o.agent_pid)",
        )?
        .query_row(params![id, round, instance, owner], |row| {
            Ok(Worker {
                thread: row.get(0)?,
                path: PathBuf::from(row.get::<_, String>(1)?),
                pid: row.get(2)?,
                agent: row.get(3)?,
                changes: row.get(4)?,
                start: row.get(5)?,
                owner_pid: row.get(6)?,
                epoch: row.get(7)?,
            })
        })
        .optional()?)
}

#[derive(Default)]
pub(super) struct Watch {
    active: Option<(Worker, Lines)>,
}

impl Watch {
    pub fn matches(&self, worker: Option<&Worker>) -> bool {
        self.active.as_ref().is_some_and(|(w, _)| Some(w) == worker)
    }

    /// Only the holder starts a watch, after it takes the round. Starting at EOF
    /// keeps a successor from reporting a card its predecessor may have returned.
    pub fn follow(&mut self, queue: &mut Queue, worker: Option<Worker>) {
        if self.matches(worker.as_ref()) {
            return;
        }
        self.active = None;
        queue.forget_file(TRANSCRIPT);
        if let Some(worker) = worker
            && let Err(e) = self.attach(queue, worker)
        {
            log::debug!("could not watch for questions: {e:#}");
        }
    }

    fn attach(&mut self, queue: &mut Queue, worker: Worker) -> Result<()> {
        let path = &worker.path;
        if !queue.file(path, TRANSCRIPT)? {
            if let Some(dir) = path.parent()
                && queue.file(dir, TRANSCRIPT)?
                && !path.exists()
            {
                return Ok(());
            }
            if !queue.file(path, TRANSCRIPT)? {
                return Ok(());
            }
        }
        let lines = Lines::at_end(path)?;
        self.active = Some((worker, lines));
        Ok(())
    }

    /// Ordinary transcript writes need no database transaction.
    pub fn wait(&mut self, queue: &mut Queue, wal: &Path, until: Instant) -> Result<bool> {
        loop {
            let fired = queue.wait(Some(until.saturating_duration_since(Instant::now())))?;
            if fired.iter().any(|f| f.token == super::WAL && f.gone) {
                queue.file(wal, super::WAL)?;
            }
            let asked = self.read(&fired);
            if asked
                || self.active.is_none()
                || fired.is_empty()
                || fired.iter().any(|f| f.token != TRANSCRIPT)
                || Instant::now() >= until
            {
                return Ok(asked);
            }
        }
    }

    fn read(&mut self, fired: &[Fired]) -> bool {
        let Some(event) = fired.iter().find(|f| f.token == TRANSCRIPT) else {
            return false;
        };
        if event.gone {
            self.active = None;
            return false;
        }
        let Some((worker, lines)) = &mut self.active else {
            return false;
        };
        match runtime::asked(lines, &worker.thread) {
            Ok(asked) => asked,
            Err(e) => {
                self.active = None;
                log::debug!("could not read questions: {e:#}");
                false
            }
        }
    }
}
