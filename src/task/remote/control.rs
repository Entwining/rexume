use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;

use super::channel::{Channel, read};
use super::{Action, Command, Event, Request, Route, route};
use crate::runtime::InputRequest;
use crate::runtime::control::{Control, State};
use crate::store::Store;
use crate::task::{OPEN, blocked};

struct Worker {
    native_id: String,
    turn: Option<String>,
    present: bool,
}

fn current(store: &Store, id: &str) -> Result<Option<Worker>> {
    Ok(store
        .conn()
        .query_row(
            &format!(
                "SELECT x.native_id,x.turn,({OPEN}) AND x.note IS NULL AND t.pane_state='open'
            AND b.instance_id IS t.worker_instance_id
            AND b.instance_id IS (SELECT instance_id FROM epoch WHERE id=(SELECT MAX(id) FROM epoch)
                                  AND ended_at IS NULL)
         FROM remote_task x JOIN task t ON t.id=x.task_id
         JOIN task_round r ON r.task_id=t.id
         LEFT JOIN block b ON b.lineage=t.worker_lineage
         WHERE t.id=?1 AND t.released_at IS NULL AND x.native_id IS NOT NULL
           AND b.missing_since IS NULL"
            ),
            [id],
            |row| {
                Ok(Worker {
                    native_id: row.get(0)?,
                    turn: row.get(1)?,
                    present: row.get(2)?,
                })
            },
        )
        .optional()?)
}

pub(in crate::task) fn cancel(
    store: &Store,
    id: &str,
    requested: Option<&str>,
    timeout: Duration,
) -> Result<Option<(Option<String>, State)>> {
    let Some(route) = route(store.conn(), id)? else {
        return Ok(None);
    };
    let worker = current(store, id)?;
    let turn = requested
        .or_else(|| worker.as_ref()?.turn.as_deref())
        .map(str::to_owned);
    let (Some(worker), Some(turn)) = (worker, turn) else {
        return Ok(Some((
            requested.map(str::to_owned),
            State::Unsupported {
                reason: "no confirmed remote turn to cancel".into(),
            },
        )));
    };
    ensure!(
        worker.turn.as_ref().is_none_or(|r| *r == turn),
        "remote worker is on a different turn"
    );
    let action = Action {
        command: Command::Cancel(turn.clone()),
        lookup: !worker.present || worker.turn.is_none(),
    };
    let state = send(&route, worker.native_id, action, timeout)?;
    Ok(Some((Some(turn), state)))
}

pub(in crate::task) fn answer(
    store: &Store,
    id: &str,
    request: &str,
    option: &str,
    timeout: Duration,
) -> Result<Option<State>> {
    let Some(route) = route(store.conn(), id)? else {
        return Ok(None);
    };
    let worker = current(store, id)?.context("no remote conversation")?;
    let (pending, open): (InputRequest, bool) = store
        .conn()
        .query_row(
            &format!(
                "SELECT input_request,{} FROM blocked_episode e
         WHERE task_id=?1 AND input_request ->> 'id'=?2 ORDER BY rowid DESC LIMIT 1",
                blocked::OPEN_EPISODE
            ),
            (id, request),
            |r| Ok((blocked::recorded(r, 0)?, r.get(1)?)),
        )
        .optional()?
        .and_then(|(request, open)| request.map(|r| (r, open)))
        .context("no such remote request")?;
    ensure!(
        offered(&pending, option),
        "remote request does not offer that answer"
    );
    send(
        &route,
        worker.native_id,
        Action {
            command: Command::Answer(request.to_owned(), option.to_owned()),
            lookup: !worker.present || !open,
        },
        timeout,
    )
    .map(Some)
}

fn offered(request: &InputRequest, option: &str) -> bool {
    request.answerable != Some(false) && request.options.iter().any(|o| o.id == option)
}

pub(super) fn matches(
    control: Control<'_>,
    turn: Option<&str>,
    pending: Option<&InputRequest>,
) -> bool {
    match control {
        Control::Cancel { turn: id } => turn == Some(id),
        Control::Answer { request, option } => {
            pending.is_some_and(|r| r.id == request && offered(r, option))
        }
    }
}

/// A previous claim can still be read after the worker exits, but only for an
/// operation the executor's own receipts identify as this task's.
pub(super) fn reported(
    store: &Store,
    operation: &str,
    native_id: &str,
    control: Control<'_>,
) -> Result<bool> {
    let mut query = store
        .conn()
        .prepare("SELECT event FROM remote_receipt WHERE operation=?1 ORDER BY sequence DESC")?;
    let mut rows = query.query([operation])?;
    while let Some(row) = rows.next()? {
        let Event::Native(worker) = serde_json::from_str(&row.get::<_, String>(0)?)? else {
            continue;
        };
        if worker.native_id.as_deref() != Some(native_id) {
            return Ok(false);
        }
        if matches(control, worker.turn.as_deref(), worker.request.as_ref()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn send(route: &Route, native_id: String, action: Action, timeout: Duration) -> Result<State> {
    let request = Request::Control {
        binding: route.binding.clone(),
        native_id,
        action,
        timeout,
    };
    let channel = Channel::open(
        &crate::rex::Cli::from_env()?,
        &route.host,
        &route.session,
        &route.binding.plan.target,
        &request,
    )?;
    Ok(read(&channel.io).unwrap_or(State::Unknown))
}
