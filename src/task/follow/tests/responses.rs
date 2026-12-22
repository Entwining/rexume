use super::*;
use crate::store::now_ms;
use crate::task::blocked::{EndReason, end_blocked_episodes};
use crate::task::tests::ANSWER;

const ASKED: &str = r#"{"event":"permission","id":"a","title":"Run a command"}"#;
const ANSWERED: &str = r#"{"event":"permission_end","id":"a","outcome":"selected","option":"o1"}"#;

fn position_and_response(store: &Store) -> Result<(i64, Option<String>)> {
    Ok(store.conn().query_row(
        "SELECT t.position, e.input_response FROM task t JOIN blocked_episode e ON e.task_id = t.id",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

#[test]
fn a_response_is_saved_by_the_transaction_that_moves_the_position_past_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[PROMPT, ASKED])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let mut follow = Follow::default();
    store.conn().execute(
        "UPDATE block SET status = 'blocked', status_at = ?1 WHERE lineage = 'b'",
        params![now_ms()],
    )?;
    follow.pass(&mut store, None)?;
    assert_eq!(position_and_response(&store)?, (0, None));

    store
        .conn()
        .execute_batch("UPDATE block SET status = 'working' WHERE lineage = 'b'")?;
    let tx = store.write()?;
    end_blocked_episodes(&tx, "b", EndReason::StatusChanged)?;
    tx.commit()?;
    writeln!(transcript, "{ANSWERED}\n{ANSWER}")?;
    // The daemon stops before the pass goes on to the watch.
    follow.evaluate_open(&mut store, &mut Interest::default())?;
    let past = i64::try_from(transcript.path().metadata()?.len())?;
    let saved = (
        past,
        Some(r#"{"outcome":"selected","option":"o1"}"#.to_owned()),
    );
    assert_eq!(position_and_response(&store)?, saved);
    Follow::default().pass(&mut store, None)?;
    assert_eq!(position_and_response(&store)?, saved);
    Ok(())
}

/// Each episode with its notice's state.
fn episodes(store: &Store) -> Result<String> {
    Ok(store.conn().query_row(
        "SELECT json_group_array(json_array(e.end_reason, e.input_response ->> 'option', n.state))
         FROM blocked_episode e LEFT JOIN notice n ON n.blocked_episode_id = e.id",
        [],
        |row| row.get(0),
    )?)
}

#[test]
fn a_restarted_daemon_ends_the_episode_of_a_response_saved_before_it_stopped() -> Result<()> {
    for turn_ended in [false, true] {
        let dir = tempfile::tempdir()?;
        let mut transcript = record(&[PROMPT, ASKED])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        let mut follow = Follow::default();
        store
            .conn()
            .execute_batch("UPDATE block SET status = 'blocked' WHERE lineage = 'b'")?;
        follow.pass(&mut store, None)?;
        store
            .conn()
            .execute_batch("UPDATE notice SET state = 'sent'")?;

        writeln!(transcript, "{ANSWERED}")?;
        if turn_ended {
            writeln!(transcript, "{ANSWER}")?;
        }
        // The daemon stops before the pass goes on to the watch.
        follow.evaluate_open(&mut store, &mut Interest::default())?;
        assert_eq!(position_and_response(&store)?.0 > 0, turn_ended);
        assert_eq!(episodes(&store)?, r#"[[null,"o1","sent"]]"#);

        Follow::default().pass(&mut store, None)?;
        assert_eq!(
            episodes(&store)?,
            r#"[["input_request_changed","o1","sent"]]"#
        );
    }
    Ok(())
}
