mod requests;

use std::io::Write as _;

use rusqlite::OptionalExtension as _;

use super::*;
use crate::store::Store;
use crate::task::follow::Follow;
use crate::task::gone::block_gone;
use crate::task::tests::{ANSWER, PROMPT, record, round, task_world};

fn report(store: &Store, status: &str, at: i64) -> Result<()> {
    store.conn().execute(
        "UPDATE block SET status = ?1, status_at = ?2 WHERE lineage = 'b'",
        params![status, at],
    )?;
    Ok(())
}

fn long_ago() -> i64 {
    now_ms() - GRACE_MS - 1
}

/// As if the task's episodes ended before the grace.
fn age_ends(store: &Store) -> Result<()> {
    store.conn().execute(
        "UPDATE blocked_episode SET ended_at = ?1 WHERE ended_at IS NOT NULL",
        params![long_ago()],
    )?;
    Ok(())
}

fn notices(store: &Store) -> Result<Vec<(String, String, Option<String>)>> {
    Ok(store
        .conn()
        .prepare("SELECT kind, state, note FROM notice WHERE task_id = 't' ORDER BY rowid")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn pending(kind: &str) -> (String, String, Option<String>) {
    (kind.into(), "pending".into(), None)
}

fn ended() -> (String, String, Option<String>) {
    (
        "blocked".into(),
        "superseded".into(),
        Some("the block ended before it was sent".into()),
    )
}

fn open_since(store: &Store) -> Result<Option<i64>> {
    Ok(store
        .conn()
        .query_row(
            "SELECT started_at FROM blocked_episode WHERE ended_at IS NULL",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

fn ends(store: &Store) -> Result<Vec<Option<String>>> {
    Ok(store
        .conn()
        .prepare("SELECT end_reason FROM blocked_episode ORDER BY started_at, rowid")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn ended_by(reason: &str) -> Option<String> {
    Some(reason.into())
}

fn stamped(store: &Store) -> Result<bool> {
    Ok(store.conn().query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM notice WHERE state = 'superseded' AND superseded_at IS NULL)",
        [],
        |row| row.get(0),
    )?)
}

fn written_at(store: &Store, kind: &str) -> Result<i64> {
    Ok(store.conn().query_row(
        "SELECT created_at FROM notice WHERE kind = ?1",
        params![kind],
        |row| row.get(0),
    )?)
}

#[test]
fn a_round_blocks_once_its_pane_has_reported_blocked_for_the_grace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let mut follow = Follow::default();
    report(&store, "blocked", now_ms() - GRACE_MS / 2)?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert!(follow.deadline().is_some());
    report(&store, "working", now_ms())?;
    follow.pass(&mut store, None)?;
    report(&store, "blocked", now_ms())?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert!(notices(&store)?.is_empty());

    let since = long_ago();
    report(&store, "blocked", since)?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "blocked");
    assert_eq!(open_since(&store)?, Some(written_at(&store, "blocked")?));
    let reported_at: i64 =
        store
            .conn()
            .query_row("SELECT status_at FROM blocked_episode", [], |row| {
                row.get(0)
            })?;
    assert_eq!(reported_at, since);
    follow.pass(&mut store, None)?;
    assert_eq!(notices(&store)?, [pending("blocked")]);
    Ok(())
}

#[test]
fn an_episode_that_ends_drops_only_an_unsent_notice_and_the_next_tells_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let mut follow = Follow::default();
    report(&store, "blocked", long_ago())?;
    follow.pass(&mut store, None)?;
    report(&store, "working", now_ms())?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert_eq!(open_since(&store)?, None);
    assert_eq!(ends(&store)?, [ended_by("status_changed")]);
    assert_eq!(notices(&store)?, [ended()]);
    assert!(stamped(&store)?);

    report(&store, "blocked", long_ago())?;
    follow.pass(&mut store, None)?;
    assert_eq!(notices(&store)?, [ended()], "began within the grace");
    assert!(follow.deadline().is_some());
    age_ends(&store)?;
    follow.pass(&mut store, None)?;
    assert_eq!(notices(&store)?, [ended(), pending("blocked")]);
    let another = "INSERT INTO blocked_episode (id, task_id, started_at) VALUES ('x', 't', 0)";
    assert!(
        store.conn().execute(another, []).is_err(),
        "two open episodes"
    );
    store
        .conn()
        .execute_batch("UPDATE notice SET state = 'sent' WHERE state = 'pending'")?;
    report(&store, "working", now_ms())?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert_eq!(
        notices(&store)?,
        [ended(), ("blocked".into(), "sent".into(), None)]
    );
    assert_eq!(
        ends(&store)?,
        [ended_by("status_changed"), ended_by("status_changed")]
    );
    Ok(())
}

#[test]
fn a_block_another_process_in_the_pane_reports_is_not_the_worker_s() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let mut follow = Follow::default();
    let other = "UPDATE block SET status_pid = 300 WHERE lineage = 'b'";
    report(&store, "blocked", long_ago())?;
    store.conn().execute_batch(other)?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert!(notices(&store)?.is_empty());
    store
        .conn()
        .execute_batch("UPDATE block SET status_pid = 100 WHERE lineage = 'b'")?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "blocked");
    store.conn().execute_batch(other)?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert_eq!(notices(&store)?, [ended()]);
    assert_eq!(ends(&store)?, [ended_by("occupant_changed")]);
    assert!(stamped(&store)?);
    store.conn().execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'other', 1, 300);
         UPDATE occupant SET native_id = 'other', pid = 300, reported_at = 300
           WHERE block_lineage = 'b';",
    )?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    assert_eq!(notices(&store)?, [ended()]);
    Ok(())
}

