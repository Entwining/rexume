use std::sync::LazyLock;

use anyhow::Result;
use rusqlite::types::Type;
use rusqlite::{Connection, Row, Transaction, params};
use serde::de::DeserializeOwned;

use super::OPEN;
use super::evidence::Pane;
use super::notice::{self, Kind};
use crate::runtime::{InputRequest, InputResponse, Resolution};
use crate::store::{new_id, now_ms};

const GRACE_MS: i64 = 1000;
const SIGN_IN_GRACE_MS: i64 = 10_000;

/// When a status that shows no request has lasted long enough to count as a block: a grace after
/// it was reported or the block before it `ended`, whichever is later. An agent can report a
/// sign-in that it completes by itself before its conversation starts, as agy 1.6.4 does for 1 to
/// 2 seconds of every start.
pub(super) fn due_at(
    started: bool,
    kind: Option<&str>,
    status_at: Option<i64>,
    ended: Option<i64>,
) -> Option<i64> {
    let grace = if !started && kind == Some("auth") {
        SIGN_IN_GRACE_MS
    } else {
        GRACE_MS
    };
    status_at.max(ended).map(|at| at + grace)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    StatusChanged,
    ServerGone,
    OccupantChanged,
    TaskReleased,
    PaneClosed,
    InputRequestChanged,
}

impl EndReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::StatusChanged => "status_changed",
            Self::ServerGone => "server_gone",
            Self::OccupantChanged => "occupant_changed",
            Self::TaskReleased => "task_released",
            Self::PaneClosed => "pane_closed",
            Self::InputRequestChanged => "input_request_changed",
        }
    }
}

/// The predicate of the partial index `blocked_episode_open`.
pub(super) const OPEN_EPISODE: &str = "e.ended_at IS NULL";

/// The state a round of task `?1` starts in.
pub(super) static START_STATE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "CASE WHEN EXISTS (SELECT 1 FROM blocked_episode e WHERE e.task_id = ?1 AND {OPEN_EPISODE})
           THEN 'blocked' ELSE 'running' END"
    )
});

pub(super) static BEGIN: LazyLock<String> = LazyLock::new(|| {
    format!("UPDATE task_round AS r SET state = 'blocked' WHERE r.task_id = ?1 AND {OPEN}")
});

pub(super) static END: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE blocked_episode AS e SET ended_at = ?2, end_reason = ?3
         WHERE e.task_id = ?1 AND {OPEN_EPISODE}"
    )
});

pub(super) static RESUME: LazyLock<String> = LazyLock::new(|| {
    format!("UPDATE task_round AS r SET state = 'running' WHERE r.task_id = ?1 AND {OPEN}")
});

pub(super) static ON_PANE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT t.id FROM task t JOIN blocked_episode e ON e.task_id = t.id
         WHERE t.worker_lineage = ?1 AND {OPEN_EPISODE}
           AND NOT EXISTS (SELECT 1 FROM remote_task x WHERE x.task_id=t.id)"
    )
});

pub fn end_blocked_episodes(tx: &Transaction, lineage: &str, reason: EndReason) -> Result<()> {
    let tasks: Vec<String> = tx
        .prepare_cached(&ON_PANE)?
        .query_map(params![lineage], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in tasks {
        end(tx, &id, now_ms(), reason)?;
    }
    Ok(())
}

/// Whether the task's worker, `process`, reports `blocked` from `pane` on the observed
/// instance.
pub(super) fn reported(pane: &Pane, process: Option<i64>) -> bool {
    pane.current
        && pane.status.as_deref() == Some("blocked")
        && process.is_some_and(|pid| pane.status_pid == Some(pid))
}

/// Column `index` of `row`, an `input_request` or an `input_response`.
pub(super) fn recorded<T: DeserializeOwned>(
    row: &Row,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(index)?
        .map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, e.into()))
}

/// What the owner of a task was last told: the episode that has not ended.
pub(super) struct Told {
    pub request: Option<InputRequest>,
}

/// Whether the worker waits on something else than the open episode shows. `pending`: the request
/// the worker's record shows, `None` when the record could not be read.
pub(super) fn changed(told: &Told, pending: Option<&Option<InputRequest>>) -> bool {
    let shown = told.request.as_ref().map(|request| &request.id);
    pending.is_some_and(|pending| pending.as_ref().map(|request| &request.id) != shown)
}

pub(super) const LAST_ENDED: &str = "SELECT MAX(ended_at) FROM blocked_episode WHERE task_id = ?1";

