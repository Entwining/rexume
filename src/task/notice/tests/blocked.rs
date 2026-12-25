use super::*;
use crate::task::EndReason;

fn blocked_world(dir: &Path, transcript: &Path, state: &str) -> Result<(Store, UnixListener)> {
    let (store, listener) = notice_world(dir, transcript, state)?;
    store.conn().execute_batch(
        "UPDATE task_round SET state = 'blocked', result = NULL, result_ref = NULL,
           finished_at = NULL;
         INSERT INTO blocked_episode (id, task_id, kind, message, started_at)
           VALUES ('e', 't', 'permission', 'Run the migration?', 0);
         UPDATE notice SET kind = 'blocked', blocked_episode_id = 'e';
         INSERT INTO live (instance_id, live_id, lineage) VALUES ('i1', 'block:w', 'b');",
    )?;
    Ok((store, listener))
}

#[test]
fn a_blocked_notice_waits_for_a_live_waiter_and_goes_once_otherwise() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    store
        .conn()
        .execute("UPDATE notice SET created_at = ?1", params![now_ms()])?;
    store.conn().execute_batch(
        "INSERT INTO request (id, task_id, round, text) VALUES ('q', 't', 1, 'go')",
    )?;
    let alive = i64::from(std::process::id());
    store
        .conn()
        .execute("UPDATE task_round SET waiter_pid = ?1", params![alive])?;
    let mut interest = Interest::default();
    send_due(&mut store, &mut interest)?;
    assert!(interest.pids.contains(&alive));
    assert!(listener.accept().is_err(), "sent past a live waiter");

    store
        .conn()
        .execute_batch("UPDATE task_round SET waiter_pid = NULL")?;
    send_due(&mut store, &mut interest)?;
    send_due(&mut store, &mut interest)?;
    assert_eq!(notice(&store)?.0, "sent");
    let line = read_notice(&listener)?;
    assert!(listener.accept().is_err(), "the notice was sent twice");
    let message = serde_json::from_str::<Value>(&line)?;
    let sent = message["message"]["content"].as_str().unwrap_or_default();
    for part in [
        runtime::token("d").as_str(),
        "\"count\" is blocked on a permission prompt in pane block:w during round 1",
        "it may have been answered since. Read the pane before answering",
        "`rexume task show t --round 1`",
        "request is still pending",
    ] {
        assert!(sent.contains(part), "{part}: {sent}");
    }
    assert!(!sent.contains("Run the migration"), "{sent}");
    assert!(!sent.contains("task ack"), "{sent}");
    Ok(())
}

#[test]
fn notices_of_a_stopped_worker_enter_the_running_turn_of_an_owner_whose_plugin_steers() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    store.conn().execute_batch(
        "UPDATE block SET status = 'working', status_at = 1 WHERE lineage = 'a';
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at) VALUES ('u', 'other', 'claude', 'owner', 'b', 0, 0);
         INSERT INTO task_round (task_id, round, state, created_at, finished_at, result,
           result_ref)
           VALUES ('u', 1, 'failed', 0, 0, NULL, NULL), ('u', 2, 'cancelled', 0, 0, NULL, NULL),
                  ('u', 3, 'completed', 0, 0, 'Done.', 'm1');
         INSERT INTO notice (id, task_id, round, kind, state, created_at)
           VALUES ('f', 'u', 1, 'finished', 'pending', 0), ('c', 'u', 2, 'finished', 'pending', 0),
                  ('r', 'u', 3, 'finished', 'pending', 0);",
    )?;
    let mut interest = Interest::default();
    send_due(&mut store, &mut interest)?;
    assert!(listener.accept().is_err(), "sent to a plugin that waits");

    store.conn().execute_batch(
        "UPDATE occupant SET transport = json_set(transport, '$.steers', json('true'));
         UPDATE block SET status = 'blocked' WHERE lineage = 'a'",
    )?;
    send_due(&mut store, &mut interest)?;
    assert!(listener.accept().is_err(), "sent behind the owner's dialog");

    store
        .conn()
        .execute_batch("UPDATE block SET status = 'working' WHERE lineage = 'a'")?;
    send_due(&mut store, &mut interest)?;
    for id in ["d", "f"] {
        let line = serde_json::from_str::<Value>(&read_notice(&listener)?)?;
        let sent = line["message"]["content"].as_str().unwrap_or_default();
        let steered = format!("{} [steer {id}] Worker task", runtime::token(id));
        assert!(sent.starts_with(&steered), "{sent}");
    }
    store.conn().execute_batch(
        "UPDATE notice SET state = 'pending', sent_at = NULL WHERE id = 'f';
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('u', 4, 'running', 1)",
    )?;
    send_due(&mut store, &mut interest)?;
    assert!(
        listener.accept().is_err(),
        "a result, a cancelled round or a worker that went on steered"
    );
    Ok(())
}

#[test]
fn a_blocked_notice_left_mid_send_stays_unknown_and_unsent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = blocked_world(dir.path(), transcript.path(), "sending")?;
    assert_eq!(restart_daemon(&mut store)?.0, "unknown");
    assert!(listener.accept().is_err(), "the notice was sent again");
    Ok(())
}

