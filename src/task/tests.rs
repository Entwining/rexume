use std::io::Write as _;
use std::path::Path;

use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};

use super::follow::Follow;
use super::gone::block_gone;
use super::register::{Kind, Started, refuse_stopped, start_round};
use super::{shown, unread};
use crate::runtime::claude;
use crate::store::Store;

pub(crate) const PROMPT: &str = r#"{"event":"prompt","prompt_id":"p1","token":null}"#;
pub(crate) const ANSWER: &str = r#"{"event":"stop","prompt_id":"p1","id":"m1","answer":"Done."}"#;
pub(crate) const PROMPT_2: &str = r#"{"event":"prompt","prompt_id":"p2","token":null}"#;
pub(super) const ANSWER_2: &str =
    r#"{"event":"stop","prompt_id":"p2","id":"m2","answer":"Again."}"#;

pub(crate) fn record(lines: &[&str]) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new()?;
    for line in lines {
        writeln!(file, "{line}")?;
    }
    file.flush()?;
    Ok(file)
}

pub(crate) fn turn_record(dir: &Path, native_id: &str, file: &Path) -> Result<()> {
    let path = claude::record(dir, native_id);
    std::fs::create_dir_all(claude::records(dir))?;
    std::os::unix::fs::symlink(file, path)?;
    Ok(())
}

pub(crate) fn task_world(
    dir: &Path,
    transcript: &Path,
    result_file: Option<&str>,
) -> Result<Store> {
    turn_record(dir, "worker", transcript)?;
    let mut store = Store::open(dir)?;
    let tx = store.write()?;
    tx.execute_batch(
        "INSERT INTO epoch (id, instance_id, started_at) VALUES (1, 'i1', 0);
         INSERT INTO block (lineage, instance_id, fg_pid, fg_generation, status, status_pid, status_at)
           VALUES ('a', 'i1', 10, 1, 'working', 10, 1), ('b', 'i1', 100, 5, 'working', 100, 1);
         INSERT INTO conversation (runtime, native_id, resumable, reported_at) VALUES ('claude', 'owner', 1, 0);
         INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
           VALUES ('a', 'claude', 'owner', 10, 0);",
    )?;
    tx.execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, reported_at)
         VALUES ('claude', 'worker', ?1, 1, 50)",
        params![transcript.to_string_lossy()],
    )?;
    tx.execute_batch(
        "INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
           VALUES ('b', 'claude', 'worker', 100, 50);",
    )?;
    let (runtime, native_id) = match result_file {
        None => (Some("claude"), Some("worker")),
        Some(_) => (None, None),
    };
    tx.execute(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, worker_pid,
           worker_instance_id, result_file, keep_pane, worker_runtime, worker_native_id, created_at)
         VALUES ('t', 'count', 'claude', 'owner', 'b', 100, 'i1', ?1, 0, ?2, ?3, 0)",
        params![result_file, runtime, native_id],
    )?;
    tx.execute_batch(
        "INSERT INTO task_round (task_id, round, state, created_at) VALUES ('t', 1, 'running', 0)",
    )?;
    tx.commit()?;
    Ok(store)
}

pub(super) const SIDE_OWNER: &str =
    "INSERT INTO conversation (runtime,native_id,resumable,reported_at) VALUES ('codex','main',1,0),('codex','side',1,0);
     UPDATE occupant SET runtime='codex', native_id='main', binding_id='first' WHERE block_lineage='a';
     INSERT INTO codex_side VALUES ('side','main','first');
     UPDATE task SET owner_runtime='codex', owner_native_id='side' WHERE id='t';";

