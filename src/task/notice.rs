use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Result;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, Transaction, params, params_from_iter};
use serde_json::Value;

use super::blocked::OPEN_EPISODE;
use super::{OPEN, rows};
use crate::runtime::Runtime;
use crate::store::{Store, new_id};

pub(super) mod receipt;
pub(super) mod send;

pub(super) use send::send_due;

/// Skip only this notice. A request can span episodes and a notice can also report unread turns.
pub fn ended_block(dir: &Path, block: &str, session: &str, pid: u32, notice: &str) -> Result<bool> {
    let conn = Store::read_only_with_timeout(dir, Duration::ZERO)?;
    let sql = format!(
        "SELECT 1 FROM notice n JOIN task t ON t.id = n.task_id
         JOIN blocked_episode a ON a.id = n.blocked_episode_id AND a.task_id = t.id
         JOIN task_round r ON r.task_id = t.id AND r.round = n.round
         JOIN epoch h ON h.id = (SELECT MAX(id) FROM epoch)
         JOIN live l ON l.instance_id = h.instance_id AND l.live_id = ?2
         JOIN occupant o ON o.block_lineage = l.lineage AND o.instance_id = h.instance_id
         JOIN block b ON b.lineage = l.lineage AND b.instance_id = h.instance_id
         WHERE n.id = ?1 AND n.sent_at IS NOT NULL AND n.unread_end IS NULL
           AND o.runtime = 'claude' AND o.native_id = ?3 AND h.ended_at IS NULL
           AND b.fg_pid = o.pid AND b.missing_since IS NULL
           AND (b.fg_start IS NULL OR o.pid_start IS NULL OR b.fg_start = o.pid_start)
           AND COALESCE(o.agent_pid, o.pid) = ?4
           AND t.owner_runtime = o.runtime AND t.owner_native_id = o.native_id
           AND NOT EXISTS (SELECT 1 FROM frozen_task WHERE task_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM scope_notice WHERE notice_id = n.id)
           AND r.state = 'running'
           AND (a.input_response IS NOT NULL OR
                (a.input_request IS NULL AND a.end_reason = 'status_changed'))
           AND NOT EXISTS (SELECT 1 FROM blocked_episode e WHERE e.task_id = t.id AND {OPEN_EPISODE})
           AND NOT EXISTS (SELECT 1 FROM task_round z WHERE z.task_id = t.id
                           AND z.finished_at IS NOT NULL AND z.acked_at IS NULL)"
    );
    Ok(conn
        .prepare(&sql)?
        .exists(params![notice, block, session, pid])?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Finished,
    Blocked,
    Unread,
}

impl FromSql for Kind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "finished" => Ok(Self::Finished),
            "blocked" => Ok(Self::Blocked),
            "unread" => Ok(Self::Unread),
            other => Err(FromSqlError::Other(
                format!("no notice kind {other}").into(),
            )),
        }
    }
}

/// The predicate of the partial index `notice_finished`.
const FINISHED: &str = "n.kind = 'finished'";
/// The predicate of the partial index `notice_blocked_unsent`.
const UNSENT_BLOCKED: &str = "n.kind = 'blocked' AND n.state IN ('pending', 'sending')";
/// The predicate of the partial index `notice_unread_pending`.
const PENDING_UNREAD: &str = "n.kind = 'unread' AND n.state = 'pending'";

/// The round whose `task wait` takes notice `n` itself: a finished notice's own round and a blocked
/// one's open round. An unread notice is sent only while no round is open.
static HOLDER: LazyLock<String> = LazyLock::new(|| {
    format!(
        "CASE n.kind WHEN 'finished' THEN n.round
           WHEN 'blocked' THEN (SELECT r.round FROM task_round r
                                WHERE r.task_id = n.task_id AND {OPEN}) END"
    )
});

/// Whether notice `n`, its round `r`, and its task `t` still call for it.
static WANTED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "CASE n.kind WHEN 'finished' THEN r.acked_at IS NULL
           WHEN 'blocked' THEN EXISTS (SELECT 1 FROM blocked_episode e
                                       WHERE e.id = n.blocked_episode_id AND {OPEN_EPISODE})
           ELSE t.released_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM task_round r WHERE r.task_id = n.task_id AND {OPEN}) END"
    )
});

