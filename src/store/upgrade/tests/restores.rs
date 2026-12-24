use anyhow::Result;
use rusqlite::Connection;

use super::{definitions, fresh};
use crate::store::Store;

#[test]
fn an_upgrade_keeps_evidence_of_a_takeover_before_the_first_reconnect() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let conn = Connection::open(dir.path().join("state.db"))?;
    conn.execute_batch(include_str!("../../../../tests/fixtures/schema-v16.sql"))?;
    conn.execute_batch(
        "INSERT INTO epoch (instance_id, started_at, ended_at, end_reason)
           VALUES ('i1', 1, 100, 'server_gone');
         INSERT INTO block (lineage, instance_id)
           VALUES ('a', 'i1'), ('b', 'i1'), ('c', 'i1'), ('d', 'i1');
         INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'before', 1, 90), ('claude', 'other', 1, 120),
                  ('claude', 'same', 1, 120), ('claude', 'early', 1, 90);
         INSERT INTO occupant (block_lineage, runtime, native_id, instance_id, pid, reported_at)
           VALUES ('a', 'claude', 'before', 'i1', 10, 50), ('b', 'claude', 'other', 'i1', 20, 50),
                  ('c', 'claude', 'same', 'i2', 30, 120), ('d', 'claude', 'early', 'i1', 40, 50),
                  ('e', 'claude', 'before', 'i1', 50, 90), ('f', 'claude', 'early', 'i2', 60, 90);",
    )?;
    drop(conn);
    let store = Store::open(dir.path())?;
    let moved: String = store.conn().query_row(
        "SELECT group_concat(lineage ORDER BY lineage) FROM block WHERE reopened_elsewhere",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(moved, "b,d");
    Ok(())
}

/// Version 14 added a state to `restore`'s `CHECK`, which an upgrade rebuilds from each version that
/// has the table, by way of each of the upgrade's paths.
#[test]
fn open_upgrades_restores_of_versions_7_to_14_as_they_were() -> Result<()> {
    for fixture in [
        include_str!("../../../../tests/fixtures/schema-v7.sql"),
        include_str!("../../../../tests/fixtures/schema-v11.sql"),
        include_str!("../../../../tests/fixtures/schema-v13.sql"),
        include_str!("../../../../tests/fixtures/schema-v14.sql"),
    ] {
        let dir = tempfile::tempdir()?;
        let conn = Connection::open(dir.path().join("state.db"))?;
        conn.execute_batch(fixture)?;
        conn.execute_batch(
            "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
               VALUES ('claude', 'c', 1, 0), ('codex', 'x', 1, 0);
             INSERT INTO restore (id, instance_id, block_lineage, session_label, start, runtime,
               native_id, plan, state, note, created_at, typed_at, claimed_at, started, pid)
               VALUES ('r1', 'i1', 'b1', 'work', 'continue', 'claude', 'c', '{}', 'claimed', NULL,
                 1, 2, 3, 'agent', 7),
                 ('r2', 'i1', 'b2', NULL, 'agent', 'codex', 'x', '{}', 'skipped', 'the pane closed',
                 4, NULL, NULL, NULL, NULL);",
        )?;
        drop(conn);
        let store = Store::open(dir.path())?;
        assert_eq!(definitions(store.conn())?, fresh()?);
        let restores: String = store.conn().query_row(
            "SELECT json_group_array(json_array(id, instance_id, block_lineage, session_label,
               start, runtime, native_id, plan, state, note, created_at, typed_at, claimed_at,
               started, pid)) FROM (SELECT * FROM restore ORDER BY id)",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            restores,
            r#"[["r1","i1","b1","work","continue","claude","c","{}","claimed",null,1,2,3,"agent",7],["r2","i1","b2",null,"agent","codex","x","{}","skipped","the pane closed",4,null,null,null,null]]"#
        );
    }
    Ok(())
}