pub(super) fn round(store: &Store) -> Result<(String, Option<String>, Option<String>)> {
    Ok(store.conn().query_row(
        "SELECT state, result, note FROM task_round WHERE task_id = 't' AND round = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

#[test]
fn a_new_round_needs_a_finished_one_on_an_unreleased_interactive_pane() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let next = Kind::Next { unread: None };
    let mut attempt = |change: &str, kind: &Kind| -> Result<i64> {
        store.conn().execute_batch(change)?;
        let tx = store.write()?;
        let Started::Round(round) = start_round(&tx, "t", kind, None)? else {
            anyhow::bail!("a snapshot is due");
        };
        tx.commit()?;
        Ok(round)
    };
    let error = |result: Result<i64>| result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(error(attempt("", &next)).contains("is running"));
    let finished = "UPDATE task_round SET state = 'completed', result = 'Done.', result_ref = 'm1',
                      finished_at = 1;";
    assert!(
        error(attempt(
            &format!(
                "{finished} INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
                   keep_pane, released_at, pane_state, created_at)
                 VALUES ('u', 'x', 'claude', 'owner', 'b', 0, 1, 'closing', 0)"
            ),
            &next
        ))
        .contains("is closing")
    );
    let closed = "DELETE FROM task WHERE id = 'u';
                  UPDATE task SET pane_state = 'closed', pane_closed_at = 2";
    assert!(error(attempt(closed, &next)).contains("no turn is unread"));
    assert!(error(attempt("", &Kind::Request("go"))).contains("is closed"));
    assert_eq!(attempt("", &Kind::Next { unread: Some(1) })?, 2);
    assert!(
        error(attempt(
            "UPDATE task SET pane_state = 'open', pane_closed_at = NULL, released_at = 3",
            &next
        ))
        .contains("is released")
    );
    assert!(
        error(attempt(
            "UPDATE task SET released_at = NULL, worker_runtime = NULL, worker_native_id = NULL,
               result_file = '/r'",
            &next
        ))
        .contains("non_interactive")
    );
    assert_eq!(
        attempt(
            &format!(
                "{finished} UPDATE task SET result_file = NULL, worker_runtime = 'claude',
                   worker_native_id = 'worker', pane_state = 'kept', pane_note = 'in use'"
            ),
            &Kind::Request("go")
        )?,
        3
    );
    let (acked, request): (bool, String) = store.conn().query_row(
        "SELECT r.acked_at IS NOT NULL, q.text FROM task_round r
         JOIN request q ON q.task_id = r.task_id AND q.round = 3 WHERE r.round = 2",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert!(acked);
    assert_eq!(request, "go");
    Ok(())
}

#[test]
fn a_released_task_has_no_unread_turns() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[PROMPT, ANSWER])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    Follow::default().pass(&mut store, None)?;
    writeln!(transcript, "{PROMPT_2}\n{ANSWER_2}")?;
    transcript.flush()?;
    assert_eq!(unread(store.conn(), store.dir(), "t")?, Some(1));
    store
        .conn()
        .execute_batch("UPDATE task SET released_at = 2")?;
    assert_eq!(unread(store.conn(), store.dir(), "t")?, None);
    Ok(())
}

#[test]
fn a_task_on_an_instance_a_later_one_followed_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path())?;
    store.conn().execute_batch(
        "INSERT INTO epoch (instance_id, started_at) VALUES ('i1', 0), ('i1', 2), ('i2', 5)",
    )?;
    assert!(refuse_stopped(store.conn(), "i1", 3).is_err());
    assert!(refuse_stopped(store.conn(), "i0", 3).is_err());
    refuse_stopped(store.conn(), "i2", 3)?;
    refuse_stopped(store.conn(), "i3", 6)?;
    Ok(())
}