#[test]
fn an_episode_does_not_outlive_its_server_instance() -> Result<()> {
    for (instance, kept) in [("i1", true), ("i2", false)] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        let mut follow = Follow::default();
        report(&store, "blocked", long_ago())?;
        follow.pass(&mut store, None)?;
        store.conn().execute(
            "INSERT INTO epoch (id, instance_id, started_at) VALUES (2, ?1, ?2)",
            params![instance, now_ms()],
        )?;
        follow.pass(&mut store, None)?;
        if kept {
            assert_eq!(round(&store)?.0, "blocked");
            assert_eq!(notices(&store)?, [pending("blocked")]);
            assert_eq!(ends(&store)?, [None]);
        } else {
            assert_eq!(round(&store)?.0, "running");
            assert_eq!(notices(&store)?, [ended()]);
            assert_eq!(ends(&store)?, [ended_by("server_gone")]);
            assert!(stamped(&store)?);
            follow.pass(&mut store, None)?;
            assert_eq!(
                round(&store)?.0,
                "running",
                "began from an earlier instance"
            );
        }
    }
    Ok(())
}

#[test]
fn a_finished_round_leaves_the_episode_and_a_closed_pane_ends_it() -> Result<()> {
    for closes in [false, true] {
        let dir = tempfile::tempdir()?;
        let mut transcript = record(&[PROMPT])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        let mut follow = Follow::default();
        report(&store, "blocked", long_ago())?;
        follow.pass(&mut store, None)?;
        if closes {
            let tx = store.write()?;
            block_gone(&tx, "b")?;
            tx.commit()?;
        } else {
            writeln!(transcript, "{ANSWER}")?;
            transcript.flush()?;
        }
        follow.pass(&mut store, None)?;
        if closes {
            assert_eq!(round(&store)?.0, "worker_closed");
            assert_eq!(ends(&store)?, [ended_by("pane_closed")]);
            assert_eq!(notices(&store)?, [ended(), pending("finished")]);
        } else {
            assert_eq!(round(&store)?.0, "completed");
            assert_eq!(ends(&store)?, [None]);
            assert_eq!(notices(&store)?, [pending("blocked"), pending("finished")]);
        }
        assert!(stamped(&store)?);
    }
    Ok(())
}
