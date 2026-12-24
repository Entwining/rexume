use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::task::tests::task_world;
use server::{MOVED_BACK, SHELL, STARTUP, Server, TYPED, connect};

mod continuation;
mod opened;
mod server;

fn restarted(dir: &Path, a: &str, b: &str) -> Result<(Store, Arc<Mutex<Server>>, Rex)> {
    let store = task_world(dir, &dir.join("worker.jsonl"), None)?;
    store.conn().execute_batch(
        "UPDATE epoch SET ended_at = 1, end_reason = 'disconnected';
         INSERT INTO epoch (id, instance_id, started_at) VALUES (2, 'i2', 2);",
    )?;
    let server = Arc::new(Mutex::new(Server {
        process: HashMap::from([
            ("a".to_owned(), serde_json::from_str(a)?),
            ("b".to_owned(), serde_json::from_str(b)?),
        ]),
        ..Server::default()
    }));
    let rex = connect(&server)?;
    Ok((store, server, rex))
}

fn new_restorer() -> Restorer {
    Restorer::new(vec!["rexume".into(), "gate".into()])
}

fn restore_of(store: &Store, block: &str) -> Result<(String, String, Option<String>)> {
    Ok(store.conn().query_row(
        "SELECT id, state, note FROM restore WHERE block_lineage = ?1",
        params![block],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn foreground_moved(store: &Store) -> Result<()> {
    store
        .conn()
        .execute_batch("UPDATE block SET fg_generation = fg_generation + 1 WHERE lineage = 'a'")?;
    Ok(())
}

#[test]
fn the_gate_is_typed_once_when_the_shell_is_ready() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), STARTUP, SHELL.as_str())?;
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    let (id, state, note) = restore_of(&store, "a")?;
    assert_eq!(
        (state.as_str(), note.as_deref()),
        ("planned", Some("sleep runs in the pane"))
    );
    assert!(restorer.deadline().is_some());
    assert!(restore_of(&store, "b").is_err());

    server
        .lock()
        .unwrap()
        .process
        .insert("a".into(), serde_json::from_str(SHELL.as_str())?);
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert!(server.lock().unwrap().written.iter().all(|(b, _)| b != "a"));
    foreground_moved(&store)?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "typed");
    restorer.reconcile(&mut rex, &mut store, "i2");
    let mut again = new_restorer();
    again.start(&mut rex, &mut store, "i2")?;
    again.reconcile(&mut rex, &mut store, "i2");
    let written: Vec<(String, String)> = server.lock().unwrap().written.clone();
    let into_a: Vec<&String> = written
        .iter()
        .filter(|(b, _)| b == "a")
        .map(|(_, l)| l)
        .collect();
    assert_eq!(into_a, [&format!("\u{5}\u{15} rexume gate {id}\r")]);
    Ok(())
}

#[test]
fn a_detached_pane_is_restored() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), SHELL.as_str(), SHELL.as_str())?;
    server.lock().unwrap().detached.push("a");
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "typed");
    Ok(())
}

#[test]
fn a_shell_still_starting_or_showing_typed_text_at_the_deadline_gets_no_line() -> Result<()> {
    for (startup, note) in [
        (true, pane::STARTING),
        (
            false,
            "text is typed in the pane, or its prompt does not end in a space",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let (mut store, server, mut rex) = restarted(dir.path(), SHELL.as_str(), SHELL.as_str())?;
        server.lock().unwrap().startup = startup;
        server.lock().unwrap().screen = Some(TYPED);
        let mut restorer = new_restorer();
        restorer.start(&mut rex, &mut store, "i2")?;
        restorer.reconcile(&mut rex, &mut store, "i2");
        assert_eq!(restore_of(&store, "a")?.1, "planned");
        assert_eq!(restorer.probe_deadline().is_some(), startup);
        store
            .conn()
            .execute("UPDATE restore SET created_at = 0", [])?;
        restorer.reconcile(&mut rex, &mut store, "i2");
        let (_, state, reason) = restore_of(&store, "a")?;
        assert_eq!((state.as_str(), reason.as_deref()), ("skipped", Some(note)));
        assert!(server.lock().unwrap().written.is_empty());
        assert!(restorer.deadline().is_none());
        assert!(restorer.probe_deadline().is_none());
    }
    Ok(())
}

#[test]
fn the_same_shell_can_reach_its_prompt_without_a_foreground_event() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), SHELL.as_str(), SHELL.as_str())?;
    server.lock().unwrap().startup = true;
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert!(!restorer.startup_changed(&mut rex, restorer.probe_deadline().unwrap()));
    server.lock().unwrap().startup = false;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert!(server.lock().unwrap().written.is_empty());
    assert!(restorer.startup_changed(&mut rex, restorer.probe_deadline().unwrap()));
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "typed");
    assert_eq!(server.lock().unwrap().written.len(), 1);
    Ok(())
}

#[test]
fn a_typed_line_ends_by_its_answer_or_its_gate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), SHELL.as_str(), SHELL.as_str())?;
    server.lock().unwrap().refuse = Some("write");
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "failed");

    let dir = tempfile::tempdir()?;
    let (mut store, server, mut rex) = restarted(dir.path(), SHELL.as_str(), SHELL.as_str())?;
    server.lock().unwrap().disconnect_after = Some("write");
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "typed");
    assert_eq!(server.lock().unwrap().written.len(), 1);
    let mut rex = connect(&server)?;
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    store.conn().execute(
        "UPDATE restore SET typed_at = typed_at - ?1",
        params![millis(CLAIM_WAIT)],
    )?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(restore_of(&store, "a")?.1, "unknown");
    assert_eq!(server.lock().unwrap().written.len(), 1);
    assert!(restorer.deadline().is_none());
    assert!(restorer.probe_deadline().is_none());
    Ok(())
}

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
fn a_pane_held_by_an_earlier_epoch_is_let_go() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _server, mut rex) = restarted(dir.path(), SHELL.as_str(), STARTUP)?;
    store.conn().execute_batch(RETIRED)?;
    new_restorer().start(&mut rex, &mut store, "i2")?;
    assert_eq!(worker_pane(&store)?.0, "closing");
    store
        .conn()
        .execute("UPDATE block SET instance_id = 'i2'", [])?;
    let mut next = new_restorer();
    next.start(&mut rex, &mut store, "i2")?;
    assert_eq!(worker_pane(&store)?.0, "open");
    assert!(next.retired.is_empty());
    Ok(())
}
