use anyhow::{Result, bail};
use rusqlite::{Transaction, params};

use super::{SCHEMA, SCHEMA_VERSION, new_id};

pub(super) fn from(tx: &Transaction, version: i64) -> Result<()> {
    if !(1..SCHEMA_VERSION).contains(&version) {
        bail!("schema {version} has no upgrade");
    }
    if version == 17 {
        tx.execute_batch(SCHEMA)?;
        return Ok(());
    }
    // Before version 10 a round recorded Rex's generation of its pane's reports, which also moves
    // on reports about the same process. A round whose pane's recorded generation has not moved
    // since saw no report, so it takes the count the upgraded pane starts at; any other can take
    // none.
    // Added before any step copies `task_round`, which keeps only the columns both shapes have.
    if version < 10 {
        tx.execute_batch(
            "ALTER TABLE task_round ADD COLUMN finished_fg_changes INTEGER;
             UPDATE task_round SET finished_fg_changes = 0
               WHERE EXISTS (SELECT 1 FROM task t JOIN block b ON b.lineage = t.worker_lineage
                             WHERE t.id = task_round.task_id
                               AND b.fg_generation = task_round.finished_generation);",
        )?;
    }
    let blocked = if (5..10).contains(&version) {
        open_episodes(tx)?
    } else {
        Vec::new()
    };
    if version < 5 {
        blocked_episodes(tx)?;
    }
    if version < 7 {
        tx.execute_batch("DROP TABLE restore_slot; DROP TABLE restore_op; DROP TABLE session;")?;
    }
    rebuild(tx, version)?;
    if version < 3 {
        date_instances(tx)?;
    }
    // If the other pane is gone, only a report after the observed shutdown proves a takeover.
    tx.execute_batch(
        "UPDATE block SET reopened_elsewhere = 1
         WHERE EXISTS (
           SELECT 1 FROM occupant o JOIN conversation c USING (runtime, native_id)
           WHERE o.block_lineage = block.lineage AND (
             EXISTS (SELECT 1 FROM occupant other
                     WHERE other.runtime = o.runtime AND other.native_id = o.native_id
                       AND other.block_lineage != o.block_lineage AND other.instance_id != block.instance_id
                       AND other.reported_at >= o.reported_at)
             OR (c.reported_at > o.reported_at AND c.reported_at > (
                   SELECT CASE WHEN end_reason = 'server_gone' THEN ended_at END
                   FROM epoch WHERE instance_id = block.instance_id ORDER BY id DESC LIMIT 1))))",
    )?;
    for (task, round, started_at) in blocked {
        carry_episode(tx, &task, round, started_at)?;
    }
    if version < 8 {
        // Version 8 reads a Claude Code conversation's turns from the record its turn hooks write,
        // which starts empty, so an offset into its transcript names nothing there: its tasks read
        // the new record from the start, and no round's turn is named by an offset.
        tx.execute_batch(
            "UPDATE task SET position = 0 WHERE worker_runtime = 'claude';
             UPDATE task_round SET turn_start = NULL
               WHERE task_id IN (SELECT id FROM task WHERE worker_runtime = 'claude');
             UPDATE occupant SET start_position = 0 WHERE runtime = 'claude';",
        )?;
    }
    Ok(())
}

fn date_instances(tx: &Transaction) -> Result<()> {
    // A row from before version 3 takes the instance an epoch was observing at the time, which is
    // the server `task add` or the report reached. Only an epoch whose end is known dates it: one
    // the server's end closed, or one the next epoch, on the same instance, followed. A daemon that
    // died left its epoch open, and the next daemon closed it when it started, by when another
    // server may have been running.
    for (table, column, at) in [
        ("task", "worker_instance_id", "created_at"),
        ("occupant", "instance_id", "reported_at"),
        ("task_round", "finished_instance_id", "finished_at"),
    ] {
        tx.execute_batch(&format!(
            "UPDATE {table} SET {column} =
               (SELECT e.instance_id FROM epoch e
                WHERE e.started_at <= {table}.{at} AND e.ended_at >= {table}.{at}
                  AND (e.end_reason = 'server_gone'
                       OR (SELECT n.instance_id FROM epoch n WHERE n.id > e.id ORDER BY n.id LIMIT 1)
                          = e.instance_id)
                ORDER BY e.id DESC LIMIT 1)"
        ))?;
    }
    Ok(())
}

