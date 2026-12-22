use std::path::Path;

use anyhow::Context as _;
use serde_json::json;

use super::*;
use crate::runtime::pi;
use crate::runtime::tests::{answer_lines, append_to_record, receipt_line};
use crate::task::follow::Follow;
use crate::task::gone::block_gone;
use crate::task::notice::orphaned_sends;
use crate::task::register::{Kind, start_round};
use crate::task::tests::{record, task_world};

fn request_world(dir: &Path, transcript: &Path, runtime: Runtime) -> Result<(Store, String)> {
    let mut store = task_world(dir, transcript, None)?;
    store.conn().execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, reported_at)
         VALUES (?1, 'w', ?2, 1, 50)",
        params![runtime.as_str(), transcript.to_string_lossy()],
    )?;
    store.conn().execute(
        "UPDATE occupant SET runtime = ?1, native_id = 'w' WHERE block_lineage = 'b'",
        params![runtime.as_str()],
    )?;
    store.conn().execute(
        "UPDATE task SET worker_runtime = ?1, worker_native_id = 'w'",
        params![runtime.as_str()],
    )?;
    store.conn().execute_batch(
        "UPDATE task_round SET state = 'completed', result = 'Done.', result_ref = 'a0', finished_at = 1;",
    )?;
    let tx = store.write()?;
    start_round(&tx, "t", &Kind::Request("go"), None)?;
    tx.commit()?;
    let id = store
        .conn()
        .query_row("SELECT id FROM request", [], |row| row.get(0))?;
    Ok((store, id))
}

