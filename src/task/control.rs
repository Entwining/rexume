use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use super::blocked::{OPEN_EPISODE, recorded};
use super::request::{self, Worker};
use super::{VERSION, caller, owned, turns};
use crate::event::{Queue, Token};
use crate::runtime::control::{Control, Operation, State};
use crate::runtime::{InputRequest, Runtime, Target, Turn};
use crate::store::Store;

#[derive(Serialize)]
struct Cancel<'a> {
    version: u32,
    task_id: &'a str,
    turn: Option<String>,
    #[serde(flatten)]
    state: &'a State,
}

pub fn cancel(
    state_dir: &Path,
    id: &str,
    turn: Option<&str>,
    timeout: Duration,
) -> Result<(Value, State)> {
    let store = Store::open(state_dir)?;
    owned(store.conn(), id, &caller(&store)?)?;
    let (turn, state) = cancel_turn(&store, id, turn, timeout, Runtime::control)?;
    let printed = serde_json::to_value(Cancel {
        version: VERSION,
        task_id: id,
        turn,
        state: &state,
    })?;
    Ok((printed, state))
}

/// The turn the cancel is for, and what became of it. A cancel requested before is read from its
/// files before anything else, so that its outcome can still be read once the turn, or the process
/// that ran it, is gone.
fn cancel_turn(
    store: &Store,
    id: &str,
    requested: Option<&str>,
    timeout: Duration,
    send: impl Fn(Runtime, &Target, &Path, &Control, Instant) -> Result<()>,
) -> Result<(Option<String>, State)> {
    let Some((runtime, native_id)) = conversation(store.conn(), id)? else {
        return Ok((requested.map(str::to_owned), unsupported(NOT_INTERACTIVE)));
    };
    let worker = request::worker(store.conn(), id)?;
    let open = turns(store.conn(), store.dir(), id)?.map(|turns| turns.turn());
    let turn = match (requested, &open) {
        (Some(turn), _) => Some(turn.to_owned()),
        (None, Some(Turn::Open { reference })) => reference.clone(),
        (None, _) => None,
    };
    let control = turn.as_deref().map(|turn| Control::Cancel { turn });
    let operation = control.and_then(|control| {
        let operation = Operation::new(runtime, store.dir(), &native_id, &control)?;
        Some((control, operation))
    });
    let state = match operation {
        Some((control, operation)) if operation.look()?.is_some() => {
            carry_out(store, worker, &control, &operation, timeout, send)?
        }
        operation => match (reachable(worker.as_ref(), "cancel"), open, operation) {
            (Err(reason), ..) => unsupported(&reason),
            (_, None, _) => bail!("the record of task {id}'s worker cannot be read"),
            (_, Some(Turn::Open { reference }), Some((control, operation)))
                if reference == turn =>
            {
                carry_out(store, worker, &control, &operation, timeout, send)?
            }
            (_, Some(Turn::Open { reference }), _) if reference.is_none() || reference == turn => {
                unsupported("the worker's record gives its turn no name a cancel can use")
            }
            _ => State::closed("not_running"),
        },
    };
    Ok((turn, state))
}

#[derive(Serialize)]
struct Answer<'a> {
    version: u32,
    task_id: &'a str,
    request: &'a str,
    option: &'a str,
    #[serde(flatten)]
    state: &'a State,
}

pub fn answer(
    state_dir: &Path,
    id: &str,
    request: &str,
    option: &str,
    timeout: Duration,
) -> Result<(Value, State)> {
    let store = Store::open(state_dir)?;
    owned(store.conn(), id, &caller(&store)?)?;
    let state = answer_request(&store, id, (request, option), timeout, Runtime::control)?;
    let printed = serde_json::to_value(Answer {
        version: VERSION,
        task_id: id,
        request,
        option,
        state: &state,
    })?;
    Ok((printed, state))
}

