mod finish;
#[cfg(test)]
mod tests;
mod transfer;
mod view;

use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::caller::Caller;
use super::remote::ACTIVE;
use super::{acknowledge, caller, locks, owned};
use crate::store::{Store, new_id, now_ms};

const PREPARED: &str = "state = 'prepared'";
const CURRENT_ITEMS: &str = "FROM scope_item i WHERE i.scope_id = ?1 AND i.revision =
    (SELECT MAX(j.revision) FROM scope_item j WHERE j.scope_id = i.scope_id AND j.item = i.item)";

pub(crate) struct Session {
    store: Store,
    actor: Caller,
}

#[derive(Clone, Copy, clap::ValueEnum, PartialEq, Eq)]
pub(crate) enum State {
    Open,
    Waiting,
    Resolved,
}

fn nonempty(value: &str) -> Result<()> {
    ensure!(!value.trim().is_empty(), "provide a nonempty value");
    Ok(())
}

fn exclusive(dir: &Path, ids: &[String]) -> Result<Vec<locks::Lock>> {
    let locks = locks::directory(dir)?;
    ids.iter().map(|id| locks::lock(&locks, id, true)).collect()
}

fn coordinator(conn: &Connection, scope: &str, actor: &Caller) -> Result<i64> {
    conn.query_row(
        "SELECT generation FROM work_scope
         WHERE id = ?1 AND owner_runtime = ?2 AND owner_native_id = ?3",
        params![scope, actor.runtime.as_str(), actor.native_id],
        |r| r.get(0),
    )
    .optional()?
    .context("this conversation does not coordinate the scope")
}

fn active(conn: &Connection, scope: &str) -> Result<()> {
    let active: bool = conn.query_row(
        &format!(
            "SELECT finished_at IS NULL AND NOT EXISTS
               (SELECT 1 FROM scope_transfer WHERE scope_id = ?1 AND {PREPARED})
             FROM work_scope WHERE id = ?1"
        ),
        [scope],
        |r| r.get(0),
    )?;
    ensure!(active, "scope {scope} is finished or frozen for handoff");
    Ok(())
}