#[test]
fn a_failed_send_keeps_a_blocked_notice_only_while_its_episode_goes_on() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, _listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    let failed = ("pending", Some("failed to connect".to_owned()));
    let tx = store.write()?;
    assert!(claim(&tx, "d", None, None, Some(1))?);
    record_send(&tx, "d", failed.clone())?;
    tx.commit()?;
    assert_eq!(
        notice(&store)?,
        ("pending".to_owned(), Some("failed to connect".to_owned()))
    );
    let tx = store.write()?;
    assert!(claim(&tx, "d", None, None, Some(1))?);
    crate::task::blocked::end_blocked_episodes(&tx, "b", EndReason::StatusChanged)?;
    record_send(&tx, "d", failed)?;
    tx.commit()?;
    assert_eq!(
        notice(&store)?,
        (
            "superseded".to_owned(),
            Some(crate::task::blocked::ENDED.to_owned())
        )
    );
    Ok(())
}

#[test]
fn a_blocked_notice_is_listed_only_while_its_episode_lasts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, _listener) = blocked_world(dir.path(), transcript.path(), "sent")?;
    assert_eq!(undelivered(store.conn(), None)?.len(), 1);
    let tx = store.write()?;
    crate::task::blocked::end_blocked_episodes(&tx, "b", EndReason::StatusChanged)?;
    tx.commit()?;
    assert!(undelivered(store.conn(), None)?.is_empty());
    assert_eq!(notice(&store)?.0, "sent");
    let tx = store.write()?;
    tx.execute(&crate::task::blocked::BEGIN, params!["t"])?;
    tx.execute(
        "INSERT INTO blocked_episode (id, task_id, started_at) VALUES ('e2', 't', 5)",
        [],
    )?;
    crate::task::notice::write(&tx, Kind::Blocked, "t", Some(1), 5, Some("e2"))?;
    tx.execute("UPDATE notice SET state = 'sent' WHERE id != 'd'", [])?;
    tx.commit()?;
    let listed = undelivered(store.conn(), None)?;
    assert_eq!(listed.len(), 1);
    assert_ne!(listed[0]["id"], "d");
    Ok(())
}

#[test]
fn a_blocked_notice_goes_before_an_earlier_finished_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = notice_world(dir.path(), transcript.path(), "pending")?;
    store.conn().execute_batch(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at) VALUES ('u', 'other', 'claude', 'owner', 'b', 0, 0);
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('u', 1, 'blocked', 0);
         INSERT INTO blocked_episode (id, task_id, started_at) VALUES ('e', 'u', 1);
         INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at)
           VALUES ('b', 'u', 1, 'blocked', 'e', 'pending', 1);",
    )?;
    send_due(&mut store, &mut Interest::default())?;
    let sent = read_notice(&listener)?;
    assert!(sent.contains(&runtime::token("b")), "{sent}");
    assert!(
        listener.accept().is_err(),
        "the finished notice did not wait its turn"
    );
    Ok(())
}

#[test]
fn a_blocked_notice_names_the_round_open_when_it_is_sent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    store.conn().execute_batch(
        "UPDATE task_round SET state = 'cancelled', finished_at = 1, acked_at = 1;
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('t', 2, 'blocked', 2);
         INSERT INTO request (id, task_id, round, text) VALUES ('q', 't', 2, 'go');",
    )?;
    send_due(&mut store, &mut Interest::default())?;
    let sent = read_notice(&listener)?;
    for part in [
        "during round 2;",
        "`rexume task show t --round 2`",
        "request is still pending",
    ] {
        assert!(sent.contains(part), "{part}: {sent}");
    }
    assert!(!sent.contains("round 1"), "{sent}");
    Ok(())
}

#[test]
fn a_claim_refuses_text_composed_for_a_round_that_ended_since() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, _listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    let tx = store.write()?;
    crate::task::acknowledge::abandon_round(&tx, "t", None)?;
    assert!(
        !claim(&tx, "d", None, None, Some(1))?,
        "composed for round 1"
    );
    assert!(claim(&tx, "d", None, None, None)?);
    Ok(())
}

#[test]
fn a_blocked_notice_names_its_request_without_what_the_request_says() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = tempfile::NamedTempFile::new()?;
    let (mut store, listener) = blocked_world(dir.path(), transcript.path(), "pending")?;
    store.conn().execute_batch(
        r#"UPDATE blocked_episode SET input_request = '{"type":"permission","id":"r7",
             "title":"Run a command","input_preview":"cargo test",
             "options":[{"id":"o1","name":"Allow once"}]}'"#,
    )?;
    send_due(&mut store, &mut Interest::default())?;
    let sent = read_notice(&listener)?;
    for part in [
        "`rexume task show t --round 1`",
        "`blocked.input_request` is request `r7`",
    ] {
        assert!(sent.contains(part), "{part}: {sent}");
    }
    for text in ["Run a command", "cargo test", "o1", "Allow once"] {
        assert!(!sent.contains(text), "{text}: {sent}");
    }
    Ok(())
}
