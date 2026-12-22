use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};

use super::*;
use crate::store::{SCHEMA_VERSION, now_ms};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    (dir, store)
}

fn old() -> i64 {
    now_ms() - i64::try_from(RETENTION.as_millis()).unwrap() - 1
}

fn strings(store: &Store, sql: &str) -> Vec<String> {
    let mut statement = store.conn().prepare(sql).unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn archived(store: &Store, entity_type: &str, id: &str) -> Result<(i64, i64, Value)> {
    let (version, archived_at, data): (i64, i64, String) = store.conn().query_row(
        "SELECT version, archived_at, data FROM archive WHERE entity_type = ?1 AND entity_id = ?2",
        params![entity_type, id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok((version, archived_at, serde_json::from_str(&data)?))
}

fn tasks(store: &Store) -> Result<()> {
    store.conn().execute_batch(&format!(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'owner', 1, 0);
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at, released_at)
           VALUES ('old', 'x', 'claude', 'owner', 'b1', 0, 0, {old}),
             ('open', 'x', 'claude', 'owner', 'b2', 0, 0, NULL),
             ('recent', 'x', 'claude', 'owner', 'b3', 0, 0, NULL),
             ('watched', 'x', 'claude', 'owner', 'b4', 0, 0, NULL);
         INSERT INTO task_round (task_id, round, state, finished_at, acked_at, created_at,
           result_ref, result)
           VALUES ('old', 1, 'completed', {old}, {old}, 0, 'm1', 'the answer'),
             ('old', 2, 'dropped', {old}, NULL, 0, NULL, NULL),
             ('open', 1, 'running', NULL, NULL, 0, NULL, NULL),
             ('open', 2, 'dropped', {old}, {old}, 0, NULL, NULL),
             ('recent', 1, 'failed', {old}, {now}, 0, NULL, NULL),
             ('recent', 2, 'dropped', {old}, {old}, 0, NULL, NULL),
             ('watched', 1, 'completed', {old}, {old}, 0, 'm1', 'the answer');
         INSERT INTO request (id, task_id, round, state, text)
           VALUES ('q', 'old', 2, 'superseded', 'go on');
         INSERT INTO blocked_episode (id, task_id, kind, started_at, ended_at, end_reason)
           VALUES ('e2', 'old', NULL, 2, 3, 'round_finished'),
             ('e1', 'old', 'question', 0, 1, 'status_changed');
         INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at,
           sent_at)
           VALUES ('n', 'old', 1, 'finished', NULL, 'accepted', {old}, {old}),
             ('nb', 'old', 1, 'blocked', 'e1', 'sent', 0, 0),
             ('nu', 'old', NULL, 'unread', NULL, 'superseded', {old}, NULL);
         INSERT INTO snapshot (task_id, round, side, tree, note, created_at)
           VALUES ('old', 1, 'before', 'b0', NULL, 0), ('old', 1, 'after', NULL, 'failed', 1);",
        old = old(),
        now = now_ms()
    ))?;
    Ok(())
}

#[test]
fn sweep_archives_a_task_once_all_its_rounds_are_old() -> Result<()> {
    let (_dir, mut store) = store();
    tasks(&store)?;
    let before = document(store.conn(), EntityType::Task, "old")?;
    let now = now_ms();
    sweep(&mut store, "i2", now)?;
    let (version, archived_at, data) = archived(&store, "task", "old")?;
    assert_eq!((version, archived_at), (SCHEMA_VERSION, now));
    assert_eq!(data, before);
    assert_eq!(data["task_round"][0]["result"], "the answer");
    assert_eq!(data["task_round"][1]["round"], 2);
    assert_eq!(data["request"][0]["text"], "go on");
    assert_eq!(data["notice"][0]["id"], "n");
    assert_eq!(data["blocked_episode"][0]["kind"], "question");
    assert_eq!(data["blocked_episode"][1]["id"], "e2");
    assert_eq!(data["snapshot"][0]["note"], "failed");
    assert_eq!(data["snapshot"][1]["tree"], "b0");
    assert_eq!(
        strings(&store, "SELECT id FROM task ORDER BY id"),
        ["open", "recent", "watched"]
    );
    assert_eq!(
        strings(&store, "SELECT task_id FROM task_round GROUP BY task_id"),
        ["open", "recent", "watched"]
    );
    assert!(strings(&store, "SELECT id FROM request").is_empty());
    assert!(strings(&store, "SELECT id FROM notice").is_empty());
    assert!(strings(&store, "SELECT id FROM blocked_episode").is_empty());
    assert!(strings(&store, "SELECT task_id FROM snapshot").is_empty());
    assert_eq!(strings(&store, "SELECT entity_id FROM archive"), ["old"]);
    Ok(())
}

#[test]
fn a_task_s_document_holds_its_worker_s_conversation_when_it_has_one() -> Result<()> {
    let (_dir, mut store) = store();
    tasks(&store)?;
    store.conn().execute_batch(
        "INSERT INTO conversation (runtime, native_id, settings, resumable, reported_at)
           VALUES ('omp', 'worker', '{\"model\":\"m\"}', 1, 0);
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           worker_runtime, worker_native_id, created_at, released_at)
           VALUES ('bound', 'x', 'claude', 'owner', 'b5', 0, 'omp', 'worker', 0, 0);
         INSERT INTO task_round (task_id, round, state, finished_at, created_at)
           VALUES ('bound', 1, 'cancelled', 0, 0);",
    )?;
    let gone = "DELETE FROM conversation WHERE native_id = 'worker'";
    assert!(
        store.conn().execute(gone, []).is_err(),
        "gone before its task"
    );
    sweep(&mut store, "i2", now_ms())?;
    assert_eq!(
        archived(&store, "task", "old")?.2["conversation"],
        json!([])
    );
    assert_eq!(
        archived(&store, "task", "bound")?.2["conversation"],
        json!([{ "runtime": "omp", "native_id": "worker", "transcript": null,
            "settings": "{\"model\":\"m\"}", "resumable": 1, "reported_at": 0 }])
    );
    assert_eq!(
        strings(&store, "SELECT native_id FROM conversation"),
        ["owner"]
    );
    Ok(())
}