pub fn undelivered(
    conn: &Connection,
    owner: Option<(Runtime, &str, Option<&str>)>,
) -> Result<Vec<Value>> {
    let mut sql = format!(
        "SELECT json_object('id', n.id, 'kind', n.kind, 'task_id', n.task_id, 'round', n.round,
                            'round_state', r.state, 'state', n.state, 'note', n.note)
         FROM notice n JOIN task t ON t.id = n.task_id
         LEFT JOIN task_round r ON r.task_id = n.task_id AND r.round = n.round
         WHERE {}
           AND (n.state IN ('unknown', 'sending', 'sent', 'accepted')
                OR (n.state = 'pending' AND n.note IS NOT NULL))",
        *WANTED
    );
    let mut args = Vec::new();
    if let Some((runtime, owner, task)) = owner {
        sql.push_str(" AND t.owner_runtime = ? AND t.owner_native_id = ?");
        args.extend([runtime.as_str(), owner]);
        if let Some(id) = task {
            sql.push_str(" AND n.task_id = ?");
            args.push(id);
        }
    }
    rows(conn, &sql, params_from_iter(args))
}

pub(super) static SUPERSEDE_FINISHED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE notice AS n SET state = 'superseded', note = ?3, superseded_at = ?4
         WHERE n.task_id = ?1 AND n.round = ?2 AND {FINISHED} AND n.state = 'pending'"
    )
});

pub(super) static SUPERSEDE_BLOCKED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE notice AS n SET state = 'superseded', note = ?2, superseded_at = ?3
         WHERE n.task_id = ?1 AND {UNSENT_BLOCKED} AND n.state = 'pending'"
    )
});

pub(super) static SUPERSEDE_UNREAD: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE notice AS n SET state = 'superseded', note = ?2, superseded_at = ?3
         WHERE n.task_id = ?1 AND {PENDING_UNREAD}"
    )
});

pub(super) fn write(
    tx: &Transaction,
    kind: Kind,
    id: &str,
    round: Option<i64>,
    now: i64,
    episode: Option<&str>,
) -> Result<()> {
    let kind = match kind {
        Kind::Finished => "finished",
        Kind::Blocked => "blocked",
        Kind::Unread => "unread",
    };
    tx.prepare_cached(
        "INSERT INTO notice (id, task_id, round, kind, blocked_episode_id, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
    )?
    .execute(params![new_id(), id, round, kind, episode, now])?;
    Ok(())
}

pub(super) fn supersede_finished(
    tx: &Transaction,
    id: &str,
    round: i64,
    note: &str,
    now: i64,
) -> Result<()> {
    tx.prepare_cached(&SUPERSEDE_FINISHED)?
        .execute(params![id, round, note, now])?;
    Ok(())
}

pub(super) fn supersede_blocked(tx: &Transaction, id: &str, note: &str, now: i64) -> Result<()> {
    tx.prepare_cached(&SUPERSEDE_BLOCKED)?
        .execute(params![id, note, now])?;
    Ok(())
}

/// A batch returns no results. Do not take a finished notice the owner has yet to
/// collect, or discard a turn the daemon saw after the command read the record.
pub(super) fn check_batch_release(conn: &Connection, id: &str) -> Result<()> {
    let (pending, unread): (Option<i64>, bool) = conn.query_row(
        &format!("SELECT
            (SELECT MIN(n.round) FROM notice n WHERE n.task_id = t.id AND {FINISHED} AND n.state = 'pending'),
            EXISTS (SELECT 1 FROM notice n WHERE n.task_id = t.id
                    AND (({PENDING_UNREAD}) OR n.unread_end > t.position))
          FROM task t WHERE t.id = ?1"),
        [id], |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some(round) = pending {
        anyhow::bail!(
            "task {id} round {round} has a pending result. Read it with `task show {id} --round {round}`, then run `task ack {id} --round {round}`"
        );
    }
    if unread {
        anyhow::bail!("task {id} has unread turns; take them with `task next` first");
    }
    Ok(())
}

pub(super) fn supersede_unread(tx: &Transaction, id: &str, note: &str, now: i64) -> Result<()> {
    tx.prepare_cached(&SUPERSEDE_UNREAD)?
        .execute(params![id, note, now])?;
    Ok(())
}

/// Only the daemon holding the state directory's lock claims notices and requests for sending, so
/// a `sending` row its successor finds may or may not have reached its receiver.
pub fn orphaned_sends(store: &mut Store) -> Result<Vec<(&'static str, String)>> {
    let tx = store.write()?;
    let mut orphaned = Vec::new();
    for (kind, statement) in [
        (
            "notice",
            "UPDATE notice SET state = 'unknown', note = ?1 WHERE state = 'sending' RETURNING id",
        ),
        (
            "request",
            "UPDATE request SET state = 'unknown', note = ?1 WHERE state = 'sending' RETURNING id",
        ),
        (
            "restore",
            "UPDATE restore SET continuation_state = 'unknown', note = ?1
             WHERE continuation_state = 'sending' RETURNING id",
        ),
    ] {
        let ids = tx
            .prepare(statement)?
            .query_map(
                ["the daemon stopped while sending it, so it may or may not have arrived"],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        orphaned.extend(ids.into_iter().map(|id| (kind, id)));
    }
    tx.commit()?;
    Ok(orphaned)
}

#[cfg(test)]
mod tests;
