use super::*;
use crate::task::{notice, tests::task_world};

fn world(dir: &Path) -> Result<Store> {
    let store = task_world(dir, &dir.join("record"), None)?;
    store.conn().execute_batch(
        "UPDATE occupant SET instance_id = 'i1';
         INSERT INTO block (lineage, instance_id, fg_pid) VALUES ('c', 'i1', 30);
         INSERT INTO live (instance_id, live_id, lineage)
           VALUES ('i1', 'block:a', 'a'), ('i1', 'block:b', 'b'), ('i1', 'block:c', 'c');
         INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('codex', 'next', 1, 0);
         INSERT INTO occupant (block_lineage, instance_id, runtime, native_id, pid, reported_at)
           VALUES ('c', 'i1', 'codex', 'next', 30, 0);",
    )?;
    Ok(store)
}

#[test]
fn future_notices_follow_the_new_owner_of_the_same_round() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = world(dir.path())?;
    let tx = store.write()?;
    let target = recipient(&tx, "i1", "block:c")?;
    transfer(&tx, "t", &target)?;
    assert!(transfer(&tx, "t", &target).is_err());
    let owner: (String, String) =
        tx.query_row(notice::send::READY_OWNER, params!["t", false], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    assert_eq!(owner, ("codex".into(), "next".into()));
    let kept: bool = tx.query_row(
        "SELECT t.worker_native_id = 'worker' AND r.round = 1 AND r.state = 'running'
           AND r.acked_at IS NULL FROM task t JOIN task_round r ON r.task_id = t.id WHERE t.id = 't'",
        [], |row| row.get(0),
    )?;
    assert!(kept);
    Ok(())
}

#[test]
fn only_an_unambiguous_current_foreground_conversation_can_receive() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = world(dir.path())?;
    for change in [
        "UPDATE block SET fg_pid = 40 WHERE lineage = 'c'",
        "UPDATE occupant SET instance_id = 'older' WHERE block_lineage = 'c'",
        "UPDATE conversation SET resumable = 0 WHERE native_id = 'next'",
        "UPDATE epoch SET ended_at = 1, end_reason = 'disconnected'",
        "UPDATE occupant SET runtime = 'codex', native_id = 'next' WHERE block_lineage = 'b'",
    ] {
        let tx = store.write()?;
        tx.execute(change, [])?;
        assert!(recipient(&tx, "i1", "block:c").is_err(), "{change}");
    }
    Ok(())
}

#[test]
fn an_active_worker_or_a_disposable_pane_due_to_close_cannot_take_ownership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = world(dir.path())?;
    let tx = store.write()?;
    let worker = recipient(&tx, "i1", "block:b")?;
    assert!(transfer(&tx, "t", &worker).is_err());
    tx.execute(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at, released_at) VALUES ('other', 'review', 'claude', 'owner', 'c', 0, 0, 2)",
        [],
    )?;
    let target = recipient(&tx, "i1", "block:c")?;
    assert!(transfer(&tx, "t", &target).is_err());
    Ok(())
}

#[test]
fn refuses_an_unsettled_delivery_in_either_direction_or_a_waiter() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = world(dir.path())?;
    let target = recipient(store.conn(), "i1", "block:c")?;
    for change in [
        "UPDATE task SET released_at = 1",
        "UPDATE task_round SET waiter_pid = 55",
        "INSERT INTO request (id, task_id, round, text) VALUES ('q', 't', 1, 'more')",
        "INSERT INTO notice (id, task_id, round, kind, created_at, state)
           VALUES ('n', 't', 1, 'finished', 1, 'pending')",
        "INSERT INTO notice (id, task_id, round, kind, created_at, sent_at, state)
           VALUES ('n', 't', 1, 'finished', 1, 2, 'unknown')",
    ] {
        let tx = store.write()?;
        tx.execute(change, [])?;
        assert!(transfer(&tx, "t", &target).is_err(), "{change}");
        let owner: String =
            tx.query_row("SELECT owner_native_id FROM task WHERE id = 't'", [], |r| {
                r.get(0)
            })?;
        assert_eq!(owner, "owner");
    }
    Ok(())
}
