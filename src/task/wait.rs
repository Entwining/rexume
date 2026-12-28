mod question;

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::blocked::OPEN_EPISODE;
use super::notice;
use super::{caller, finished, owned, round_state, shown, snapshot};
use crate::event::{Queue, Token};
use crate::proc;
use crate::store::{Store, now_ms};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Returned {
    Finished,
    Blocked,
    Question,
    TimedOut,
}

const WAL: Token = 0;
/// A waiter that dies writes nothing to the log, so the one behind it watches its exit.
const HOLDER_EXIT: Token = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WaitMode {
    One,
    Questions,
    Any,
    All,
}

pub fn wait(
    state_dir: &Path,
    ids: &[String],
    mode: WaitMode,
    results: bool,
    timeout: Duration,
    seen: Vec<String>,
) -> Result<(Value, Returned)> {
    let until = Instant::now()
        .checked_add(timeout)
        .context("the wait timeout is too large")?;
    let single = matches!(mode, WaitMode::One | WaitMode::Questions);
    ensure!(
        !single || ids.len() == 1,
        "choose --any or --all when waiting for multiple tasks"
    );
    ensure!(
        !single || !results,
        "--results goes with --any or --all; a wait for one task prints its result"
    );
    let mut unique = HashSet::new();
    for id in ids {
        ensure!(unique.insert(id), "task {id} was given twice");
    }
    let mut store = Store::open(state_dir)?;
    let caller = caller(&store)?;
    // Pin the rounds together, before taking a notice for any of them.
    let tx = store.conn().unchecked_transaction()?;
    let mut tasks = Vec::with_capacity(ids.len());
    for id in ids {
        owned(&tx, id, &caller)?;
        let (round, _) = round_state(&tx, id, None)?;
        tasks.push(Target::new(id, round));
    }
    tx.commit()?;
    let owner = (mode == WaitMode::Questions)
        .then_some((caller.instance.as_str(), caller.lineage.as_str()));
    let returned = wait_for(
        &mut store,
        &mut tasks,
        mode == WaitMode::Any,
        until,
        owner,
        &seen.into_iter().collect(),
    )?;
    for task in &tasks {
        if finished(&task.state) {
            snapshot::after(&mut store, task.id)?;
        }
    }
    if single {
        let Target { id, round, .. } = tasks[0];
        let mut task = shown(store.conn(), store.dir(), &caller.instance, id, Some(round))?;
        if let Some(id) = &tasks[0].blocked_episode_id {
            task["blocked_episode_id"] = json!(id);
        }
        task["timed_out"] = json!(returned == Returned::TimedOut);
        if returned == Returned::Question {
            task["question_hint"] = json!(
                "The worker asked a question. Check the current pane before answering. Leave it alone if someone else is using it. Wait again for the result."
            );
        }
        return Ok((task, returned));
    }
    let summary = summary(&store, &caller.instance, &mut tasks, returned, results)?;
    Ok((summary, returned))
}

fn summary(
    store: &Store,
    instance: &str,
    tasks: &mut [Target],
    returned: Returned,
    results: bool,
) -> Result<Value> {
    if results {
        // Not an unfinished round, whose worker's record every wait would read again.
        for task in tasks.iter_mut().filter(|task| finished(&task.state)) {
            let round = Some(task.round);
            task.task = Some(shown(store.conn(), store.dir(), instance, task.id, round)?);
        }
    }
    Ok(json!({ "version": 1, "reason": returned, "tasks": tasks }))
}

#[derive(Serialize)]
struct Target<'a> {
    id: &'a str,
    round: i64,
    state: String,
    #[serde(skip)]
    other_waiter: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_episode_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<Value>,
}

impl<'a> Target<'a> {
    fn new(id: &'a str, round: i64) -> Self {
        Self {
            id,
            round,
            state: String::new(),
            other_waiter: None,
            blocked_episode_id: None,
            task: None,
        }
    }
}

