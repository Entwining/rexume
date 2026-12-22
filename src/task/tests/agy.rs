use super::{Follow, Result, json, record, round, task_world};
use crate::runtime::agy;

#[test]
fn an_idle_child_of_the_restore_shell_ends_a_waiting_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = record(&[])?;
    let mut store = task_world(dir.path(), file.path(), None)?;
    agy::started(
        dir.path(),
        &json!({"conversationId":"worker","transcriptPath":file.path()}),
        50,
    )?;
    store.conn().execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('agy', 'worker', 1, 0);
         UPDATE task SET worker_runtime = 'agy';
         UPDATE occupant SET runtime = 'agy', instance_id = 'i1' WHERE block_lineage = 'b';
         UPDATE block SET status = 'idle' WHERE lineage = 'b';
         INSERT INTO restore (id, instance_id, block_lineage, start, runtime, native_id, plan,
           state, created_at, typed_at, claimed_at, started, pid)
           VALUES ('r', 'i1', 'b', 'agent', 'agy', 'worker', '{}', 'claimed', 1, 2, 3, 'agent', 99);",
    )?;
    let mut follow = Follow::default();
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "running");
    store.conn().execute(
        "UPDATE block SET status_at = ?1 WHERE lineage = 'b'",
        [crate::store::now_ms() + 1],
    )?;
    follow.pass(&mut store, None)?;
    assert_eq!(round(&store)?.0, "cancelled");
    Ok(())
}
