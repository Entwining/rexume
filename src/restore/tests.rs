use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::task::tests::task_world;
use server::{SHELL, STARTUP, Server, TYPED, connect};

mod continuation;
mod opened;
mod retired;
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