fn wait_for(
    store: &mut Store,
    tasks: &mut [Target],
    any: bool,
    until: Instant,
    owner: Option<(&str, &str)>,
    seen: &HashSet<String>,
) -> Result<Returned> {
    let pid = i64::from(std::process::id());
    let wal = store.dir().join("state.db-wal");
    let mut queue = Queue::new()?;
    queue.file(&wal, WAL)?;
    let mut watched = HashSet::new();
    let mut watch = question::Watch::default();
    let mut asked = false;
    loop {
        // `proc::alive` reads `/proc` on Linux, so it runs before the write transaction, which
        // then replaces only the holder found gone here.
        let mut gone = Vec::with_capacity(tasks.len());
        {
            let mut query = store.conn().prepare_cached(
                "SELECT waiter_pid FROM task_round WHERE task_id = ?1 AND round = ?2",
            )?;
            for task in tasks.iter() {
                let holder: Option<i64> =
                    query.query_row(params![task.id, task.round], |row| row.get(0))?;
                gone.push(holder.filter(|&h| h != pid && !proc::alive(h)));
            }
        }
        // The write lock settles the store as `Store::settle` does, which the first look needs
        // too: a commit that wrote the log before the watch existed fires nothing.
        let tx = store.write()?;
        let mut holders = HashSet::new();
        for (task, gone) in tasks.iter_mut().zip(gone) {
            stand(&tx, task, pid, gone)?;
            if let Some(holder) = task.other_waiter {
                holders.insert(holder);
            }
        }
        let worker = match (owner, &*tasks) {
            (Some(owner), [task]) if task.other_waiter.is_none() && task.state == "running" => {
                question::worker(&tx, task.id, task.round, owner)?
            }
            _ => None,
        };
        let question = asked && watch.matches(worker.as_ref());
        let returned = decide(&tx, tasks, any, until, question, seen)?;
        tx.commit()?;
        if let Some(returned) = returned {
            return Ok(returned);
        }
        watched.retain(|&holder| {
            if holders.contains(&holder) {
                return true;
            }
            queue.forget_exit(holder);
            false
        });
        for &holder in &holders {
            if !watched.contains(&holder) && queue.exit(holder, HOLDER_EXIT)? {
                watched.insert(holder);
            }
        }
        if watched != holders {
            continue;
        }
        if owner.is_some() {
            watch.follow(&mut queue, worker);
        }
        asked = watch.wait(&mut queue, &wal, until)?;
    }
}

fn decide(
    tx: &Transaction,
    tasks: &[Target],
    any: bool,
    until: Instant,
    question: bool,
    seen: &HashSet<String>,
) -> Result<Option<Returned>> {
    let taken = "taken by task wait";
    let done = tasks.iter().filter(|task| finished(&task.state)).count();
    let outcome = if done == tasks.len() || (any && done > 0) {
        Returned::Finished
    } else if tasks
        .iter()
        .filter_map(|task| task.blocked_episode_id.as_ref())
        .any(|id| !seen.contains(id))
    {
        Returned::Blocked
    } else if question {
        Returned::Question
    } else if Instant::now() >= until {
        Returned::TimedOut
    } else {
        return Ok(None);
    };
    // An unfinished --all wait may die. Leave finished notices pending until we return.
    for task in tasks {
        if task.other_waiter.is_none() {
            if finished(&task.state) {
                notice::supersede_finished(tx, task.id, task.round, taken, now_ms())?;
            } else if let Some(id) = &task.blocked_episode_id
                && (outcome != Returned::Finished || seen.contains(id))
            {
                notice::supersede_blocked(tx, task.id, taken, now_ms())?;
            }
            tx.prepare_cached(
                "UPDATE task_round SET waiter_pid = NULL WHERE task_id = ?1 AND round = ?2",
            )?
            .execute(params![task.id, task.round])?;
        }
    }
    Ok(Some(outcome))
}

static ROUND: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT r.waiter_pid, r.state,
           (SELECT e.id FROM blocked_episode e
            WHERE e.task_id = r.task_id AND {OPEN_EPISODE})
         FROM task_round r WHERE r.task_id = ?1 AND r.round = ?2"
    )
});

fn round(tx: &Transaction, id: &str, round: i64) -> Result<(Option<i64>, String, Option<String>)> {
    Ok(tx
        .prepare_cached(&ROUND)?
        .query_row(params![id, round], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?)
}

fn stand(tx: &Transaction, task: &mut Target, pid: i64, gone: Option<i64>) -> Result<()> {
    let (holder, state, episode) = round(tx, task.id, task.round)?;
    task.state = state;
    task.blocked_episode_id = episode.filter(|_| task.state == "blocked");
    task.other_waiter = holder.filter(|&h| h != pid && Some(h) != gone);
    if task.other_waiter.is_none() && holder != Some(pid) {
        tx.prepare_cached(
            "UPDATE task_round SET waiter_pid = ?1 WHERE task_id = ?2 AND round = ?3",
        )?
        .execute(params![pid, task.id, task.round])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