#[test]
fn an_archived_row_records_the_version_of_the_database_it_was_read_from() -> Result<()> {
    let (_dir, mut store) = store();
    tasks(&store)?;
    let newer = SCHEMA_VERSION + 1;
    store.conn().pragma_update(None, "user_version", newer)?;
    sweep(&mut store, "i2", now_ms())?;
    assert_eq!(archived(&store, "task", "old")?.0, newer);
    Ok(())
}

#[test]
fn a_task_no_longer_expired_is_not_archived() -> Result<()> {
    let (_dir, mut store) = store();
    tasks(&store)?;
    let tx = store.write()?;
    assert_eq!(
        archive(&tx, EntityType::Task, "open", "i2", old() + 1, now_ms())?,
        None
    );
    tx.commit()?;
    assert!(strings(&store, "SELECT entity_id FROM archive").is_empty());
    assert_eq!(
        strings(&store, "SELECT id FROM task WHERE id = 'open'"),
        ["open"]
    );
    Ok(())
}

#[test]
fn sweep_archives_old_restores_and_epochs_of_earlier_instances() -> Result<()> {
    let (_dir, mut store) = store();
    let (old, now) = (old(), now_ms());
    store.conn().execute_batch(&format!(
        "INSERT INTO epoch (id, instance_id, started_at, ended_at, end_reason)
           VALUES (1, 'i0', 0, {old}, 'server_gone'), (2, 'i1', 0, {old}, 'server_gone'),
             (3, 'i3', 0, {now}, 'disconnected');
         INSERT INTO epoch (id, instance_id, host_id, started_at) VALUES (4, 'i2', 'h', {now});
         INSERT INTO block (lineage, instance_id) VALUES ('b-kept', 'i1');
         INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'unused', 1, 0), ('claude', 'restored', 1, 0),
             ('claude', 'expired', 1, 0), ('claude', 'gone', 1, 0);
         INSERT INTO restore (id, instance_id, block_lineage, start, runtime, native_id, plan, state,
           created_at)
           VALUES ('r-old', 'i1', 'b-gone', 'agent', 'claude', 'gone', '{{\"argv\":[]}}', 'skipped',
               {old}),
             ('r-recent', 'i1', 'b-other', 'agent', 'claude', 'restored', '{{}}', 'skipped', {now}),
             ('r-current', 'i2', 'b-now', 'agent', 'claude', 'expired', '{{}}', 'planned', {old});"
    ))?;
    sweep(&mut store, "i2", now)?;
    assert_eq!(
        strings(
            &store,
            "SELECT entity_type || ' ' || entity_id FROM archive ORDER BY 1"
        ),
        ["epoch 1", "restore r-old"]
    );
    assert_eq!(
        archived(&store, "epoch", "1")?.2,
        json!({ "epoch": { "id": 1, "instance_id": "i0", "host_id": null, "daemon_version": null,
            "started_at": 0, "ended_at": old, "end_reason": "server_gone", "error": null } })
    );
    let restore = archived(&store, "restore", "r-old")?.2;
    assert_eq!(restore["restore"]["plan"], r#"{"argv":[]}"#);
    assert_eq!(restore["restore"]["created_at"], old);
    assert_eq!(
        strings(&store, "SELECT CAST(id AS TEXT) FROM epoch ORDER BY id"),
        ["2", "3", "4"]
    );
    assert_eq!(
        strings(&store, "SELECT id FROM restore ORDER BY id"),
        ["r-current", "r-recent"]
    );
    assert_eq!(
        strings(
            &store,
            "SELECT native_id FROM conversation ORDER BY native_id"
        ),
        ["expired", "restored"]
    );
    Ok(())
}

#[test]
fn a_document_over_the_limit_stays_in_use() -> Result<()> {
    let (_dir, mut store) = store();
    let old = old();
    store.conn().execute_batch(&format!(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'big-owner', 1, 0), ('claude', 'small-owner', 1, 0);
         INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane,
           created_at, released_at)
           VALUES ('big', 'x', 'claude', 'big-owner', 'b1', 0, 0, 0),
             ('small', 'x', 'claude', 'small-owner', 'b2', 0, 0, 0);
         INSERT INTO task_round (task_id, round, state, finished_at, acked_at, created_at)
           VALUES ('small', 1, 'cancelled', {old}, {old}, 0);"
    ))?;
    store.conn().execute(
        "INSERT INTO task_round (task_id, round, state, finished_at, acked_at, created_at,
           result_ref, result)
         VALUES ('big', 1, 'completed', ?1, ?1, 0, 'm', ?2)",
        params![old, "x".repeat(DOCUMENT_LIMIT)],
    )?;
    sweep(&mut store, "i2", now_ms())?;
    assert_eq!(strings(&store, "SELECT entity_id FROM archive"), ["small"]);
    assert_eq!(strings(&store, "SELECT id FROM task"), ["big"]);
    assert_eq!(
        strings(&store, "SELECT native_id FROM conversation"),
        ["big-owner"]
    );
    Ok(())
}