// Copy each changed table once, children before parents so a drop cannot cascade.
fn rebuild(tx: &Transaction, version: i64) -> Result<()> {
    let mut tables = vec!["block", "occupant", "notice"];
    if version >= 2 {
        tables.push("request");
    }
    if version >= 10 {
        tables.extend(["snapshot", "blocked_episode"]);
    }
    tables.push("task_round");
    if version < 10 {
        tables.extend(["task", "epoch"]);
    }
    if (7..14).contains(&version) {
        tables.push("restore");
    }
    if version >= 15 {
        tables.push("task_start");
    }
    for table in &tables {
        tx.execute_batch(&format!(
            "CREATE TEMP TABLE old_{table} AS SELECT * FROM main.{table}; DROP TABLE main.{table};"
        ))?;
    }
    tx.execute_batch(SCHEMA)?;
    for table in tables.into_iter().rev() {
        if version == 1 && table == "task" {
            from_v1(tx)?;
            continue;
        }
        let columns: String = tx.query_row(
            "SELECT group_concat(name, ', ') FROM pragma_table_info('old_' || ?1, 'temp')
             WHERE name IN (SELECT name FROM pragma_table_info(?1, 'main'))
               AND NOT (?2 = 1 AND ?1 = 'notice' AND name IN ('sent_at', 'delivered_at'))",
            params![table, version],
            |row| row.get(0),
        )?;
        tx.execute_batch(&format!(
            "INSERT INTO main.{table} ({columns}) SELECT {columns} FROM temp.old_{table};
             DROP TABLE temp.old_{table};"
        ))?;
    }
    Ok(())
}

/// A task whose latest version 1 round is unbound binds the conversation that reports next and
/// reads its record from the start, where the answers earlier rounds took stay taken. Acknowledging
/// the latest round released only a disposable worker; a `--keep-pane` worker took further rounds.
fn from_v1(tx: &Transaction) -> Result<()> {
    tx.execute_batch(
        "INSERT INTO main.task (id, title, owner_runtime, owner_native_id, worker_lineage,
           worker_pid, result_file, keep_pane, worker_runtime, worker_native_id, position,
           released_at, pane_state, pane_note, pane_closed_at, created_at)
         SELECT t.id, t.title, t.owner_runtime, t.owner_native_id, t.worker_lineage, t.worker_pid,
           t.result_file, t.keep_pane, l.worker_runtime, l.worker_native_id,
           CASE WHEN l.worker_runtime IS NULL THEN 0 ELSE l.cursor END,
           CASE WHEN t.keep_pane = 0 THEN l.acked_at END,
           t.pane_state, t.pane_note, t.pane_closed_at, t.created_at
         FROM old_task t
         LEFT JOIN old_task_round l ON l.task_id = t.id
           AND l.round = (SELECT MAX(round) FROM old_task_round WHERE task_id = t.id);
         DROP TABLE temp.old_task;",
    )?;
    Ok(())
}

/// Every notice before version 5 told of a finished round, written when the round finished. A
/// blocked round becomes running, with no episode and no notice, so that the daemon judges it again
/// from its pane's status. The earlier tables take the new values in place, so that the step of
/// each version copies them with the rest of their rows.
fn blocked_episodes(tx: &Transaction) -> Result<()> {
    tx.execute_batch(
        "UPDATE task_round SET state = 'running' WHERE state = 'blocked';
         ALTER TABLE notice ADD COLUMN kind TEXT NOT NULL DEFAULT 'finished';
         ALTER TABLE notice ADD COLUMN created_at INTEGER;
         UPDATE notice SET created_at = (SELECT r.finished_at FROM task_round r
           WHERE r.task_id = notice.task_id AND r.round = notice.round);",
    )?;
    Ok(())
}

fn open_episodes(tx: &Transaction) -> Result<Vec<(String, i64, i64)>> {
    Ok(tx
        .prepare("SELECT task_id, round, blocked_at FROM task_round WHERE state = 'blocked'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// A blocked notice before version 10 took the round's `blocked_at` as its `created_at`. The round
/// stays blocked, so its owner gets no second notice for the same dialog.
fn carry_episode(tx: &Transaction, task: &str, round: i64, started_at: i64) -> Result<()> {
    let id = new_id();
    tx.execute(
        "INSERT INTO blocked_episode (id, task_id, started_at) VALUES (?1, ?2, ?3)",
        params![id, task, started_at],
    )?;
    tx.execute(
        "UPDATE notice SET blocked_episode_id = ?1
         WHERE task_id = ?2 AND round = ?3 AND kind = 'blocked' AND created_at = ?4",
        params![id, task, round, started_at],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
