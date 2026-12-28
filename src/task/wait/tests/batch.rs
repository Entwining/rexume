use super::*;

#[test]
fn rejects_an_overflowing_deadline_and_duplicate_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let wait = |ids: &[&str], mode, results, timeout| {
        let ids: Vec<String> = ids.iter().map(|&id| id.to_owned()).collect();
        wait(&path, &ids, mode, results, timeout, vec![])
    };
    assert!(wait(&["t"], WaitMode::One, false, Duration::MAX).is_err());
    assert!(wait(&["t", "t"], WaitMode::Any, false, Duration::ZERO).is_err());
    assert!(wait(&["t"], WaitMode::One, true, Duration::ZERO).is_err());
    assert!(!path.exists());
    Ok(())
}

#[test]
fn results_add_each_finished_round_as_show_prints_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(FINISHED)?;
    store.conn().execute_batch(SECOND)?;
    let mut tasks = [Target::new("t", 1), Target::new("u", 1)];
    let seen = HashSet::new();
    let reason = wait_for(&mut store, &mut tasks, true, Instant::now(), None, &seen)?;
    assert_eq!(
        summary(&store, "i1", &mut tasks, reason, false)?,
        json!({ "version": 1, "reason": "finished", "tasks": [
            {"id":"t","round":1,"state":"completed"},
            {"id":"u","round":1,"state":"running"}
        ] })
    );
    let full = summary(&store, "i1", &mut tasks, reason, true)?;
    let shown = shown(store.conn(), store.dir(), "i1", "t", Some(1))?;
    assert_eq!(shown["result"], "Done.");
    assert_eq!(
        full["tasks"],
        json!([
            {"id":"t","round":1,"state":"completed","task":shown},
            {"id":"u","round":1,"state":"running"}
        ])
    );
    Ok(())
}

fn held(store: &Store) -> Result<i64> {
    Ok(store
        .conn()
        .query_row("SELECT count(waiter_pid) FROM task_round", [], |r| r.get(0))?)
}

const SECOND: &str = "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane, created_at)
    VALUES ('u', 'other', 'claude', 'owner', 'c', 0, 0);
  INSERT INTO task_round (task_id, round, state, created_at) VALUES ('u', 1, 'running', 0);";

const SECOND_FAILED: &str = "BEGIN;
  UPDATE task_round SET state = 'failed', finished_at = 10 WHERE task_id = 'u';
  INSERT INTO notice (id, task_id, round, kind, state, created_at)
    VALUES ('f2', 'u', 1, 'finished', 'pending', 10);
  COMMIT;";

#[test]
fn any_leaves_a_simultaneous_block_for_the_next_wait() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(BLOCKED)?;
    store.conn().execute_batch(SECOND)?;
    store.conn().execute_batch(SECOND_FAILED)?;
    let mut tasks = [Target::new("u", 1), Target::new("t", 1)];
    let check = |store: &mut Store, tasks: &mut [Target], any, seen: &HashSet<String>| {
        wait_for(store, tasks, any, Instant::now(), None, seen)
    };
    let reason = check(&mut store, &mut tasks, true, &HashSet::new())?;
    assert_eq!(reason, Returned::Finished);
    assert_eq!(
        json!(tasks),
        json!([
            {"id":"u","round":1,"state":"failed"},
            {"id":"t","round":1,"state":"blocked","blocked_episode_id":"eb1"}
        ])
    );
    assert_eq!(notice_states(&store)?[0].1, "pending");
    let seen = HashSet::from(["eb1".into()]);
    assert_eq!(
        check(&mut store, &mut tasks, true, &seen)?,
        Returned::Finished
    );
    assert_eq!(
        notice_states(&store)?,
        [taken("blocked"), taken("finished")]
    );
    assert_eq!(
        check(&mut store, &mut tasks, false, &HashSet::new())?,
        Returned::Blocked
    );
    assert_eq!(
        check(&mut store, &mut tasks, false, &seen)?,
        Returned::TimedOut
    );
    assert_eq!(held(&store)?, 0);
    Ok(())
}

#[test]
fn all_keeps_a_finished_notice_pending_until_the_last_round() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(FINISHED)?;
    store.conn().execute_batch(SECOND)?;
    let mut tasks = [Target::new("t", 1), Target::new("u", 1)];
    let until = Instant::now() + Duration::from_secs(5);
    let mut other = Store::open(dir.path())?;
    let waiting = thread::spawn(move || {
        wait_for(&mut other, &mut tasks, false, until, None, &HashSet::new())
    });
    while held(&store)? < 2 {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(notice_states(&store)?[0].1, "pending");
    store.conn().execute_batch(SECOND_FAILED)?;
    let reason = waiting
        .join()
        .map_err(|_| anyhow::anyhow!("the wait panicked"))??;
    assert_eq!(reason, Returned::Finished);
    assert!(Instant::now() < until);
    assert_eq!(
        notice_states(&store)?,
        [taken("finished"), taken("finished")]
    );
    Ok(())
}
