use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Transaction, params};
use serde_json::Value;

use super::blocked::{self, EndReason};
use super::queue::Queued;
use super::{
    caller, finished, latest_finished, notice, outcome, owned, round_state, shown, snapshot, turns,
};
use crate::runtime::{Resolution, Tracker};
use crate::store::{Store, now_ms};

pub fn abandon(state_dir: &Path, id: &str, round: Option<i64>) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let tx = store.write()?;
    owned(&tx, id, &caller)?;
    let round = abandon_round(&tx, id, round)?;
    tx.commit()?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, Some(round))
}

pub(super) fn abandon_round(tx: &Transaction, id: &str, round: Option<i64>) -> Result<i64> {
    let (round, state) = round_state(tx, id, round)?;
    if finished(&state) {
        bail!("task {id} round {round} has already finished as {state}");
    }
    let (state, note) = if state == "queued" {
        ("dropped", "the owner abandoned the round before it started")
    } else {
        ("abandoned", "the owner abandoned the round")
    };
    outcome::finish(tx, id, round, state, None, Some(note), Queued::Start)?;
    acknowledge(tx, id, round, "taken by task abandon")?;
    Ok(round)
}

pub fn ack(state_dir: &Path, id: &str, round: Option<i64>) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    let tx = store.write()?;
    owned(&tx, id, &caller)?;
    let (round, state) = round_state(&tx, id, round)?;
    if !finished(&state) {
        bail!("task {id} is {state}; ack it once the round has finished");
    }
    acknowledge(&tx, id, round, "taken by task ack")?;
    tx.commit()?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, Some(round))
}

pub fn release(state_dir: &Path, id: &str) -> Result<Value> {
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    owned(store.conn(), id, &caller)?;
    let turns = turns(store.conn(), store.dir(), id)?;
    let tx = store.write()?;
    let round = latest_finished(&tx, id)?;
    if let Some(count @ 1..) = turns.as_ref().map(Tracker::unread) {
        bail!("task {id} has unread turns ({count}); take them with `task next` first");
    }
    release_task(&tx, id, turns.as_ref().map_or(&[], Tracker::resolutions))?;
    tx.commit()?;
    snapshot::after(&mut store, id)?;
    shown(store.conn(), store.dir(), &caller.instance, id, Some(round))
}

/// `resolutions`: how requests ended by the worker's record, which nothing reads after the release.
pub(super) fn release_task(tx: &Transaction, id: &str, resolutions: &[Resolution]) -> Result<()> {
    let now = now_ms();
    blocked::respond(tx, id, resolutions)?;
    tx.execute(
        "UPDATE task SET released_at = COALESCE(released_at, ?1) WHERE id = ?2",
        params![now, id],
    )?;
    let by = "taken by task release";
    acknowledge_all(tx, id, by)?;
    blocked::end(tx, id, now, EndReason::TaskReleased)?;
    notice::supersede_unread(tx, id, by, now)
}

pub(super) fn acknowledge(tx: &Transaction, id: &str, round: i64, by: &str) -> Result<()> {
    let now = now_ms();
    tx.execute(
        "UPDATE task_round SET acked_at = COALESCE(acked_at, ?1) WHERE task_id = ?2 AND round = ?3",
        params![now, id, round],
    )?;
    notice::supersede_finished(tx, id, round, by, now)?;
    Ok(())
}

pub(super) fn acknowledge_all(tx: &Transaction, id: &str, by: &str) -> Result<()> {
    let rounds: Vec<i64> = tx
        .prepare("SELECT round FROM task_round WHERE task_id = ?1 AND acked_at IS NULL")?
        .query_map(params![id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for round in rounds {
        acknowledge(tx, id, round, by)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
