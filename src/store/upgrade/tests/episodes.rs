use anyhow::Result;
use rusqlite::Connection;

use super::{definitions, fresh};
use crate::store::Store;

#[test]
fn open_upgrades_the_episodes_and_notices_of_versions_12_to_15_as_they_were() -> Result<()> {
    for fixture in [
        include_str!("../../../../tests/fixtures/schema-v12.sql"),
        include_str!("../../../../tests/fixtures/schema-v13.sql"),
        include_str!("../../../../tests/fixtures/schema-v14.sql"),
        include_str!("../../../../tests/fixtures/schema-v15.sql"),
    ] {
        let dir = tempfile::tempdir()?;
        let conn = Connection::open(dir.path().join("state.db"))?;
        conn.execute_batch(fixture)?;
        conn.execute_batch(
            "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
               VALUES ('claude', 'owner', 1, 0);
             INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
               keep_pane, created_at) VALUES ('t', 'x', 'claude', 'owner', 'b', 0, 0);
             INSERT INTO task_round (task_id, round, state, created_at)
               VALUES ('t', 1, 'blocked', 0);
             INSERT INTO blocked_episode (id, task_id, kind, message, status_at, started_at,
               ended_at, end_reason)
               VALUES ('e1', 't', 'question', 'Which?', 4, 5, 10, 'status_changed'),
                 ('e2', 't', 'permission', NULL, 19, 20, NULL, NULL);
             INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at,
               sent_at)
               VALUES ('n1', 't', 1, 'blocked', 'e1', 'sent', 5, 6),
                 ('n2', 't', 1, 'blocked', 'e2', 'pending', 20, NULL);",
        )?;
        drop(conn);
        let store = Store::open(dir.path())?;
        assert_eq!(definitions(store.conn())?, fresh()?);
        let kept: String = store.conn().query_row(
            "SELECT json_array(
               json((SELECT json_group_array(json_array(id, task_id, kind, message, status_at,
                  started_at, ended_at, end_reason, input_request, input_response))
                FROM (SELECT * FROM blocked_episode ORDER BY id))),
               json((SELECT json_group_array(json_array(id, blocked_episode_id, state, sent_at))
                FROM (SELECT * FROM notice ORDER BY id))),
               (SELECT state FROM task_round))",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            kept,
            r#"[[["e1","t","question","Which?",4,5,10,"status_changed",null,null],["e2","t","permission",null,19,20,null,null,null,null]],[["n1","e1","sent",6],["n2","e2","pending",null]],"blocked"]"#
        );
    }
    Ok(())
}

#[test]
fn version_16_keeps_launches_and_snapshots_without_granting_a_close() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let conn = Connection::open(dir.path().join("state.db"))?;
    conn.execute_batch(include_str!("../../../../tests/fixtures/schema-v16.sql"))?;
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at) VALUES ('claude', 'owner', 1, 0);
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane, created_at)
           VALUES ('t', 'x', 'claude', 'owner', 'b', 0, 0);
         INSERT INTO task_start VALUES ('claude','owner','k','t');
         INSERT INTO task_round (task_id, round, state, created_at, finished_at, result, result_ref)
           VALUES ('t', 1, 'completed', 0, 1, 'answer', 'ref');
         INSERT INTO snapshot VALUES ('t',1,'before','tree',NULL,0);
         INSERT INTO notice (id, task_id, round, kind, state, created_at)
           VALUES ('n','t',1,'finished','pending',1);",
    )?;
    drop(conn);
    let store = Store::open(dir.path())?;
    assert_eq!(definitions(store.conn())?, fresh()?);
    let kept: String = store.conn().query_row(
        "SELECT json_array(request_key, release_on_result, result, finished_binding_id, tree, n.state)
         FROM task_start JOIN task_round USING(task_id) JOIN snapshot USING(task_id,round)
         JOIN notice n USING(task_id,round)", [], |row| row.get(0))?;
    assert_eq!(kept, r#"["k",0,"answer",null,"tree","pending"]"#);
    Ok(())
}

#[test]
fn version_17_keeps_the_recorded_owner_without_guessing_a_parent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let conn = Connection::open(dir.path().join("state.db"))?;
    conn.execute_batch(include_str!("../../../../tests/fixtures/schema-v17.sql"))?;
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('codex','main',1,2), ('codex','side',1,1);
         INSERT INTO occupant (block_lineage, runtime, native_id, pid, binding_id, reported_at)
           VALUES ('a','codex','main',1,'binding',2);
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane, created_at)
           VALUES ('t','review','codex','side','b',0,1);
         INSERT INTO task_start (owner_runtime, owner_native_id, request_key, task_id)
           VALUES ('codex','side','review','t');",
    )?;
    drop(conn);
    let store = Store::open(dir.path())?;
    assert_eq!(definitions(store.conn())?, fresh()?);
    let kept: String = store.conn().query_row(
        "SELECT json_array(t.owner_native_id, a.owner_native_id, h.caller_id, h.binding_id)
         FROM task t JOIN task_start a ON a.task_id = t.id CROSS JOIN task_host h",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(kept, r#"["side","side","main","binding"]"#);
    Ok(())
}
