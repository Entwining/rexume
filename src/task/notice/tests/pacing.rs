use super::*;
use rusqlite::OptionalExtension;

fn two_notices(dir: &Path, transcript: &Path) -> Result<(Store, UnixListener)> {
    let (store, listener) = notice_world(dir, transcript, "pending")?;
    store.conn().execute_batch(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at) VALUES ('u', 'other', 'claude', 'owner', 'b', 0, 0);
         INSERT INTO task_round (task_id, round, state, finished_at, created_at, result, result_ref)
           VALUES ('u', 1, 'completed', 0, 0, 'Done.', 'm1');
         UPDATE notice SET created_at = 1 WHERE id = 'd';
         INSERT INTO notice (id, task_id, round, kind, state, created_at)
           VALUES ('e', 'u', 1, 'finished', 'pending', 0);",
    )?;
    Ok((store, listener))
}

fn state_of(store: &Store, id: &str) -> Result<String> {
    Ok(store.conn().query_row(
        "SELECT state FROM notice WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?)
}

#[test]
fn a_side_notice_uses_its_own_thread_and_the_parents_live_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, _listener) = two_notices(dir.path(), &dir.path().join("log"))?;
    let conn = store.conn();
    conn.execute_batch(crate::task::tests::SIDE_OWNER)?;
    conn.execute_batch(
        "UPDATE task SET owner_runtime='codex', owner_native_id='main' WHERE id='u';
         UPDATE notice SET state='accepted', sent_at=2 WHERE id='e';",
    )?;
    let ready = |task| {
        conn.query_row(READY_OWNER, params![task, false], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(3)?))
        })
        .optional()
    };
    assert_eq!(ready("u")?, None);
    assert_eq!(ready("t")?, Some(("side".into(), 10)));
    conn.execute_batch(
        "UPDATE occupant SET binding_id='new' WHERE block_lineage='a';
         UPDATE block SET status_at=3 WHERE lineage='a'",
    )?;
    assert_eq!(ready("t")?, None);
    assert_eq!(ready("u")?, Some(("main".into(), 10)));
    Ok(())
}

#[test]
fn an_owners_next_notice_waits_for_a_status_after_the_last_send() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = two_notices(dir.path(), transcript.path())?;
    store.conn().execute_batch(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at) VALUES ('v', 'third', 'claude', 'owner', 'b', 0, 0);
         INSERT INTO task_round (task_id, round, state, finished_at, created_at, result, result_ref)
           VALUES ('v', 1, 'completed', 0, 0, 'Done.', 'm1');
         INSERT INTO notice (id, task_id, round, kind, state, created_at)
           VALUES ('f', 'v', 1, 'finished', 'pending', 2);",
    )?;
    let mut interest = Interest::default();
    send_due(&mut store, &mut interest)?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(
        (state_of(&store, "e")?, state_of(&store, "d")?),
        ("sent".into(), "pending".into())
    );
    listener.accept()?;
    assert!(listener.accept().is_err(), "both notices were sent at once");
    // Both in the past, so that the next send's time is after this status.
    store.conn().execute_batch(
        "UPDATE notice SET sent_at = sent_at - 10 WHERE id = 'e';
         UPDATE block SET status_at = (SELECT sent_at + 1 FROM notice WHERE id = 'e')
         WHERE lineage = 'a'",
    )?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(
        (state_of(&store, "d")?, state_of(&store, "f")?),
        ("sent".into(), "pending".into())
    );
    listener.accept()?;
    store.conn().execute_batch(
        "UPDATE block SET status = NULL, status_pid = NULL, status_at = NULL WHERE lineage = 'a'",
    )?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(state_of(&store, "f")?, "sent");
    listener.accept()?;
    Ok(())
}
