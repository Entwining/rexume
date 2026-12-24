use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::net::UnixStream;

use anyhow::Result;
use serde_json::{Value, json};

use super::View;
use crate::rex::{Pipe, Rex};
use crate::store::Store;
use crate::task::Follow;
use crate::task::tests::{ANSWER, PROMPT, record, task_world};

mod restart;

// Each connection sees the same server instance. A missing session can be
// absent from both session.list and target.resolve until the client undoes it.
fn observe(
    store: &mut Store,
    view: &mut View,
    event: Option<Value>,
    target: Option<(&'static str, Value)>,
    status: &'static str,
) -> Result<()> {
    let (ours, theirs) = UnixStream::pair()?;
    let (destination, process) = target.unzip();
    let server = std::thread::spawn(move || -> Result<()> {
        let mut out = &theirs;
        for line in BufReader::new(theirs.try_clone()?).lines() {
            let request: Value = serde_json::from_str(&line?)?;
            let result = match request["method"].as_str() {
                Some("session.list") => json!({"sessions":[{"session_id":"home"}]}),
                Some("session.list_blocks") if request["params"]["session_id"] == "home" => {
                    json!({"blocks":[{"block_id":"a","window_id":"w"}]})
                }
                Some("session.list_blocks") => {
                    assert_eq!(request["params"]["session_id"], destination.unwrap());
                    json!({"blocks":[{"block_id":"b","placement":"detached"}]})
                }
                Some("target.resolve") => {
                    assert_eq!(request["params"]["queries"], json!(["b"]));
                    json!({"results":[{"status":status, "target":{"session_id":destination,"block_id":"b"}}]})
                }
                Some("block.method") if request["params"]["method"] == "process" => {
                    if request["params"]["block_id"] == "b" {
                        process.clone().unwrap()
                    } else {
                        json!({"foreground":{"pid":10}})
                    }
                }
                Some("block.method") => json!({"records":[]}),
                _ => panic!("unexpected request {request}"),
            };
            writeln!(out, "{}", json!({"id":request["id"],"result":result}))?;
        }
        Ok(())
    });
    let mut rex = Rex::Pipe(Pipe::new(ours)?);
    let result = if let Some(event) = event {
        view.handle(store, &event)?;
        view.flush(&mut rex, store).map(|_| ())
    } else {
        view.baseline(&mut rex, store, Default::default())
    };
    drop(rex);
    server.join().unwrap()?;
    result
}

fn placed(store: &Store) -> Result<()> {
    store.conn().execute_batch(
        "INSERT INTO live (instance_id,live_id,lineage) VALUES ('i1','a','a'),('i1','b','b');
         UPDATE block SET session_id = 'home', window_id = 'w';",
    )?;
    Ok(())
}

fn since(store: &Store) -> Result<Option<i64>> {
    Ok(store.conn().query_row(
        "SELECT missing_since FROM block WHERE lineage = 'b'",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn a_source_close_resolves_the_destination_before_its_creation_event() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    let event = json!({"event":"block_closed","session_id":"home",
                       "payload":{"block_id":"b","reason":"request"}});
    let mut view = View::new("i1");
    observe(
        &mut store,
        &mut view,
        Some(event),
        Some(("destination", json!({"foreground":{"pid":100}}))),
        "resolved",
    )?;
    assert!(view.deadline().is_none());
    assert!(store.conn().query_row(
        "SELECT session_id = 'destination' AND window_id IS NULL AND missing_since IS NULL
           AND pane_state = 'kept' AND state = 'running' AND fg_pid = 100
         FROM block JOIN task ON lineage = worker_lineage JOIN task_round ON task_id = task.id",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

#[test]
fn a_transfer_followed_by_an_undoable_close_keeps_the_live_child() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    let pid = std::process::id();
    store
        .conn()
        .execute("UPDATE block SET child_pid = ?1 WHERE lineage = 'b'", [pid])?;
    let mut view = View::new("i1");
    let closed = json!({"event":"block_closed", "session_id":"home",
                        "payload":{"block_id":"b","reason":"request"}});
    observe(&mut store, &mut view, Some(closed), None, "not_found")?;
    assert!(since(&store)?.is_some());
    let undo = json!({"event":"session_view_changed","session_id":"destination"});
    let process = json!({"foreground":{"pid":100},"child":{"pid":pid}});
    observe(
        &mut store,
        &mut view,
        Some(undo),
        Some(("destination", process)),
        "resolved",
    )?;
    assert!(view.deadline().is_none());
    assert!(store.conn().query_row(
        "SELECT session_id = 'destination' AND missing_since IS NULL AND pane_state = 'kept'
           AND state = 'running' FROM block JOIN task ON lineage = worker_lineage
             JOIN task_round ON task_id = task.id",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

#[test]
fn reconnect_waits_for_the_exit_code_of_a_run_that_finished_while_hidden() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let answer = dir.path().join("answer");
    std::fs::write(&answer, "Saved.")?;
    let mut store = task_world(
        dir.path(),
        transcript.path(),
        Some(answer.to_str().unwrap()),
    )?;
    placed(&store)?;
    store.conn().execute(
        "UPDATE block SET child_pid = ?1 WHERE lineage = 'b'",
        [i32::MAX],
    )?;
    let mut view = View::new("i1");
    let mut follow = Follow::default();
    follow.instance_started(&mut store, "i1")?;
    observe(&mut store, &mut view, None, None, "not_found")?;
    follow.pass(&mut store, None)?;
    assert!(view.deadline().is_some());
    assert!(view.children().next().is_none());
    assert!(store.conn().query_row(
        "SELECT state = 'running' AND result IS NULL FROM task_round",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    let undo = json!({"event":"session_view_changed","session_id":"home"});
    let process = json!({"last_exit":{"exit_code":0}});
    observe(
        &mut store,
        &mut view,
        Some(undo),
        Some(("destination", process)),
        "resolved",
    )?;
    follow.pass(&mut store, None)?;
    assert!(view.deadline().is_none());
    assert!(store.conn().query_row(
        "SELECT state = 'completed' AND result = 'Saved.' FROM task_round",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

#[test]
fn reconnect_keeps_the_original_hold_and_a_failed_lookup_cannot_expire_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    let mut view = View::new("i1");
    let event = json!({"event":"session_view_changed", "session_id":"home"});
    observe(&mut store, &mut view, Some(event), None, "not_found")?;
    let first = since(&store)?.unwrap();
    assert!(view.deadline().is_some());
    let mut again = View::new("i1");
    observe(&mut store, &mut again, None, None, "not_found")?;
    assert_eq!(since(&store)?, Some(first));
    Follow::default().pass(&mut store, None)?;
    store
        .conn()
        .execute("UPDATE block SET missing_since = 0 WHERE lineage = 'b'", [])?;
    assert!(observe(&mut store, &mut again, None, None, "pending").is_err());
    assert_eq!(since(&store)?, Some(0));
    observe(&mut store, &mut again, None, None, "not_found")?;
    assert!(again.deadline().is_none());
    assert!(store.conn().query_row(
        "SELECT pane_state = 'closed' AND state = 'completed' AND result = 'Done.'
         FROM task JOIN task_round ON task.id = task_id",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

#[test]
fn a_hidden_worker_keeps_its_binding_and_deadline_across_reconnects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    placed(&store)?;
    store
        .conn()
        .execute("UPDATE block SET child_pid = 100 WHERE lineage = 'b'", [])?;
    let mut view = View::new("i2");
    observe(&mut store, &mut view, None, None, "not_found")?;
    let first = since(&store)?.unwrap();
    assert_eq!(view.children().count(), 0);
    for instance in ["i2", "i3"] {
        let tx = store.write()?;
        crate::store::sweep(&tx, "i2")?;
        tx.commit()?;
        view = View::new(instance);
        observe(&mut store, &mut view, None, None, "not_found")?;
        assert_eq!(since(&store)?, Some(first));
    }
    store
        .conn()
        .execute("UPDATE block SET missing_since = 0 WHERE lineage = 'b'", [])?;
    let destroyed = json!({"event":"session_destroyed"});
    observe(&mut store, &mut view, Some(destroyed), None, "not_found")?;
    assert!(view.deadline().is_none());
    let state: String = store
        .conn()
        .query_row("SELECT pane_state FROM task", [], |r| r.get(0))?;
    assert_eq!(state, "closed");
    Ok(())
}

#[test]
fn a_remote_foreground_needs_no_local_child_probe() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    store.conn().execute(
        "INSERT INTO epoch (instance_id, host_id, started_at) VALUES ('i1','local',0)",
        [],
    )?;
    let (ours, theirs) = UnixStream::pair()?;
    let server = std::thread::spawn(move || -> Result<Vec<String>> {
        let mut out = &theirs;
        let mut calls = Vec::new();
        for line in BufReader::new(theirs.try_clone()?).lines() {
            let request: Value = serde_json::from_str(&line?)?;
            let method = request["method"].as_str().unwrap();
            calls.push(method.to_owned());
            let result = match method {
                "session.list" => json!({"sessions":[{"session_id":"home"}]}),
                "session.list_blocks" => json!({"blocks":[{"block_id":"b","host_id":"other"}]}),
                "block.method" if request["params"]["method"] == "process" => {
                    json!({"foreground":{"pid":100},"child":{"pid":100}})
                }
                "block.method" => json!({"records":[]}),
                _ => panic!("unexpected request {request}"),
            };
            writeln!(out, "{}", json!({"id":request["id"],"result":result}))?;
        }
        Ok(calls)
    });
    let mut rex = Rex::Pipe(Pipe::new(ours)?);
    let mut view = View::new("i1");
    view.baseline(&mut rex, &mut store, Default::default())?;
    let event = json!({"event":"process_changed","session_id":"home","block_id":"b",
                       "payload":{"foreground":{"pid":101}}});
    view.handle(&mut store, &event)?;
    assert!(!view.flush(&mut rex, &mut store)?);
    view.handle(
        &mut store,
        &json!({"event":"block_created","session_id":"home"}),
    )?;
    assert!(view.flush(&mut rex, &mut store)?);
    drop(rex);
    assert_eq!(
        server.join().unwrap()?,
        [
            "session.list",
            "session.list_blocks",
            "block.method",
            "block.method",
            "session.list_blocks"
        ]
    );
    Ok(())
}
