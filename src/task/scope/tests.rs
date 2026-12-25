use super::*;
use crate::rex::{Cli, Rex};
use crate::runtime::Runtime;
use crate::runtime::control::{Operation, Winner};
use crate::store::archive;
use crate::task::tests::{PROMPT, task_world};
use crate::task::{notice, queue, request, turns};

fn actor(lineage: &str, id: &str) -> Caller {
    Caller {
        rex: Rex::Cli(Cli {
            bin: "/unused".into(),
            endpoint: String::new(),
        }),
        instance: "i1".into(),
        asked_at: 1,
        host: None,
        block: format!("block:{lineage}"),
        lineage: lineage.into(),
        runtime: Runtime::Claude,
        native_id: id.into(),
    }
}

fn session(dir: &Path) -> Result<Session> {
    let store = task_world(dir, &dir.join("record"), Some("/out"))?;
    store.conn().execute_batch(
        "INSERT INTO work_scope (id, goal, coordinator, owner_runtime, owner_native_id)
           VALUES ('s', 'check', 'First', 'claude', 'owner');
         INSERT INTO scope_member (task_id, scope_id) VALUES ('t', 's');",
    )?;
    Ok(Session {
        store,
        actor: actor("a", "owner"),
    })
}

const OFFER: &str =
    "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
       VALUES ('claude', 'next', 1, 0);
     INSERT INTO scope_transfer (id, scope_id, generation, from_runtime, from_native_id,
       from_name, to_runtime, to_native_id, to_lineage, to_name, context)
       VALUES ('x', 's', 1, 'claude', 'owner', 'First', 'claude', 'next', 'c', 'Second', 'read evidence');";

#[test]
fn finish_preserves_unaccepted_rounds_and_independent_commitments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let ids = ["t".to_owned()];
    s.record(
        "s",
        "delivery",
        State::Waiting,
        "next requested check",
        Some("draft"),
    )?;
    assert!(
        s.record("s", "delivery", State::Resolved, "sent", None)
            .is_err()
    );
    s.store.conn().execute_batch(
        "UPDATE task_round SET state = 'completed', result = 'ok', result_ref = '/out', finished_at = 5;
         UPDATE task SET keep_pane = 1;"
    )?;
    let view = s.finish("s", &ids)?;
    assert!(view["tasks"][0]["released_at"].is_null());
    assert_eq!(view["outstanding"].as_array().map(Vec::len), Some(2));
    s.store
        .conn()
        .execute("UPDATE task_round SET acked_at = 6", [])?;
    let view = s.finish("s", &ids)?;
    assert!(view["tasks"][0]["released_at"].is_number());
    assert!(view["finished_at"].is_null());
    archive::sweep(&mut s.store, "i1", now_ms())?;
    assert_eq!(s.show("s")?["tasks"][0]["registration"], "registered");
    s.record("s", "delivery", State::Resolved, "sent", Some("receipt"))?;
    let view = s.finish("s", &ids)?;
    assert_eq!(view["items"][0]["revision"], 2);
    assert_eq!(view["tasks"][0]["keep_pane"], 1);
    assert_eq!(view["outstanding"], json!([]));
    assert!(view["finished_at"].is_number());
    assert!(s.record("s", "new", State::Open, "start", None).is_err());
    archive::sweep(&mut s.store, "i1", now_ms())?;
    let again = s.finish("s", &ids)?;
    assert_eq!(again["finished_at"], view["finished_at"]);
    assert_eq!(again["tasks"][0]["registration"], "archived");
    Ok(())
}

#[test]
fn only_a_dead_unregistered_launch_can_be_dismissed_and_its_key_stays_taken() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let tx = s.store.write()?;
    tx.execute(
        "INSERT INTO task_start (owner_runtime,owner_native_id,request_key,task_id) VALUES ('claude','owner','key','p')",
        [],
    )?;
    attach(&tx, &s.actor, Some("s"), "p")?;
    tx.commit()?;
    let held = locks::lock(&locks::directory(dir.path())?, "p", false)?;
    assert!(s.dismiss("s", "p").is_err());
    assert_eq!(s.list()?["reservations"][0]["task"], "p");
    assert_eq!(s.finish("s", &[])?["tasks"][0]["registration"], "reserved");
    drop(held);
    s.dismiss("s", "p")?;
    assert_eq!(s.list()?["reservations"], json!([]));
    assert_eq!(s.show("s")?["tasks"][0]["registration"], "dismissed");
    let tx = s.store.write()?;
    tx.execute(
        "INSERT INTO task_start (owner_runtime,owner_native_id,request_key,task_id) VALUES ('claude','next','key','p2')",
        [],
    )?;
    assert!(insert(&tx, "s", "p2", None).is_err());
    Ok(())
}

