use super::*;
use server::MOVED_BACK;

const RETIRED: &str = "UPDATE block SET fg_pid = NULL, last_exit = 0 WHERE lineage = 'b';
         UPDATE task SET result_file = '/r', worker_runtime = NULL, worker_native_id = NULL,
           released_at = 120;
         UPDATE task_round SET state = 'completed', result = 'Done.', result_ref = '/r',
           finished_at = 100, finished_instance_id = 'i1', finished_fg_changes = 0, acked_at = 120;";

fn worker_pane(store: &Store) -> Result<(String, Option<String>)> {
    Ok(store
        .conn()
        .query_row("SELECT pane_state, pane_note FROM task", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?)
}

#[test]
fn a_retired_workers_pane_is_closed_unless_it_is_in_use() -> Result<()> {
    let shell = SHELL.as_str();
    for (shown, screen, focused, detached, refuse, reported, kept) in [
        (shell, None, None, None, None, false, None),
        (shell, None, Some("b"), Some("a"), None, false, None),
        (
            STARTUP,
            None,
            None,
            None,
            None,
            false,
            Some("sleep runs in the pane"),
        ),
        (
            shell,
            Some(MOVED_BACK),
            None,
            None,
            None,
            false,
            Some("typed after the cursor"),
        ),
        (
            shell,
            None,
            Some("b"),
            None,
            None,
            false,
            Some("the worker's pane has focus"),
        ),
        (
            shell,
            None,
            None,
            None,
            Some("input_mode"),
            false,
            Some("refused"),
        ),
        (
            shell,
            None,
            None,
            None,
            None,
            true,
            Some("a conversation was opened in the pane"),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let (mut store, server, mut rex) = restarted(dir.path(), shell, shown)?;
        server.lock().unwrap().focused = focused;
        server.lock().unwrap().detached.extend(detached);
        server.lock().unwrap().screen = screen;
        store.conn().execute_batch(RETIRED)?;
        let mut restorer = new_restorer();
        restorer.start(&mut rex, &mut store, "i2")?;
        if kept.is_none() {
            server.lock().unwrap().startup = true;
            restorer.reconcile(&mut rex, &mut store, "i2");
            assert!(server.lock().unwrap().closed.is_empty());
            server.lock().unwrap().startup = false;
            assert!(restorer.startup_changed(&mut rex, restorer.probe_deadline().unwrap()));
        }
        server.lock().unwrap().disconnect_after = detached.map(|_| "block.close");
        server.lock().unwrap().refuse = refuse;
        if reported {
            let opened = "UPDATE occupant SET instance_id = 'i2' WHERE block_lineage = 'b'";
            store.conn().execute_batch(opened)?;
        }
        restorer.reconcile(&mut rex, &mut store, "i2");
        if detached.is_some() {
            assert_eq!(worker_pane(&store)?.0, "closing");
            restorer.retired[0].until -= millis(PANE_WAIT);
            rex = connect(&server)?;
            restorer.reconcile(&mut rex, &mut store, "i2");
        }
        let Some(kept) = kept else {
            // A lost reply leaves closure for reconciliation to confirm.
            let expected = if detached.is_some() { "kept" } else { "closed" };
            assert_eq!(worker_pane(&store)?.0, expected);
            assert_eq!(server.lock().unwrap().closed, ["b"]);
            continue;
        };
        assert_eq!(worker_pane(&store)?.0, "closing");
        restorer.retired[0].until -= millis(PANE_WAIT);
        restorer.reconcile(&mut rex, &mut store, "i2");
        let (state, note) = worker_pane(&store)?;
        assert_eq!(state, "kept");
        assert!(note.is_some_and(|n| n.contains(kept)), "{kept}");
        assert!(server.lock().unwrap().closed.is_empty());
        assert!(restorer.retired.is_empty());
    }
    Ok(())
}

#[test]
fn a_move_while_disconnected_prevents_retirement_before_the_baseline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), STARTUP, SHELL.as_str())?;
    store.conn().execute_batch(RETIRED)?;
    store.conn().execute(
        "UPDATE block SET session_id = 'source' WHERE lineage = 'b'",
        [],
    )?;
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    assert_eq!(worker_pane(&store)?.0, "kept");
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert!(server.lock().unwrap().closed.is_empty());
    Ok(())
}

#[test]
fn a_pane_held_by_an_earlier_epoch_is_let_go() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _server, mut rex) = restarted(dir.path(), SHELL.as_str(), STARTUP)?;
    store.conn().execute_batch(RETIRED)?;
    let planned = new_restorer().start(&mut rex, &mut store, "i2")?;
    assert_eq!(worker_pane(&store)?.0, "closing");
    assert!(!planned.contains("b"));
    store
        .conn()
        .execute("UPDATE block SET instance_id = 'i2'", [])?;
    let mut next = new_restorer();
    next.start(&mut rex, &mut store, "i2")?;
    assert_eq!(worker_pane(&store)?.0, "open");
    assert!(next.retired.is_empty());
    Ok(())
}