/// As for a cancel, the files come first, so that an owner who answers late reads who answered.
fn answer_request(
    store: &Store,
    id: &str,
    (request, option): (&str, &str),
    timeout: Duration,
    send: impl Fn(Runtime, &Target, &Path, &Control, Instant) -> Result<()>,
) -> Result<State> {
    let Some((runtime, native_id)) = conversation(store.conn(), id)? else {
        return Ok(unsupported(NOT_INTERACTIVE));
    };
    let not_waiting = || format!("the worker of task {id} is not waiting on request {request}");
    let control = Control::Answer { request, option };
    let operation =
        Operation::new(runtime, store.dir(), &native_id, &control).with_context(not_waiting)?;
    let worker = request::worker(store.conn(), id)?;
    if operation.look()?.is_none() {
        let worker = match reachable(worker.as_ref(), control.name()) {
            Ok(worker) => worker,
            Err(reason) => return Ok(unsupported(&reason)),
        };
        let shown = match shown_request(store.conn(), id)? {
            None => runtime.input_request(&worker.target())?,
            shown => shown,
        };
        let shown = shown
            .filter(|shown| shown.id == request)
            .with_context(not_waiting)?;
        if shown.answerable == Some(false) {
            return Ok(unsupported("only the user can answer this request"));
        }
        ensure!(
            shown.options.iter().any(|offered| offered.id == option),
            "request {request} offers no option {option}"
        );
    }
    carry_out(store, worker, &control, &operation, timeout, send)
}

/// The request the task's open blocked episode shows its owner.
fn shown_request(conn: &Connection, id: &str) -> Result<Option<InputRequest>> {
    Ok(conn
        .query_row(
            &format!("SELECT e.input_request FROM blocked_episode e WHERE e.task_id = ?1 AND {OPEN_EPISODE}"),
            params![id],
            |row| recorded(row, 0),
        )
        .optional()?
        .flatten())
}

const NOT_INTERACTIVE: &str = "the task's worker is not an interactive conversation";

fn unsupported(reason: &str) -> State {
    State::Unsupported {
        reason: reason.to_owned(),
    }
}

/// The interactive worker's conversation, once it reported.
fn conversation(conn: &Connection, id: &str) -> Result<Option<(Runtime, String)>> {
    let (runtime, native_id, interactive, released) = conn.query_row(
        "SELECT worker_runtime, worker_native_id, result_file IS NULL, released_at IS NOT NULL
         FROM task WHERE id = ?1",
        params![id],
        |row| {
            Ok((
                row.get::<_, Option<Runtime>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, bool>(3)?,
            ))
        },
    )?;
    if released {
        bail!("task {id} is released");
    }
    Ok(runtime.zip(native_id).filter(|_| interactive))
}

/// The worker, or why no control named `control` can reach it.
fn reachable<'a>(worker: Option<&'a Worker>, control: &str) -> Result<&'a Worker, String> {
    let worker = worker
        .filter(|worker| worker.in_pane)
        .ok_or("no process runs the worker's conversation in its pane")?;
    let declared = worker.transport.get("controls").and_then(Value::as_array);
    if declared.is_some_and(|controls| controls.iter().any(|name| name == control)) {
        return Ok(worker);
    }
    Err(format!(
        "the worker's {} integration did not report that it handles `{control}`",
        worker.runtime
    ))
}

/// Requests the operation unless its files show that it was requested or settled before, and waits
/// for its outcome. It is sent only while nothing has claimed it.
fn carry_out(
    store: &Store,
    worker: Option<Worker>,
    control: &Control,
    operation: &Operation,
    timeout: Duration,
    send: impl Fn(Runtime, &Target, &Path, &Control, Instant) -> Result<()>,
) -> Result<State> {
    let until = Instant::now()
        .checked_add(timeout)
        .context("the wait timeout is too large")?;
    operation.intend()?;
    if let Ok(worker) = reachable(worker.as_ref(), control.name())
        && operation
            .look()?
            .is_some_and(|look| look.state == State::Pending)
    {
        send(
            worker.runtime,
            &worker.target(),
            store.dir(),
            control,
            until,
        )?;
    }
    settle(operation, until)
}

const FILES: Token = 0;

/// The operation's state once it is settled, or at `until`.
fn settle(operation: &Operation, until: Instant) -> Result<State> {
    let mut queue = Queue::new()?;
    queue.file(operation.dir(), FILES)?;
    loop {
        let look = operation
            .look()?
            .context("the control's files were removed")?;
        let left = until.saturating_duration_since(Instant::now());
        if look.settled || left.is_zero() {
            return Ok(look.state);
        }
        queue.wait(Some(left))?;
    }
}

#[cfg(test)]
mod tests;