fn insert(tx: &Transaction, scope: &str, task: &str, parent: Option<&str>) -> Result<()> {
    let prior: Option<String> = tx
        .query_row(
            "SELECT m.task_id FROM scope_member m JOIN task_start a ON a.task_id = m.task_id
         JOIN task_start b ON b.request_key = a.request_key
         WHERE m.scope_id = ?1 AND b.task_id = ?2 AND m.parent_task_id IS ?3",
            params![scope, task, parent],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = prior {
        anyhow::bail!("start key already reserved in scope {scope} for task {id}");
    }
    tx.execute(
        "INSERT INTO scope_member (scope_id, task_id, parent_task_id) VALUES (?1, ?2, ?3)",
        params![scope, task, parent],
    )?;
    Ok(())
}

// Check under the same write lock as can_release, in case release won the race.
fn can_delegate(tx: &Transaction, actor: &Caller) -> Result<()> {
    let reason: Option<String> = tx.query_row(
        &format!("SELECT 'an active remote worker cannot delegate' FROM remote_execution
         WHERE lineage = ?1 AND {ACTIVE}
         UNION ALL
         SELECT CASE
           WHEN t.released_at IS NULL THEN 'a --once worker cannot delegate'
           ELSE 'this worker''s pane is awaiting cleanup' END
         FROM task t LEFT JOIN task_start a ON a.task_id = t.id
         WHERE t.worker_lineage = ?1
           AND (t.worker_runtime IS NULL OR (t.worker_runtime = ?2 AND
             (t.worker_native_id = ?3 OR EXISTS (
               SELECT 1 FROM task_host h WHERE h.runtime = ?2 AND h.caller_id = ?3
                 AND h.block_lineage = ?1 AND h.native_id = t.worker_native_id))))
           AND ((t.released_at IS NULL AND a.release_on_result = 1)
             OR (t.released_at IS NOT NULL AND t.keep_pane = 0 AND t.pane_state IN ('open', 'closing')))
         LIMIT 1"),
        params![actor.lineage, actor.runtime.as_str(), actor.native_id],
        |r| r.get(0),
    ).optional()?;
    if let Some(reason) = reason {
        anyhow::bail!("{reason}");
    }
    Ok(())
}

/// A managed worker delegates under its own task. An unbound worker must wait for its
/// report to bind, since a shared pane alone cannot identify a delegator.
pub(super) fn attach(
    tx: &Transaction,
    actor: &Caller,
    requested: Option<&str>,
    task: &str,
) -> Result<()> {
    can_delegate(tx, actor)?;
    let parent: Option<(String, String, bool)> = tx
        .query_row(
            "SELECT m.scope_id, t.id, t.worker_runtime IS NOT NULL
         FROM task t JOIN scope_member m ON m.task_id = t.id
         WHERE t.worker_lineage = ?1 AND t.released_at IS NULL
           AND (t.worker_runtime IS NULL OR (t.worker_runtime = ?2 AND t.worker_native_id = ?3))",
            params![actor.lineage, actor.runtime.as_str(), actor.native_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((scope, parent, bound)) = parent {
        ensure!(bound, "wait for task {parent} to bind to this conversation");
        ensure!(
            requested.is_none_or(|id| id == scope),
            "the worker belongs to scope {scope}"
        );
        active(tx, &scope)?;
        insert(tx, &scope, task, Some(&parent))?;
    } else if let Some(scope) = requested {
        coordinator(tx, scope, actor)?;
        active(tx, scope)?;
        insert(tx, scope, task, None)?;
    }
    Ok(())
}

impl Session {
    pub(crate) fn open(dir: &Path) -> Result<Self> {
        let store = Store::open(dir)?;
        let actor = caller(&store)?;
        Ok(Self { store, actor })
    }

    pub(crate) fn create(&mut self, name: &str, goal: &str) -> Result<Value> {
        nonempty(name)?;
        nonempty(goal)?;
        let scope = new_id();
        let tx = self.store.write()?;
        can_delegate(&tx, &self.actor)?;
        tx.execute(
            "INSERT INTO work_scope (id, goal, coordinator, owner_runtime, owner_native_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                scope,
                goal,
                name,
                self.actor.runtime.as_str(),
                self.actor.native_id
            ],
        )?;
        tx.commit()?;
        self.show(&scope)
    }

    pub(crate) fn include(&mut self, scope: &str, ids: &[String]) -> Result<Value> {
        let _locks = exclusive(self.store.dir(), ids)?;
        let tx = self.store.write()?;
        coordinator(&tx, scope, &self.actor)?;
        active(&tx, scope)?;
        for id in ids {
            owned(&tx, id, &self.actor)?;
            let released: bool = tx.query_row(
                "SELECT released_at IS NOT NULL FROM task WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?;
            ensure!(!released, "task {id} was already released");
            insert(&tx, scope, id, None)?;
        }
        tx.commit()?;
        self.show(scope)
    }

    pub(crate) fn record(
        &mut self,
        scope: &str,
        item: &str,
        state: State,
        detail: &str,
        evidence: Option<&str>,
    ) -> Result<Value> {
        nonempty(item)?;
        nonempty(detail)?;
        if let Some(source) = evidence {
            nonempty(source)?;
        }
        let state = match state {
            State::Open => "open",
            State::Waiting => "waiting",
            State::Resolved => {
                ensure!(evidence.is_some(), "a resolution requires --evidence");
                "resolved"
            }
        };
        let tx = self.store.write()?;
        let generation = coordinator(&tx, scope, &self.actor)?;
        active(&tx, scope)?;
        tx.execute(
            "INSERT INTO scope_item (scope_id, item, revision, generation, state, detail, evidence)
             SELECT ?1, ?2, COALESCE(MAX(revision), 0) + 1, ?3, ?4, ?5, ?6
             FROM scope_item WHERE scope_id = ?1 AND item = ?2",
            params![scope, item, generation, state, detail, evidence],
        )?;
        tx.commit()?;
        self.show(scope)
    }

    pub(crate) fn dismiss(&mut self, scope: &str, task: &str) -> Result<Value> {
        let _lock = locks::lock(&locks::directory(self.store.dir())?, task, true)?;
        let tx = self.store.write()?;
        active(&tx, scope)?;
        let changed = tx.execute(
            "UPDATE scope_member SET dismissed_at = COALESCE(dismissed_at, ?3)
             WHERE scope_id = ?1 AND task_id = ?2
               AND NOT EXISTS (SELECT 1 FROM task WHERE id = ?2)
               AND EXISTS (SELECT 1 FROM task_start a
                 WHERE a.task_id = ?2 AND a.owner_runtime = ?4 AND a.owner_native_id = ?5)",
            params![
                scope,
                task,
                now_ms(),
                self.actor.runtime.as_str(),
                self.actor.native_id
            ],
        )?;
        ensure!(
            changed == 1,
            "only the launcher can dismiss an unregistered reservation"
        );
        tx.commit()?;
        Ok(json!({"version":1,"scope":scope,"dismissed":task}))
    }
}
