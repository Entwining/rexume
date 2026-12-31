#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, Value};

use super::{RETENTION, Store};

const DOCUMENT_LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EntityType {
    Restore,
    Task,
    Epoch,
}

impl EntityType {
    pub const ALL: [Self; 3] = [Self::Restore, Self::Task, Self::Epoch];

    pub fn table(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Task => "task",
            Self::Epoch => "epoch",
        }
    }

    fn expired(self) -> &'static str {
        match self {
            Self::Restore => "instance_id != ?1 AND created_at < ?2",
            // The daemon watches an interactive task's worker until the task is released or the
            // pane closes.
            Self::Task => {
                "(result_file IS NOT NULL OR released_at IS NOT NULL OR pane_state = 'closed')
                 AND NOT EXISTS (SELECT 1 FROM block b
                                 WHERE b.lineage = task.worker_lineage AND b.missing_since IS NOT NULL)
                 AND NOT EXISTS (SELECT 1 FROM scope_member m JOIN work_scope s ON s.id = m.scope_id
                                 WHERE m.task_id = task.id AND s.finished_at IS NULL)
                 AND (SELECT COUNT(finished_at) = COUNT(*) AND MAX(COALESCE(acked_at, finished_at)) < ?2
                      FROM task_round WHERE task_id = task.id)"
            }
            // A pane still recorded on the epoch's instance is restored by how the epoch ended.
            Self::Epoch => "ended_at < ?2 AND instance_id NOT IN (SELECT instance_id FROM block)",
        }
    }
}

pub fn document(conn: &Connection, entity_type: EntityType, id: &str) -> Result<Value> {
    let table = entity_type.table();
    let own = rows(conn, &format!("SELECT * FROM {table} WHERE id = ?1"), id)?
        .pop()
        .with_context(|| format!("no {table} {id}"))?;
    let mut document = Map::from_iter([(table.to_owned(), own)]);
    if entity_type == EntityType::Task {
        for (child, key) in [
            ("task_round", "round"),
            ("blocked_episode", "id"),
            ("request", "id"),
            ("notice", "id"),
            ("snapshot", "round, side"),
        ] {
            let sql = format!("SELECT * FROM {child} WHERE task_id = ?1 ORDER BY {key}");
            document.insert(child.to_owned(), Value::Array(rows(conn, &sql, id)?));
        }
        if let Some(route) = rows(conn, "SELECT task_id, json_remove(route, '$.binding.grant_id') AS route, cursor, note, native_id, turn
             FROM remote_task WHERE task_id=?1", id)?.pop() {
            document.insert("remote_task".to_owned(), route);
        }
        let worker = "SELECT c.* FROM conversation c JOIN task t
             ON c.runtime = t.worker_runtime AND c.native_id = t.worker_native_id
             WHERE t.id = ?1";
        document.insert(
            "conversation".to_owned(),
            Value::Array(rows(conn, worker, id)?),
        );
    }
    Ok(Value::Object(document))
}

fn rows(conn: &Connection, sql: &str, id: &str) -> Result<Vec<Value>> {
    let mut statement = conn.prepare_cached(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let mut rows = statement.query(params![id])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let mut object = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => n.into(),
                ValueRef::Text(text) => std::str::from_utf8(text)?.into(),
                ValueRef::Real(_) | ValueRef::Blob(_) => {
                    bail!("`{name}` holds neither an integer nor text")
                }
            };
            object.insert(name.clone(), value);
        }
        found.push(Value::Object(object));
    }
    Ok(found)
}

pub fn sweep(store: &mut Store, instance: &str, now: i64) -> Result<()> {
    let cutoff = now - i64::try_from(RETENTION.as_millis())?;
    for entity_type in EntityType::ALL {
        let ids: Vec<String> = store
            .conn()
            .prepare(&format!(
                "SELECT CAST(id AS TEXT) FROM {} WHERE {}",
                entity_type.table(),
                entity_type.expired()
            ))?
            .query_map(params![instance, cutoff], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // A transaction per entity, so that one task's results do not hold the write lock, or
        // grow the write-ahead log, through every other's.
        for id in ids {
            let tx = store.write()?;
            let too_large = archive(&tx, entity_type, &id, instance, cutoff, now)?;
            tx.commit()?;
            if let Some(size) = too_large {
                log::warn!(
                    "{} {id} stays in use: its document is {size} bytes, over the \
                     {DOCUMENT_LIMIT} bytes the sweep archives",
                    entity_type.table()
                );
            }
        }
    }
    let tx = store.write()?;
    tx.execute(
        "DELETE FROM codex_side WHERE NOT EXISTS (
           SELECT 1 FROM occupant o WHERE o.runtime = 'codex'
             AND o.native_id = codex_side.parent_id AND o.binding_id = codex_side.binding_id)",
        [],
    )?;
    tx.execute(
        "DELETE FROM conversation
          WHERE reported_at < ?1
            AND NOT EXISTS (SELECT 1 FROM task_host h
                            WHERE h.runtime = conversation.runtime
                              AND h.caller_id = conversation.native_id)
            AND NOT EXISTS (SELECT 1 FROM task t
                            WHERE t.owner_runtime = conversation.runtime
                              AND t.owner_native_id = conversation.native_id)
            AND NOT EXISTS (SELECT 1 FROM work_scope s
                            WHERE s.owner_runtime = conversation.runtime
                              AND s.owner_native_id = conversation.native_id AND s.finished_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM scope_notice sn
                            JOIN scope_transfer x ON x.id = sn.transfer_id
                            JOIN notice n ON n.id = sn.notice_id
                            WHERE x.from_runtime = conversation.runtime
                              AND x.from_native_id = conversation.native_id AND n.state != 'delivered')
            AND NOT EXISTS (SELECT 1 FROM restore r
                            WHERE r.runtime = conversation.runtime
                              AND r.native_id = conversation.native_id)
            AND NOT EXISTS (SELECT 1 FROM task t
                            WHERE t.worker_runtime = conversation.runtime
                              AND t.worker_native_id = conversation.native_id)",
        params![cutoff],
    )?;
    tx.commit()?;
    Ok(())
}

/// The sweep lists entities before this transaction, and a task may have taken a new round since.
fn archive(
    tx: &Transaction,
    entity_type: EntityType,
    id: &str,
    instance: &str,
    cutoff: i64,
    now: i64,
) -> Result<Option<usize>> {
    let table = entity_type.table();
    let expired: bool = tx.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?3 AND {})",
            entity_type.expired()
        ),
        params![instance, cutoff, id],
        |row| row.get(0),
    )?;
    if !expired {
        return Ok(None);
    }
    let data = document(tx, entity_type, id)?.to_string();
    if data.len() > DOCUMENT_LIMIT {
        return Ok(Some(data.len()));
    }
    // A daemon still running after a newer version upgraded the database archives rows of that
    // version.
    tx.execute(
        "INSERT INTO archive (entity_type, entity_id, version, archived_at, data)
         SELECT ?1, ?2, user_version, ?3, ?4 FROM pragma_user_version",
        params![table, id, now, data],
    )?;
    tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![id])?;
    Ok(None)
}
