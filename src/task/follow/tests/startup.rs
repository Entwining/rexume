use super::*;

#[test]
fn a_worker_that_exits_before_its_conversation_starts_ends_its_round() -> Result<()> {
    for (left, note) in [
        (
            "fg_pid = NULL, last_exit = 2",
            Some("exited 2 before it started a conversation"),
        ),
        (
            "fg_pid = NULL, last_exit = 0",
            Some("exited 0 before it started a conversation"),
        ),
        (
            "fg_pid = NULL, last_exit = -1",
            Some("ended by a signal before it started a conversation"),
        ),
        ("fg_pid = NULL", None),
        ("fg_pid = 100", None),
        ("fg_pid = NULL, last_exit = 2, instance_id = 'i2'", None),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        store.conn().execute_batch(&format!(
            "DELETE FROM occupant WHERE block_lineage = 'b';
             UPDATE task SET worker_runtime = NULL, worker_native_id = NULL;
             UPDATE block SET {left} WHERE lineage = 'b';"
        ))?;
        Follow::default().pass(&mut store, None)?;
        let state = if note.is_some() { "failed" } else { "running" };
        assert_eq!(
            round(&store)?,
            (state.into(), None, note.map(Into::into)),
            "{left}"
        );
    }
    Ok(())
}
