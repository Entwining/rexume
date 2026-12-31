use super::*;

const CARD: &str = r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"codex-worker","turn_id":"turn","item":{"type":"AgentMessage","delivery":"async","id":"q","questions":[{"title":"Which order?"}]}}}"#;

fn with_codex(dir: &Path, transcript: &Path) -> Result<Store> {
    let store = task_world(dir, transcript, None)?;
    store.conn().execute_batch(
        "INSERT INTO live VALUES ('i1','owner','a'),('i1','worker','b');
         INSERT INTO conversation (runtime, native_id, transcript, resumable, reported_at)
           SELECT 'codex','codex-worker',transcript,1,50 FROM conversation WHERE native_id='worker';
         UPDATE occupant SET instance_id='i1';
         UPDATE occupant SET runtime='codex', native_id='codex-worker' WHERE block_lineage='b';
         UPDATE task SET worker_runtime='codex', worker_native_id='codex-worker';",
    )?;
    Ok(store)
}

#[test]
fn a_watch_skips_old_cards_even_when_an_unrelated_record_arrives() -> Result<()> {
    use std::io::Write as _;
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[CARD])?;
    let store = with_codex(dir.path(), transcript.path())?;
    let mut queue = Queue::new()?;
    let mut watch = question::Watch::default();
    watch.follow(
        &mut queue,
        question::worker(store.conn(), "t", 1, ("i1", "a"))?,
    );
    let wal = dir.path().join("state.db-wal");
    writeln!(transcript, "{{}}")?;
    assert!(!watch.wait(&mut queue, &wal, Instant::now() + Duration::from_millis(50))?);
    writeln!(transcript, "{CARD}")?;
    assert!(watch.wait(&mut queue, &wal, Instant::now() + Duration::from_secs(2))?);
    Ok(())
}

#[test]
fn a_card_read_before_a_takeover_or_server_restart_cannot_end_the_wait() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let store = with_codex(dir.path(), transcript.path())?;
    store.conn().execute_batch(crate::task::tests::SIDE_OWNER)?;
    let worker = || question::worker(store.conn(), "t", 1, ("i1", "a"));
    let mut queue = Queue::new()?;
    let mut watch = question::Watch::default();
    watch.follow(&mut queue, worker()?);
    assert!(watch.matches(worker()?.as_ref()));
    for change in [
        "UPDATE occupant SET binding_id='replacement' WHERE block_lineage='a'",
        "UPDATE block SET fg_changes=1 WHERE lineage='b'",
        "UPDATE block SET fg_pid=101 WHERE lineage='b'",
        "UPDATE occupant SET pid=101 WHERE block_lineage='b';
         UPDATE block SET fg_pid=101,status_pid=101 WHERE lineage='b'",
        "UPDATE occupant SET pid=11 WHERE block_lineage='a';
         UPDATE block SET fg_pid=11 WHERE lineage='a'",
        "DELETE FROM live WHERE lineage='a'",
        "UPDATE epoch SET ended_at=5,end_reason='disconnected'",
        "INSERT INTO epoch(instance_id,started_at) VALUES ('i1',6)",
        "UPDATE block SET fg_pid=11 WHERE lineage='a'",
        "UPDATE task_round SET state='blocked'",
    ] {
        store.conn().execute_batch("SAVEPOINT before_change")?;
        store.conn().execute_batch(change)?;
        assert!(!watch.matches(worker()?.as_ref()), "{change}");
        store
            .conn()
            .execute_batch("ROLLBACK TO before_change; RELEASE before_change")?;
    }
    Ok(())
}