#[test]
fn neither_a_worker_awaiting_cleanup_nor_an_active_remote_worker_can_delegate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let tx = s.store.write()?;
    tx.execute_batch(
        "INSERT INTO remote_execution(operation,task_id,lineage,binding) VALUES ('r','r','c','{}');
         UPDATE task SET worker_runtime = 'claude', worker_native_id = 'worker', released_at = 1;
         UPDATE task_round SET state = 'completed', result = 'ok', result_ref = '/out',
           finished_at = 1, acked_at = 1;",
    )?;
    let worker = actor("b", "worker");
    assert!(attach(&tx, &actor("c", "remote"), None, "untracked").is_err());
    assert!(attach(&tx, &worker, None, "late").is_err());
    tx.execute(
        "UPDATE task SET pane_state = 'kept', pane_note = 'in use'",
        [],
    )?;
    can_delegate(&tx, &worker)?;
    Ok(())
}

#[test]
fn a_one_shot_worker_cannot_delegate_and_its_released_answer_still_needs_attention() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    s.actor = actor("b", "worker");
    s.store.conn().execute_batch(
        "INSERT INTO task_start (owner_runtime,owner_native_id,request_key,task_id,release_on_result)
         VALUES ('claude','owner','build','t',1);"
    )?;
    assert!(s.create("Worker", "follow up").is_err());
    let tx = s.store.write()?;
    tx.execute(
        "UPDATE task SET worker_runtime = 'claude', worker_native_id = 'worker'",
        [],
    )?;
    assert!(attach(&tx, &s.actor, None, "child").is_err());
    tx.execute_batch(
        "UPDATE task_round SET state='completed', result='ok', result_ref='/out', finished_at=1;
         UPDATE task SET released_at=2;",
    )?;
    tx.commit()?;
    s.actor = actor("a", "owner");
    let view = s.finish("s", &["t".into()])?;
    assert_eq!(
        view["outstanding"],
        json!([{"task":"t","round":1,"state":"unacknowledged"}])
    );
    assert!(view["finished_at"].is_null());
    s.store
        .conn()
        .execute("UPDATE task_round SET acked_at=3", [])?;
    assert!(s.finish("s", &[])?["finished_at"].is_number());
    Ok(())
}

#[test]
fn an_abandoned_run_must_exit_before_its_scope_can_release_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let tx = s.store.write()?;
    crate::task::acknowledge::abandon_round(&tx, "t", None)?;
    assert!(acknowledge::can_release(&tx, "t", None, true).is_err());
    tx.execute(
        "UPDATE block SET fg_pid=NULL, last_exit=0 WHERE lineage='b'",
        [],
    )?;
    acknowledge::can_release(&tx, "t", None, true)
}

#[test]
fn explicit_release_preserves_the_uncertain_receipt_and_the_closed_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let s = session(dir.path())?;
    let conn = s.store.conn();
    conn.execute_batch(
        "UPDATE task SET result_file=NULL, worker_runtime='claude', worker_native_id='worker';
         UPDATE task_round SET state='cancelled', finished_at=1;
         INSERT INTO request (id,task_id,round,state,text) VALUES ('q','t',1,'sent','review');",
    )?;
    assert!(acknowledge::can_release(conn, "t", None, false).is_err());
    acknowledge::can_release(conn, "t", None, true)?;
    std::fs::write(dir.path().join("record"), format!("{PROMPT}\n"))?;
    let record = turns(conn, dir.path(), "t")?.context("expected the worker's record")?;
    assert!(acknowledge::can_release(conn, "t", Some(&record), true).is_err());
    conn.execute("UPDATE task SET pane_state='closed', pane_closed_at=2", [])?;
    acknowledge::can_release(conn, "t", Some(&record), true)?;
    conn.execute("UPDATE request SET state='unknown'", [])?;
    assert!(acknowledge::can_release(conn, "t", Some(&record), true).is_err());
    Ok(())
}

