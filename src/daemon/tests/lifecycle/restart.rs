use super::*;

fn interrupted(store: &Store) -> Result<()> {
    store.conn().execute_batch(
        "UPDATE epoch SET ended_at = 100, end_reason = 'server_gone';
         INSERT INTO epoch (instance_id,started_at) VALUES ('i2',110);
         UPDATE occupant SET pid_name = 'claude';
         UPDATE block SET status_name = 'claude';",
    )?;
    Ok(())
}

#[test]
fn undo_continues_only_a_turn_visible_at_shutdown_and_not_taken_over() -> Result<()> {
    for (hidden_before_stop, taken_over, expected) in [
        (false, false, "continue"),
        (true, false, "agent"),
        (false, true, "agent"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut transcript = record(&[PROMPT])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        placed(&store)?;
        if hidden_before_stop {
            observe(&mut store, &mut View::new("i1"), None, None, "not_found")?;
        }
        interrupted(&store)?;
        let mut view = View::new("i2");
        observe(&mut store, &mut view, None, None, "not_found")?;
        if taken_over {
            // The other pane is gone. Its report and completed turn remain.
            store.conn().execute(
                "UPDATE block SET reopened_elsewhere = 1 WHERE lineage = 'b'",
                [],
            )?;
            writeln!(transcript, "{}", crate::task::tests::PROMPT_2)?;
            writeln!(transcript, "{}", ANSWER.replace("p1", "p2"))?;
        }
        let undo = json!({"event":"session_view_changed","session_id":"destination"});
        let target = ("destination", json!({"foreground":{"pid":101}}));
        observe(&mut store, &mut view, Some(undo), Some(target), "resolved")?;
        let start: String = store.conn().query_row(
            "SELECT start FROM restore WHERE block_lineage = 'b'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(start, expected);
    }
    Ok(())
}

#[test]
fn a_partial_listing_followed_by_a_transfer_keeps_the_previous_foreground() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    interrupted(&store)?;
    store
        .conn()
        .execute("INSERT INTO live VALUES ('i2','b','b')", [])?;
    let mut view = View::new("i2");
    observe(&mut store, &mut view, None, None, "not_found")?;
    let closed = json!({"event":"block_closed", "session_id":"home",
                        "payload":{"block_id":"b","reason":"request"}});
    observe(&mut store, &mut view, Some(closed), None, "not_found")?;
    assert!(view.deadline().is_some());
    let previous: i64 = store.conn().query_row(
        "SELECT fg_pid FROM block WHERE lineage = 'b' AND instance_id = 'i1'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(previous, 100);
    Ok(())
}

#[test]
fn only_a_pane_still_held_for_retirement_skips_its_restore() -> Result<()> {
    for (moved, hidden, expected) in [
        (false, false, "closing"),
        (true, false, "kept"),
        (false, true, "kept"),
        (true, true, "kept"),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT, ANSWER])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        placed(&store)?;
        interrupted(&store)?;
        store.conn().execute_batch(
            "UPDATE task_round SET state = 'completed', result = 'Done.', result_ref = 'm1', finished_at = 70;
             UPDATE task SET released_at = 80, pane_state = 'closing';",
        )?;
        if !moved {
            store.conn().execute(
                "UPDATE block SET session_id = 'destination', window_id = NULL WHERE lineage = 'b'",
                [],
            )?;
        }
        let mut view = View::new("i2");
        if hidden {
            observe(&mut store, &mut view, None, None, "not_found")?;
        }
        let undo = json!({"event":"session_view_changed","session_id":"destination"});
        let target = ("destination", json!({"foreground":{"pid":101}}));
        observe(
            &mut store,
            &mut view,
            hidden.then_some(undo),
            Some(target),
            "resolved",
        )?;
        let state: String = store
            .conn()
            .query_row("SELECT pane_state FROM task", [], |r| r.get(0))?;
        assert_eq!(state, expected);
        assert_eq!(view.planned, expected == "kept");
    }
    Ok(())
}

#[test]
fn archiving_cannot_drop_an_undoable_worker_across_reconnects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    interrupted(&store)?;
    store.conn().execute_batch(
        "UPDATE task_round SET state = 'failed', finished_at = 1;
         UPDATE task SET released_at = 2;",
    )?;
    let mut view = View::new("i2");
    observe(&mut store, &mut view, None, None, "not_found")?;
    assert!(view.deadline().is_some());
    crate::store::archive::sweep(&mut store, "i2", crate::store::now_ms())?;
    let mut view = View::new("i2");
    observe(&mut store, &mut view, None, None, "not_found")?;
    let tx = store.write()?;
    crate::store::sweep(&tx, "i2")?;
    tx.commit()?;
    assert!(view.deadline().is_some());
    assert!(since(&store)?.is_some());
    store
        .conn()
        .execute("UPDATE block SET missing_since = 0 WHERE lineage = 'b'", [])?;
    observe(
        &mut store,
        &mut view,
        Some(json!({"event":"session_destroyed"})),
        None,
        "not_found",
    )?;
    assert!(view.deadline().is_none());
    crate::store::archive::sweep(&mut store, "i2", crate::store::now_ms())?;
    let tasks: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM task", [], |r| r.get(0))?;
    assert_eq!(tasks, 0);
    Ok(())
}
