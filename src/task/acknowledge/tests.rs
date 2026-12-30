use anyhow::Result;

use super::*;
use crate::task::register::{Kind, Started, start_round};
use crate::task::tests::{PROMPT, record, task_world};

#[test]
fn abandoning_a_round_ends_and_acknowledges_it_and_drops_what_was_not_sent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(
        "UPDATE task_round SET state = 'blocked';
         INSERT INTO blocked_episode (id, task_id, started_at) VALUES ('e', 't', 5);
         INSERT INTO request (id, task_id, round, text) VALUES ('q', 't', 1, 'go');
         INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at)
           VALUES ('nb', 't', 1, 'blocked', 'e', 'pending', 5);",
    )?;
    let tx = store.write()?;
    assert_eq!(abandon_round(&tx, "t", None)?, 1);
    tx.commit()?;
    let round: (String, Option<String>, bool, bool, bool) = store.conn().query_row(
        "SELECT r.state, r.note, r.finished_at IS NOT NULL, r.acked_at IS NOT NULL,
           EXISTS (SELECT 1 FROM blocked_episode e WHERE e.task_id = r.task_id AND e.ended_at IS NULL)
         FROM task_round r WHERE r.task_id = 't' AND r.round = 1",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    assert_eq!(
        round,
        (
            "abandoned".into(),
            Some("the owner abandoned the round".into()),
            true,
            true,
            true
        ),
        "the worker still waits, so its episode goes on"
    );
    let unsent: Vec<(String, String, Option<String>)> = store
        .conn()
        .prepare(
            "SELECT kind, state, note FROM notice UNION ALL
             SELECT 'request', state, note FROM request ORDER BY 1",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let superseded = |kind: &str, note: &str| {
        (
            kind.to_owned(),
            "superseded".to_owned(),
            Some(note.to_owned()),
        )
    };
    assert_eq!(
        unsent,
        [
            ("blocked".to_owned(), "pending".to_owned(), None),
            superseded("finished", "taken by task abandon"),
            superseded("request", "the round ended before it was sent"),
        ]
    );
    let tx = store.write()?;
    let again = abandon_round(&tx, "t", None).unwrap_err().to_string();
    assert!(again.contains("already finished as abandoned"), "{again}");
    assert_eq!(
        start_round(&tx, "t", &Kind::Next { unread: Some(1) }, None)?,
        Started::Round(2)
    );
    Ok(())
}

#[test]
fn an_abandoned_queued_round_is_dropped_and_never_taken_for_the_latest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let tx = store.write()?;
    start_round(&tx, "t", &Kind::Request("first"), None)?;
    start_round(&tx, "t", &Kind::Request("second"), None)?;
    assert_eq!(abandon_round(&tx, "t", Some(3))?, 3);
    tx.commit()?;
    type Row = (String, bool, Option<String>, Option<String>);
    let rounds = |store: &Store| -> Result<Vec<Row>> {
        Ok(store
            .conn()
            .prepare(
                "SELECT r.state, r.acked_at IS NOT NULL, q.state, q.note FROM task_round r
                 LEFT JOIN request q ON q.task_id = r.task_id AND q.round = r.round
                 WHERE r.task_id = 't' ORDER BY r.round",
            )?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    };
    let dropped: Row = (
        "dropped".into(),
        true,
        Some("superseded".into()),
        Some("the round ended before it was sent".into()),
    );
    assert_eq!(
        rounds(&store)?,
        [
            ("running".into(), false, None, None),
            (
                "queued".into(),
                false,
                Some("pending".into()),
                Some("waiting for the rounds before it to finish".into())
            ),
            dropped.clone(),
        ]
    );
    let tx = store.write()?;
    assert_eq!(abandon_round(&tx, "t", None)?, 1);
    tx.commit()?;
    assert_eq!(
        rounds(&store)?,
        [
            ("abandoned".into(), true, None, None),
            ("running".into(), false, Some("pending".into()), None),
            dropped,
        ]
    );
    let tx = store.write()?;
    assert_eq!(abandon_round(&tx, "t", None)?, 2);
    assert_eq!(round_state(&tx, "t", None)?, (2, "abandoned".into()));
    assert_eq!(
        start_round(&tx, "t", &Kind::Next { unread: Some(1) }, None)?,
        Started::Round(4)
    );
    Ok(())
}

#[test]
fn a_turn_reported_after_the_batch_read_prevents_release() -> Result<()> {
    use crate::task::tests::{ANSWER, ANSWER_2, PROMPT_2};
    use std::io::Write;
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[PROMPT, ANSWER])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let mut follow = crate::task::Follow::default();
    follow.pass(&mut store, None)?;
    let tx = store.write()?;
    acknowledge(&tx, "t", 1, "read")?;
    tx.commit()?;
    let earlier = turns(store.conn(), store.dir(), "t")?.unwrap();
    assert_eq!(earlier.unread(), 0);
    writeln!(transcript, "{PROMPT_2}\n{ANSWER_2}")?;
    let error = release_workers(&mut store, vec![("t", Some(earlier)), ("other", None)])
        .unwrap_err()
        .to_string();
    assert!(error.contains("task t has unread turns (1)"), "{error}");

    follow.pass(&mut store, None)?;
    let tx = store.write()?;
    let refuses = || {
        let error = notice::check_batch_release(&tx, "t")
            .unwrap_err()
            .to_string();
        assert!(error.contains("unread turns"), "{error}");
    };
    refuses();
    tx.execute(
        "UPDATE notice SET state = 'sent', sent_at = 1, unread_end = ?1 WHERE kind = 'unread'",
        [i64::try_from(transcript.as_file().metadata()?.len())?],
    )?;
    refuses();
    start_round(&tx, "t", &Kind::Next { unread: Some(1) }, None)?;
    tx.commit()?;
    follow.pass(&mut store, None)?;
    let tx = store.write()?;
    acknowledge(&tx, "t", 2, "read")?;
    notice::check_batch_release(&tx, "t")
}
