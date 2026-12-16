use std::process::Command;
use std::thread;

use super::*;
use crate::task::tests::{PROMPT, record, task_world};

fn notice_states(store: &Store) -> Result<Vec<(String, String, Option<String>)>> {
    Ok(store
        .conn()
        .prepare("SELECT kind, state, note FROM notice ORDER BY rowid")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn taken(kind: &str) -> (String, String, Option<String>) {
    (
        kind.into(),
        "superseded".into(),
        Some("taken by task wait".into()),
    )
}

const BLOCKED: &str = "BEGIN;
  UPDATE task_round SET state = 'blocked' WHERE task_id = 't';
  INSERT INTO blocked_episode (id, task_id, started_at) VALUES ('eb1', 't', 5);
  INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at)
    VALUES ('b1', 't', 1, 'blocked', 'eb1', 'pending', 5);
  COMMIT;";

const FINISHED: &str = "UPDATE task_round SET state = 'completed', result = 'Done.',
    result_ref = 'm1', finished_at = 9;
  INSERT INTO notice (id, task_id, round, kind, state, created_at)
    VALUES ('f', 't', 1, 'finished', 'pending', 9);";

#[test]
fn a_second_waiter_observes_the_block_without_taking_the_holders_notice() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    store.conn().execute_batch(BLOCKED)?;
    let tx = store.write()?;
    let mut task = Target::new("t", 1);
    stand(&tx, &mut task, 111, None)?;
    stand(&tx, &mut task, 222, None)?;
    assert_eq!(
        decide(&tx, &[task], false, Instant::now(), false, &HashSet::new())?,
        Some(Returned::Blocked)
    );
    tx.commit()?;
    assert_eq!(notice_states(&store)?[0].1, "pending");
    Ok(())
}

#[test]
fn a_wait_replaces_only_the_holder_it_found_gone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let tx = store.write()?;
    let mut task = Target::new("t", 1);
    stand(&tx, &mut task, 333, None)?;
    stand(&tx, &mut task, 222, Some(111))?;
    assert_eq!(task.other_waiter, Some(333));
    stand(&tx, &mut task, 222, Some(333))?;
    assert_eq!(round(&tx, "t", 1)?.0, Some(222));
    Ok(())
}

fn takes_over(dir: &Path, holder_exits: bool) -> Result<()> {
    let transcript = record(&[PROMPT])?;
    let store = task_world(dir, transcript.path(), None)?;
    let mut holder = Command::new("sleep").arg("30").spawn()?;
    store
        .conn()
        .execute("UPDATE task_round SET waiter_pid = ?1", [holder.id()])?;
    let state_dir = dir.to_owned();
    let waiting = thread::spawn(move || -> Result<(Returned, bool)> {
        let mut store = Store::open(&state_dir)?;
        let until = Instant::now() + Duration::from_secs(5);
        let returned = wait_for(
            &mut store,
            &mut [Target::new("t", 1)],
            false,
            until,
            None,
            &HashSet::new(),
        )?;
        Ok((returned, Instant::now() < until))
    });
    thread::sleep(Duration::from_millis(300));
    if holder_exits {
        holder.kill()?;
        holder.wait()?;
    } else {
        store
            .conn()
            .execute("UPDATE task_round SET waiter_pid = NULL", [])?;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while store
        .conn()
        .query_row("SELECT waiter_pid FROM task_round", [], |r| {
            r.get::<_, Option<u32>>(0)
        })?
        != Some(std::process::id())
    {
        assert!(Instant::now() < deadline, "the wait did not take over");
        thread::sleep(Duration::from_millis(10));
    }
    if !holder_exits {
        holder.kill()?;
        holder.wait()?;
    }
    store.conn().execute_batch(BLOCKED)?;
    let (returned, early) = waiting
        .join()
        .map_err(|_| anyhow::anyhow!("the wait panicked"))??;
    assert_eq!(returned, Returned::Blocked);
    assert!(early, "the wait returned only at its deadline");
    assert_eq!(notice_states(&store)?, [taken("blocked")]);
    store
        .conn()
        .query_row("SELECT superseded_at FROM notice", [], |r| {
            r.get::<_, i64>(0)
        })?;
    Ok(())
}

#[test]
fn a_wait_behind_one_that_timed_out_takes_the_round_and_its_notice() -> Result<()> {
    let dir = tempfile::tempdir()?;
    takes_over(dir.path(), false)
}

#[test]
fn a_wait_takes_over_when_the_holder_dies_without_writing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    takes_over(dir.path(), true)
}

mod batch;
mod questions;