/// Makes the task's episode the one its worker waits on. `told`: its open episode; `round`: its
/// open round; `process`: the worker's PID and whether its conversation reported; `pending`: as
/// `changed` takes it. Returns when a status that shows no request becomes an episode.
pub(super) fn follow(
    tx: &Transaction,
    id: &str,
    round: Option<i64>,
    told: Option<&Told>,
    pane: &Pane,
    (process, started): (Option<i64>, bool),
    pending: Option<&Option<InputRequest>>,
) -> Result<Option<i64>> {
    let now = now_ms();
    if let Some(told) = told {
        let reason = if !pane.current {
            EndReason::ServerGone
        } else if pane.status.as_deref() != Some("blocked") {
            EndReason::StatusChanged
        } else if !reported(pane, process) {
            EndReason::OccupantChanged
        } else if changed(told, pending) {
            EndReason::InputRequestChanged
        } else {
            return Ok(None);
        };
        end(tx, id, now, reason)?;
    }
    if !reported(pane, process) {
        return Ok(None);
    }
    let request = pending.and_then(Option::as_ref);
    if request.is_none() {
        let ended: Option<i64> = tx
            .prepare_cached(LAST_ENDED)?
            .query_row(params![id], |row| row.get(0))?;
        if let Some(due) = due_at(started, pane.status_kind.as_deref(), pane.status_at, ended)
            && now < due
        {
            return Ok(Some(due));
        }
    }
    begin(tx, id, round, pane, request, now)?;
    Ok(None)
}

/// The executor waits out the grace period on its own clock before reporting a block.
pub(super) fn begin(
    tx: &Transaction,
    id: &str,
    round: Option<i64>,
    pane: &Pane,
    request: Option<&InputRequest>,
    now: i64,
) -> Result<()> {
    tx.prepare_cached(&BEGIN)?.execute(params![id])?;
    let episode = new_id();
    tx.prepare_cached(
        "INSERT INTO blocked_episode (id, task_id, kind, message, status_at, started_at,
           input_request)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        episode,
        id,
        pane.status_kind,
        pane.status_message,
        pane.status_at,
        now,
        request.map(serde_json::to_string).transpose()?
    ])?;
    notice::write(tx, Kind::Blocked, id, round, now, Some(&episode))
}

pub(super) const UNANSWERED: &str = "SELECT id, input_request FROM blocked_episode
     WHERE task_id = ?1 AND input_request IS NOT NULL AND input_response IS NULL";

/// The episodes of task `id`, ended ones included, whose requests `resolutions` end, with the
/// response each one still lacks.
pub(super) fn answered<'a>(
    conn: &Connection,
    id: &str,
    resolutions: &'a [Resolution],
) -> Result<Vec<(String, &'a InputResponse)>> {
    if resolutions.is_empty() {
        return Ok(Vec::new());
    }
    let unanswered: Vec<(String, Option<InputRequest>)> = conn
        .prepare_cached(UNANSWERED)?
        .query_map(params![id], |row| Ok((row.get(0)?, recorded(row, 1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(unanswered
        .into_iter()
        .filter_map(|(episode, request)| {
            let id = request?.id;
            let found = resolutions.iter().find(|resolution| resolution.id == id)?;
            Some((episode, &found.response))
        })
        .collect())
}

pub(super) const RESPOND: &str =
    "UPDATE blocked_episode SET input_response = ?2 WHERE id = ?1 AND input_response IS NULL";

/// Saves how requests of task `id` ended. A request that never had an episode was answered before
/// its owner was told of it, and leaves nothing.
pub(super) fn respond(tx: &Transaction, id: &str, resolutions: &[Resolution]) -> Result<()> {
    for (episode, response) in answered(tx, id, resolutions)? {
        tx.prepare_cached(RESPOND)?
            .execute(params![episode, serde_json::to_string(response)?])?;
    }
    Ok(())
}

pub(super) const ENDED: &str = "the block ended before it was sent";

pub(super) fn end(tx: &Transaction, id: &str, now: i64, reason: EndReason) -> Result<()> {
    if tx
        .prepare_cached(&END)?
        .execute(params![id, now, reason.as_str()])?
        == 0
    {
        return Ok(());
    }
    tx.prepare_cached(&RESUME)?.execute(params![id])?;
    notice::supersede_blocked(tx, id, ENDED, now)?;
    Ok(())
}

#[cfg(test)]
mod tests;