fn request(store: &Store) -> Result<(String, Option<String>)> {
    Ok(store
        .conn()
        .query_row("SELECT state, note FROM request", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?)
}

fn delivery(store: &Store) -> Result<(i64, Option<i64>, Option<i64>)> {
    Ok(store.conn().query_row(
        "SELECT attempts, sent_at, delivered_at FROM request",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn request_lifecycle(runtime: Runtime) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, id) = request_world(dir.path(), transcript.path(), runtime)?;
    let inbox = runtime.inbox(store.dir(), "w").context("no inbox")?;
    let mut interest = Interest::default();
    send_due(&mut store, &mut interest)?;
    assert_eq!(
        request(&store)?,
        (
            "pending".into(),
            Some("waiting for the worker to end its turn".into())
        )
    );
    let hook = rusqlite::Connection::open(dir.path().join("state.db"))?;
    hook.execute_batch("BEGIN IMMEDIATE")?;
    send_due(&mut store, &mut interest)?;
    hook.execute_batch("ROLLBACK")?;
    store
        .conn()
        .execute_batch("UPDATE block SET status = 'idle', fg_pid = 300 WHERE lineage = 'b'")?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(
        request(&store)?.1.as_deref(),
        Some("waiting for the worker's conversation to run in its pane")
    );
    assert!(!inbox.exists());
    store.conn().execute_batch(
        "UPDATE block SET fg_pid = 100 WHERE lineage = 'b';
         UPDATE occupant SET instance_id = 'i0' WHERE block_lineage = 'b';",
    )?;
    send_due(&mut store, &mut interest)?;
    assert!(!inbox.exists());
    store
        .conn()
        .execute_batch("UPDATE occupant SET instance_id = 'i1' WHERE block_lineage = 'b'")?;
    assert_eq!(delivery(&store)?, (0, None, None));
    send_due(&mut store, &mut interest)?;
    assert_eq!(request(&store)?, ("sent".into(), None));
    let (attempts, sent_at, _) = delivery(&store)?;
    assert_eq!(attempts, 1);
    assert!(sent_at.is_some());
    assert!(interest.files.contains(&inbox));
    let sent: Value = serde_json::from_slice(&std::fs::read(inbox.join(format!("{id}.json")))?)?;
    assert_eq!(sent["text"], format!("{} go", runtime::token(&id)));
    std::fs::rename(
        inbox.join(format!("{id}.json")),
        inbox.join(format!("{id}.accepted")),
    )?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(request(&store)?.0, "accepted");
    append_to_record(
        runtime,
        store.dir(),
        "w",
        transcript.path(),
        &[
            vec![receipt_line(runtime, &runtime::token(&id))],
            answer_lines(runtime, "a1", "Here."),
        ]
        .concat(),
    )?;
    Follow::default().pass(&mut store, None)?;
    assert_eq!(request(&store)?.0, "delivered");
    let (attempts, kept, delivered_at) = delivery(&store)?;
    assert_eq!((attempts, kept), (1, sent_at));
    assert!(delivered_at >= sent_at, "{delivered_at:?}");
    let result: Option<String> =
        store
            .conn()
            .query_row("SELECT result FROM task_round WHERE round = 2", [], |row| {
                row.get(0)
            })?;
    assert_eq!(result.as_deref(), Some("Here."));
    Ok(())
}

#[test]
fn a_request_is_sent_once_its_worker_is_idle_in_its_pane_and_settled_by_its_record() -> Result<()> {
    for runtime in [Runtime::Pi, Runtime::Omp, Runtime::OpenCode, Runtime::Acp] {
        request_lifecycle(runtime)?;
    }
    Ok(())
}

#[test]
fn a_request_waits_while_the_host_of_an_acp_agent_that_ended_is_still_in_its_pane() -> Result<()> {
    let runtime = Runtime::Acp;
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, _) = request_world(dir.path(), transcript.path(), runtime)?;
    store
        .conn()
        .execute_batch("UPDATE block SET status = 'error' WHERE lineage = 'b'")?;
    let lines = [
        json!({"type": "end", "turn": 1, "stop_reason": "interrupted", "error": "it was closed"}),
        json!({"type": "exit", "reason": "quit"}),
    ];
    append_to_record(runtime, store.dir(), "w", transcript.path(), &lines)?;
    send_due(&mut store, &mut Interest::default())?;
    let waits = "waiting for the worker's conversation to run in its pane";
    assert_eq!(request(&store)?, ("pending".into(), Some(waits.into())));
    // A host that reopened the conversation reports after that exit.
    let length = std::fs::metadata(crate::runtime::acp::record(dir.path(), "w"))?.len();
    store.conn().execute(
        "UPDATE occupant SET start_position = ?1 WHERE block_lineage = 'b'",
        params![i64::try_from(length)?],
    )?;
    send_due(&mut store, &mut Interest::default())?;
    assert_eq!(request(&store)?.0, "sent");
    Ok(())
}

#[test]
fn a_request_the_agent_never_answered_ends_its_round_undelivered() -> Result<()> {
    let runtime = Runtime::Acp;
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, id) = request_world(dir.path(), transcript.path(), runtime)?;
    store
        .conn()
        .execute_batch("UPDATE request SET state = 'accepted'")?;
    let lines = [
        receipt_line(runtime, &runtime::token(&id)),
        json!({"type": "end", "turn": 7, "stop_reason": "interrupted", "error": "it exited"}),
    ];
    append_to_record(runtime, store.dir(), "w", transcript.path(), &lines)?;
    Follow::default().pass(&mut store, None)?;
    assert_eq!(request(&store)?.0, "accepted");
    let round: (String, Option<String>) = store.conn().query_row(
        "SELECT state, note FROM task_round WHERE round = 2",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(round, ("failed".into(), Some("it exited".into())));
    Ok(())
}

#[test]
fn a_request_left_mid_send_becomes_unknown_and_is_not_sent_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, id) = request_world(dir.path(), transcript.path(), Runtime::Pi)?;
    store.conn().execute_batch(
        "UPDATE request SET state = 'sending';
         UPDATE block SET status = 'idle' WHERE lineage = 'b';",
    )?;
    assert_eq!(orphaned_sends(&mut store)?, [("request", id.clone())]);
    send_due(&mut store, &mut Interest::default())?;
    let (state, note) = request(&store)?;
    assert_eq!(state, "unknown");
    assert!(note.is_some_and(|n| n.contains("daemon stopped")));
    assert!(!pi::inbox(store.dir(), "w").exists());
    Ok(())
}

#[test]
fn a_request_whose_round_ended_is_never_sent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, id) = request_world(dir.path(), transcript.path(), Runtime::Pi)?;
    let tx = store.write()?;
    block_gone(&tx, "b")?;
    tx.commit()?;
    Follow::default().pass(&mut store, None)?;
    assert_eq!(
        request(&store)?,
        (
            "superseded".into(),
            Some("the round ended before it was sent".into())
        )
    );
    let tx = store.write()?;
    assert_eq!(tx.execute(&CLAIM, params![id, 5])?, 0);
    Ok(())
}

#[test]
fn a_failed_send_drops_a_request_whose_round_ended() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let (mut store, id) = request_world(dir.path(), transcript.path(), Runtime::Pi)?;
    let tx = store.write()?;
    assert_eq!(tx.execute(&CLAIM, params![id, 5])?, 1);
    crate::task::outcome::end(&tx, "t", 2, "abandoned", None, None)?;
    record_send(&tx, &id, ("pending", Some("failed to connect".to_owned())))?;
    tx.commit()?;
    assert_eq!(request(&store)?, ("superseded".into(), Some(ENDED.into())));
    let sent: (i64, Option<i64>) = store.conn().query_row(
        "SELECT attempts, sent_at FROM request WHERE id = ?1",
        params![id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(sent, (1, None));
    Ok(())
}