#[test]
fn shown_distinguishes_the_bound_conversation_from_the_current_status() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let store = task_world(dir.path(), transcript.path(), None)?;
    let conn = store.conn();
    conn.execute_batch(
        "INSERT INTO live (instance_id, live_id, lineage) VALUES ('i1', 'block:b', 'b');
         UPDATE occupant SET instance_id = 'i1' WHERE block_lineage = 'b';
         UPDATE task_round SET created_at = 60;
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('t', 2, 'queued', 80);",
    )?;
    let show = |round| shown(conn, store.dir(), "i1", "t", round);
    assert_eq!(
        show(None)?["worker_status"],
        Value::Null,
        "before the report"
    );
    conn.execute_batch("UPDATE block SET status_at = 70 WHERE lineage = 'b'")?;
    let task = show(None)?;
    assert_eq!(task["worker"], "block:b");
    assert_eq!(task["round_created_at"], 60);
    assert_eq!(task["open_turn"], "p1");
    assert_eq!(
        task["worker_status"],
        json!({"state":"working","updated_at":70})
    );
    let queued = show(Some(2))?;
    assert_eq!(queued["round_created_at"], 80);
    assert_eq!(queued["worker_status"], Value::Null);
    conn.execute_batch(
        "UPDATE occupant SET bound_at = reported_at, reported_at = 80, pid_start = 1
         WHERE block_lineage = 'b';
         UPDATE block SET fg_start = 1 WHERE lineage = 'b'",
    )?;
    assert_eq!(show(None)?["worker_status"], task["worker_status"]);
    conn.execute_batch("UPDATE block SET fg_start = 2 WHERE lineage = 'b'")?;
    assert_eq!(show(None)?["worker_status"], Value::Null);
    conn.execute_batch("UPDATE block SET fg_start = 1 WHERE lineage = 'b'")?;
    conn.execute_batch("UPDATE block SET status_pid = 101 WHERE lineage = 'b'")?;
    assert_eq!(show(None)?["worker_status"], Value::Null);
    conn.execute_batch("UPDATE occupant SET agent_pid = 101 WHERE block_lineage = 'b'")?;
    assert_eq!(show(None)?["worker_status"]["state"], "working");
    conn.execute_batch("UPDATE block SET fg_pid = 102 WHERE lineage = 'b'")?;
    assert_eq!(show(None)?["worker_status"], Value::Null);
    conn.execute_batch(
        "UPDATE block SET fg_pid = 100, status_pid = 100 WHERE lineage = 'b';
         UPDATE occupant SET native_id = 'owner' WHERE block_lineage = 'b';",
    )?;
    let changed = show(None)?;
    assert_eq!(changed["worker_status"], Value::Null);
    assert_eq!(
        changed["worker_conversation"],
        json!({"runtime":"claude","native_id":"worker"})
    );
    Ok(())
}

#[test]
fn a_run_does_not_inherit_status_after_a_server_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let store = task_world(dir.path(), transcript.path(), Some("/r"))?;
    let conn = store.conn();
    conn.execute_batch(
        "UPDATE task SET worker_runtime = 'claude', worker_native_id = 'worker';
         INSERT INTO live (instance_id, live_id, lineage) VALUES ('i2', 'block:b', 'b');
         UPDATE occupant SET instance_id = 'i2' WHERE block_lineage = 'b';
         UPDATE block SET instance_id = 'i2', status_at = 80 WHERE lineage = 'b';",
    )?;
    let task = shown(conn, store.dir(), "i2", "t", None)?;
    assert_eq!(task["worker"], "block:b");
    assert_eq!(task["worker_conversation"]["native_id"], "worker");
    assert_eq!(task["worker_status"], Value::Null);
    Ok(())
}

#[test]
fn a_closed_worker_pane_ends_its_unbound_round_and_every_task_on_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(
        "UPDATE task SET worker_runtime = NULL, worker_native_id = NULL,
           pane_note = 'put off while the pane was in use';
         DELETE FROM occupant WHERE block_lineage = 'b';
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           pane_state, pane_note, created_at)
         VALUES ('k', 'earlier', 'claude', 'owner', 'b', 0, 'kept', 'in use', 0);
         INSERT INTO live (instance_id, live_id, lineage) VALUES ('i1', 'block:b', 'b');",
    )?;
    let tx = store.write()?;
    block_gone(&tx, "b")?;
    tx.commit()?;
    assert_eq!(round(&store)?.0, "worker_closed");
    let task = shown(store.conn(), store.dir(), "i1", "t", None)?;
    assert_eq!(task["worker"], Value::Null);
    assert_eq!(task.get("worker_conversation"), Some(&Value::Null));
    let panes: Vec<(String, bool, Option<String>)> = store
        .conn()
        .prepare("SELECT pane_state, pane_closed_at IS NOT NULL, pane_note FROM task ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        panes,
        [
            ("closed".into(), true, Some("in use".into())),
            ("closed".into(), true, None)
        ]
    );
    let notice: String =
        store
            .conn()
            .query_row("SELECT state FROM notice WHERE task_id = 't'", [], |row| {
                row.get(0)
            })?;
    assert_eq!(notice, "pending");
    Ok(())
}

mod agy;
mod plans;