#[test]
fn a_child_stays_with_its_delegator_and_the_old_notice_stays_with_its_recipient() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let worker = actor("b", "worker");
    let tx = s.store.write()?;
    tx.execute_batch(
        "UPDATE task SET worker_runtime = 'claude', worker_native_id = 'worker';
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane, created_at)
           VALUES ('child','review','claude','worker','d',0,1);
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('child',1,'running',0);
         INSERT INTO notice (id, task_id, round, kind, created_at, sent_at, state)
           VALUES ('old','t',1,'finished',1,2,'unknown');"
    )?;
    attach(&tx, &worker, None, "child")?;
    assert!(acknowledge::can_release(&tx, "t", None, true).is_err());
    tx.execute_batch(OFFER)?;
    tx.commit()?;
    assert_eq!(s.show("s")?["tasks"][0]["parent"], "t");
    s.actor = worker;
    assert_eq!(s.list()?["assignments"][0]["coordinator"], "First");
    assert!(s.show("s").is_err());
    s.actor = actor("c", "next");
    assert_eq!(s.show("s")?["transfers"][0]["context"], "read evidence");
    let tx = s.store.write()?;
    tx.execute(
        "UPDATE scope_transfer SET state = 'accepted', decided_at = 3",
        [],
    )?;
    transfer::replace(&tx, "s", "x")?;
    let recipient: String = tx.query_row(notice::receipt::SENT, [], |r| r.get(3))?;
    assert_eq!(recipient, "owner");
    tx.commit()?;
    assert_eq!(s.show("s")?["generation"], 2);
    assert!(owned(s.store.conn(), "child", &s.actor).is_err());
    owned(s.store.conn(), "child", &actor("b", "worker"))?;
    owned(s.store.conn(), "t", &s.actor)?;
    s.actor = actor("a", "owner");
    assert!(s.show("s").is_err());
    assert!(owned(s.store.conn(), "t", &s.actor).is_err());
    assert_eq!(s.status("x")?["state"], "accepted");
    Ok(())
}

#[test]
fn a_declined_offer_unfreezes_exactly_the_first_queued_request() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let tx = s.store.write()?;
    queue::add(&tx, "t", 2, "one")?;
    queue::add(&tx, "t", 3, "two")?;
    tx.execute_batch(OFFER)?;
    tx.execute(
        "UPDATE task_round SET state = 'failed', finished_at = 1 WHERE round = 1",
        [],
    )?;
    queue::advance(&tx, "t", None)?;
    assert_eq!(queue::rounds(&tx, "t")?, [2, 3]);
    assert!(owned(&tx, "t", &s.actor).is_err());
    assert!(attach(&tx, &s.actor, Some("s"), "later").is_err());
    tx.commit()?;
    s.actor = actor("c", "next");
    assert_eq!(s.decide("x", false)?["state"], "aborted");
    assert!(s.decide("x", true).is_err());
    assert_eq!(queue::rounds(s.store.conn(), "t")?, [3]);
    assert!(s.show("s").is_err());
    s.actor = actor("a", "owner");
    owned(s.store.conn(), "t", &s.actor)?;
    assert_eq!(s.show("s")?["generation"], 1);
    Ok(())
}

#[test]
fn dispatch_stops_at_the_claim_and_uncertain_effects_block_transfer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let tx = s.store.write()?;
    tx.execute_batch(
        "UPDATE task SET worker_runtime = 'claude', worker_native_id = 'worker', result_file = NULL;
         INSERT INTO request (id,task_id,round,text) VALUES ('q','t',1,'check');"
    )?;
    tx.execute("UPDATE block SET status = 'done' WHERE lineage = 'a'", [])?;
    tx.query_row(notice::send::READY_OWNER, params!["t", false], |_| Ok(()))?;
    tx.execute_batch(OFFER)?;
    assert_eq!(tx.execute(&request::CLAIM, params!["q", 3])?, 0);
    assert!(
        tx.query_row(notice::send::READY_OWNER, params!["t", false], |_| Ok(()))
            .optional()?
            .is_none()
    );
    tx.execute("UPDATE request SET state = 'unknown'", [])?;
    assert!(transfer::replace(&tx, "s", "x").is_err());
    tx.commit()?;
    let op = Operation::cancel_of(&Runtime::Claude.control_dir(dir.path(), "worker"), "turn");
    op.intend(None)?;
    assert!(acknowledge::settled_controls(s.store.conn(), dir.path(), "t").is_err());
    let claim = op.claim(Winner::Owner)?.context("missing claim")?;
    assert!(acknowledge::settled_controls(s.store.conn(), dir.path(), "t").is_err());
    claim.over()?;
    acknowledge::settled_controls(s.store.conn(), dir.path(), "t")?;
    Ok(())
}
