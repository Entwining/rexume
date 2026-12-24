use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::LazyLock;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use crate::runtime::{Resolution, Runtime, Taken, Tracker, Turn, agy::Idle};

const RESULT_LIMIT: u64 = 1 << 20;

pub(super) enum Evidence {
    Turn(Result<Reading, String>),
    /// Only the daemon writes `block`, so `pane`, read before the transaction, holds inside it.
    Run {
        pane: Pane,
        file: Option<Result<String, String>>,
    },
}

// A shell function can start agy as a child of the gate's process. The occupant
// follows the foreground child and has no name until the next turn reports.
pub(super) const AGY_IDLE: &str =
    "SELECT COALESCE(o.agent_pid, o.pid), b.status_at, r.started IS 'agent' AND o.pid_name IS NULL
     FROM task t JOIN occupant o ON o.block_lineage = t.worker_lineage
       AND o.runtime = t.worker_runtime AND o.native_id = t.worker_native_id
     JOIN block b ON b.lineage = o.block_lineage AND b.instance_id = o.instance_id
     LEFT JOIN restore r ON r.block_lineage = b.lineage AND r.instance_id = b.instance_id
       AND r.runtime = o.runtime AND r.native_id = o.native_id
     WHERE t.id = ?1 AND b.status = 'idle' AND b.status_at IS NOT NULL
       AND b.status_pid = o.pid AND b.fg_pid = o.pid
           AND (b.fg_start IS NULL OR o.pid_start IS NULL OR b.fg_start = o.pid_start)";

pub(super) fn update(
    conn: &Connection,
    task: &str,
    runtime: Runtime,
    tracker: &mut Tracker,
) -> Result<()> {
    if runtime != Runtime::Agy {
        return tracker.update();
    }
    let idle = conn
        .prepare_cached(AGY_IDLE)?
        .query_row([task], |row| {
            Ok(Idle {
                pid: row.get(0)?,
                at: row.get(1)?,
                reopened: row.get(2)?,
            })
        })
        .optional()?;
    tracker.update_with_idle(idle)
}

pub(super) struct Take {
    pub turn: Turn,
    pub start: u64,
    pub position: u64,
}

pub(super) struct Reading {
    pub chosen: Option<Take>,
    pub received: bool,
    pub replaced: bool,
    pub resolutions: Vec<Resolution>,
}

impl Reading {
    pub fn of(tracker: &Tracker) -> Self {
        let chosen = tracker.chosen().map(|sealed| Take {
            turn: sealed.turn.clone(),
            start: sealed.span.start,
            position: tracker.position_after(sealed.span),
        });
        Self {
            chosen,
            received: tracker.received(),
            replaced: tracker.replaced(),
            resolutions: tracker.resolutions().to_vec(),
        }
    }
}

pub(super) fn read_result(path: &str) -> Result<String, String> {
    let file = match File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) if !file.metadata().is_ok_and(|m| m.is_file()) => {
            return Err(format!("exited 0 but `{path}` is not a regular file"));
        }
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(format!("exited 0 but `{path}` does not exist"));
        }
        Err(e) => return Err(format!("exited 0 but `{path}` could not be read: {e}")),
    };
    let mut text = String::new();
    if let Err(e) = file.take(RESULT_LIMIT + 1).read_to_string(&mut text) {
        return Err(format!("exited 0 but `{path}` could not be read: {e}"));
    }
    match u64::try_from(text.len()) {
        Ok(0) => Err(format!("exited 0 but `{path}` is empty")),
        Ok(len) if len <= RESULT_LIMIT => Ok(text),
        _ => Err(format!(
            "exited 0 but `{path}` is larger than {RESULT_LIMIT} bytes"
        )),
    }
}

#[derive(Default)]
pub(super) struct Pane {
    pub instance_id: Option<String>,
    pub status: Option<String>,
    pub status_kind: Option<String>,
    pub status_message: Option<String>,
    pub status_pid: Option<i64>,
    pub status_at: Option<i64>,
    pub fg_pid: Option<i64>,
    pub last_exit: Option<i64>,
    pub current: bool,
}

pub(super) struct RunProcess<'a> {
    pub instance: Option<&'a str>,
    pub pid: Option<i64>,
}

pub fn is_run(conn: &Connection, lineage: &str, instance: &str, pid: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM task WHERE worker_lineage = ?1 AND result_file IS NOT NULL
           AND (worker_pid IS NULL OR worker_pid = ?2)
           AND (worker_instance_id IS NULL OR worker_instance_id = ?3))",
        params![lineage, pid, instance],
        |row| row.get(0),
    )?)
}

/// Whether the conversation in the pane is the worker of a task its owner has not released.
pub fn is_worker(
    conn: &Connection,
    lineage: &str,
    runtime: Runtime,
    native_id: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM task WHERE worker_lineage = ?1 AND worker_runtime = ?2
           AND worker_native_id = ?3 AND released_at IS NULL)",
        params![lineage, runtime.as_str(), native_id],
        |row| row.get(0),
    )?)
}

/// What `Pane::from_row` reads of pane `b`, with `i` the latest epoch.
pub(super) const PANE_COLUMNS: &str = "b.instance_id, b.status, b.status_kind, b.status_message,
    b.status_pid, b.status_at, b.fg_pid, b.last_exit, b.instance_id IS i.instance_id";

pub(super) static PANE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {PANE_COLUMNS} FROM block b LEFT JOIN epoch i ON i.id = (SELECT MAX(id) FROM epoch)
         WHERE b.lineage = ?1"
    )
});

impl Pane {
    pub fn read(conn: &Connection, lineage: &str) -> Result<Self> {
        Ok(conn
            .prepare_cached(&PANE)?
            .query_row(params![lineage], Self::from_row)
            .optional()?
            .unwrap_or_default())
    }

    /// Reads `PANE_COLUMNS` from the row's first columns.
    pub fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            instance_id: row.get(0)?,
            status: row.get(1)?,
            status_kind: row.get(2)?,
            status_message: row.get(3)?,
            status_pid: row.get(4)?,
            status_at: row.get(5)?,
            fg_pid: row.get(6)?,
            last_exit: row.get(7)?,
            current: row.get(8)?,
        })
    }

    pub fn exited_zero(&self, run: &RunProcess) -> bool {
        self.ended(run) && self.last_exit == Some(0)
    }

    pub fn ended(&self, run: &RunProcess) -> bool {
        run.instance
            .is_none_or(|instance| self.instance_id.as_deref() == Some(instance))
            && (self.fg_pid.is_none() || self.fg_pid != run.pid)
    }
}

pub(super) const TAKEN: &str = "SELECT turn_start, result_ref FROM task_round WHERE task_id = ?1";

pub(super) fn taken(conn: &Connection, task: &str) -> Result<Taken> {
    let rows: Vec<(Option<i64>, Option<String>)> = conn
        .prepare_cached(TAKEN)?
        .query_map(params![task], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut taken = Taken::default();
    for (start, answer) in rows {
        taken.starts.extend(start.map(u64::try_from).transpose()?);
        taken.answers.extend(answer);
    }
    Ok(taken)
}

#[test]
fn a_result_must_be_a_regular_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("answer");
    std::fs::write(&output, "ok")?;
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&output, &link)?;
    assert!(read_result(&link.to_string_lossy()).is_err());
    assert!(read_result(&dir.path().to_string_lossy()).is_err());
    assert_eq!(read_result(&output.to_string_lossy()), Ok("ok".to_owned()));
    Ok(())
}
