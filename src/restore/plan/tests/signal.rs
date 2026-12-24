use anyhow::Result;
use rusqlite::params;

use super::{conversation, ended};
use crate::restore::Start;
use crate::restore::plan::last_use::{Candidate, candidate};
use crate::runtime::Runtime;
use crate::runtime::control::tests::request_cancel;
use crate::store::Store;

/// A Pi conversation in pane `b` whose record ends with the turn cancelled, the pane's last status
/// `working` at 5 from process 10, and a signal's end of process 11 at `signal_at`: Rex may name
/// the login shell it resumed Pi through, 10 here, where the exit names Pi's own process.
fn cancelled(dir: &std::path::Path, signal_at: Option<i64>) -> Result<Store> {
    let user = r#"{"type":"message","id":"u","message":{"role":"user","content":"go"}}"#;
    let aborted =
        r#"{"type":"message","id":"a","message":{"role":"assistant","stopReason":"aborted"}}"#;
    let store = Store::open(dir)?;
    let transcript = dir.join("t.jsonl");
    std::fs::write(&transcript, format!("{user}\n{aborted}\n"))?;
    conversation(&store, "b", "pi", &transcript)?;
    store.conn().execute_batch(
        "INSERT INTO block (lineage, instance_id, fg_pid, status, status_pid, status_name, status_at)
         VALUES ('b', 'i1', 10, 'working', 10, 'pi', 5)",
    )?;
    ended(&store, "server_gone")?;
    if let Some(at) = signal_at {
        let exits = crate::runtime::pi::exits(store.dir(), "b-conversation");
        std::fs::create_dir_all(exits.parent().unwrap())?;
        std::fs::write(
            exits,
            format!(r#"{{"pid":11,"signal":"SIGHUP","at":{at}}}"#) + "\n",
        )?;
    }
    Ok(store)
}

fn planned(store: &Store) -> Result<Candidate> {
    candidate(store.conn(), store.dir(), "i2", "b")
}

#[test]
fn a_reused_foreground_pid_cannot_continue_the_old_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = cancelled(dir.path(), Some(6))?;
    store
        .conn()
        .execute_batch("UPDATE occupant SET pid_start = 1; UPDATE block SET fg_start = 1")?;
    assert_eq!(planned(&store)?.start, Start::Continue);
    store
        .conn()
        .execute_batch("UPDATE block SET fg_start = 2")?;
    assert_eq!(planned(&store)?.start, Start::Shell);
    Ok(())
}

#[test]
fn a_turn_the_ending_signal_cancelled_continues() -> Result<()> {
    // No signal's end, one before the turn's `working` status, and one after it.
    for (signal_at, start) in [
        (None, Start::Agent),
        (Some(4), Start::Agent),
        (Some(6), Start::Continue),
    ] {
        let dir = tempfile::tempdir()?;
        let store = cancelled(dir.path(), signal_at)?;
        assert_eq!(planned(&store)?.start, start, "{signal_at:?}");
    }
    Ok(())
}

#[test]
fn a_workers_turn_the_ending_signal_cancelled_is_left_to_its_tasks_owner() -> Result<()> {
    // The pane's conversation as an unreleased task's worker, as a released one's, also after its
    // owner asked to cancel the turn, and another conversation the pane ran for the task before.
    for (worker, released_at, cancelled_turn, start) in [
        ("b-conversation", None, None, Start::Agent),
        ("b-conversation", Some(1), None, Start::Continue),
        ("b-conversation", Some(1), Some("t"), Start::Continue),
        ("b-conversation", Some(1), Some("u"), Start::Agent),
        ("earlier", None, None, Start::Continue),
    ] {
        let dir = tempfile::tempdir()?;
        let store = cancelled(dir.path(), Some(6))?;
        store.conn().execute_batch(
            "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
             VALUES ('pi', 'earlier', 1, 0)",
        )?;
        store.conn().execute(
            "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
               worker_runtime, worker_native_id, keep_pane, released_at, created_at)
             VALUES ('t', 'x', 'pi', 'b-conversation', 'b', 'pi', ?1, 0, ?2, 0)",
            params![worker, released_at],
        )?;
        if let Some(turn) = cancelled_turn {
            request_cancel(Runtime::Pi, dir.path(), "b-conversation", turn)?;
        }
        assert_eq!(
            planned(&store)?.start,
            start,
            "{worker} {released_at:?} {cancelled_turn:?}"
        );
    }
    Ok(())
}

#[test]
fn a_conversation_that_reported_before_the_plan_continues_from_its_transcript() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = cancelled(dir.path(), Some(6))?;
    store.conn().execute_batch(
        "UPDATE occupant SET instance_id = 'i2', pid = 20, previous_pid = 10, start_position = 7",
    )?;
    let planned = planned(&store)?;
    assert_eq!(planned.start, Start::Continue);
    let transcript = dir.path().join("t.jsonl");
    assert_eq!(
        planned.plan.transcript.as_deref(),
        Some(&*transcript.to_string_lossy())
    );
    assert_eq!(planned.plan.record_length, Some(7));
    Ok(())
}

#[test]
fn a_turn_cut_off_while_pi_waited_to_retry_continues() -> Result<()> {
    let user = r#"{"type":"message","id":"u","message":{"role":"user","content":"go"}}"#;
    let marker = r#"{"type":"custom","id":"m","customType":"rexume-unsettled"}"#;
    let error =
        r#"{"type":"message","id":"e","message":{"role":"assistant","stopReason":"error"}}"#;
    let settled = r#"{"type":"custom","id":"s","customType":"rexume-settled"}"#;
    for (records, start) in [
        (vec![user, marker, error], Start::Continue),
        (vec![user, marker, error, settled], Start::Agent),
    ] {
        let dir = tempfile::tempdir()?;
        let store = cancelled(dir.path(), Some(6))?;
        std::fs::write(dir.path().join("t.jsonl"), records.join("\n") + "\n")?;
        assert_eq!(planned(&store)?.start, start, "{records:?}");
    }
    Ok(())
}
