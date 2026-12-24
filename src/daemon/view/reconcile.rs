use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{Hold, View, touch_block};
use crate::rex::{Rex, require_str, str_at};
use crate::store::{Store, lineage_of, now_ms};
use crate::task;

// Rex caps undoable_for_secs at 600 for a pane, window or session.
const MAX_HOLD_MS: i64 = 600_000;

fn listing<'a>(reply: &'a Value, key: &str) -> Result<&'a [Value]> {
    match &reply[key] {
        Value::Array(values) => Ok(values),
        // rex.json encodes an empty Lua table as {}.
        Value::Object(map) if map.is_empty() => Ok(&[]),
        _ => bail!("Rex returned no {key} list"),
    }
}

impl View {
    pub(in crate::daemon) fn deadline(&self) -> Option<Instant> {
        self.holds.values().map(|h| h.deadline).min()
    }

    pub(in crate::daemon) fn children(&self) -> impl Iterator<Item = i64> + '_ {
        self.holds.values().filter_map(|h| h.child)
    }

    pub(in crate::daemon) fn child_exited(&mut self, pid: i64) {
        for hold in self.holds.values_mut().filter(|h| h.child == Some(pid)) {
            hold.exited = true;
            self.destroyed = true;
        }
    }

    // Closing one pane with Undo changes only the view until the pane is freed. Don't
    // list on focus changes in sessions with no worker, message recipient or restore.
    pub(super) fn tracks(&self, store: &Store, session: &str) -> Result<bool> {
        // An Undo can surface a transferred pane in a session we never saw it in.
        if !self.holds.is_empty() {
            return Ok(true);
        }
        Ok(store.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM block b WHERE instance_id = ?1
               AND session_id = ?2
               AND (missing_since IS NOT NULL
                 OR EXISTS (SELECT 1 FROM task WHERE worker_lineage = b.lineage AND pane_state != 'closed')
                 OR EXISTS (SELECT 1 FROM occupant WHERE block_lineage = b.lineage)
                 OR EXISTS (SELECT 1 FROM restore WHERE block_lineage = b.lineage AND instance_id = ?1)))",
            params![self.instance, session], |r| r.get(0),
        )?)
    }

    pub(in crate::daemon) fn baseline(
        &mut self,
        rex: &mut Rex,
        store: &mut Store,
        handled: HashSet<String>,
    ) -> Result<()> {
        self.host = store
            .conn()
            .query_row(
                "SELECT host_id FROM epoch WHERE instance_id = ?1 ORDER BY id DESC LIMIT 1",
                [&self.instance],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        self.defer_hidden(store, &handled)?;
        self.reconcile(rex, store, true)
    }

    pub(in crate::daemon) fn flush(&mut self, rex: &mut Rex, store: &mut Store) -> Result<bool> {
        if self.deadline().is_some_and(|at| at <= Instant::now()) {
            self.destroyed = true;
        }
        if self.sessions.is_empty() && self.closed.is_empty() && !self.destroyed {
            return Ok(false);
        }
        self.reconcile(rex, store, false)?;
        Ok(true)
    }

    // Take candidates before asking Rex: a task registered during the list might
    // name a block created after its session was read.
    fn reconcile(&mut self, rex: &mut Rex, store: &mut Store, baseline: bool) -> Result<()> {
        let mut candidates = self.closed.clone();
        let mut seen = HashSet::new();
        let all = baseline || std::mem::take(&mut self.destroyed);
        if all {
            candidates.extend(self.holds.keys().cloned());
            candidates.extend(self.deferred.keys().cloned());
            let mut known = store.conn().prepare(
                "SELECT coalesce(l.live_id, b.lineage) FROM block b
                 LEFT JOIN live l ON l.instance_id = b.instance_id AND l.lineage = b.lineage
                 WHERE b.instance_id = ?1
                 UNION SELECT coalesce(l.live_id, t.worker_lineage) FROM task t
                 LEFT JOIN live l ON l.instance_id = ?1 AND l.lineage = t.worker_lineage
                 WHERE t.pane_state != 'closed' AND t.created_at < ?2",
            )?;
            for block in known.query_map(params![self.instance, now_ms()], |r| r.get(0))? {
                candidates.insert(block?);
            }
            let list = rex.call("session.list", &json!({}))?;
            for session in listing(&list, "sessions")? {
                self.sessions.insert(require_str(session, "/session_id")?);
            }
        }
        for session in std::mem::take(&mut self.sessions) {
            if !all {
                let mut known = store.conn().prepare(
                    "SELECT l.live_id FROM block b JOIN live l
                     ON l.lineage = b.lineage AND l.instance_id = b.instance_id
                     WHERE b.instance_id = ?1 AND b.session_id = ?2",
                )?;
                for block in known.query_map(params![self.instance, session], |r| r.get(0))? {
                    candidates.insert(block?);
                }
            }
            let list = match rex.call("session.list_blocks", &json!({"session_id":session})) {
                Ok(list) => list,
                Err(e) if e.not_found() => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in listing(&list, "blocks")? {
                let block = require_str(entry, "/block_id")?;
                self.present(rex, store, &session, &block, entry, baseline)?;
                seen.insert(block);
            }
        }
        for block in candidates.difference(&seen) {
            self.missing(rex, store, block, all)?;
        }
        self.closed.clear();
        Ok(())
    }

    fn present(
        &mut self,
        rex: &mut Rex,
        store: &mut Store,
        session: &str,
        block: &str,
        entry: &Value,
        baseline: bool,
    ) -> Result<()> {
        let window = str_at(entry, "/window_id");
        let remote = str_at(entry, "/host_id") != self.host.as_deref();
        if remote {
            self.remote.insert(block.to_owned());
        } else {
            self.remote.remove(block);
        }
        let prior: Option<(bool, Option<bool>)> = store
            .conn()
            .query_row(
                "SELECT b.missing_since IS NOT NULL,
                    CASE WHEN b.session_id IS NOT NULL AND
                       (?5 OR b.child_pid IS NOT NULL OR b.last_exit IS NOT NULL
                        OR (b.fg_pid IS NULL AND NOT EXISTS (
                            SELECT 1 FROM task WHERE worker_lineage = b.lineage AND pane_state != 'closed')))
                       THEN b.session_id = ?3 AND b.window_id IS ?4 END
             FROM block b JOIN live l ON l.lineage = b.lineage AND l.instance_id = b.instance_id
             WHERE l.instance_id = ?1 AND l.live_id = ?2",
                params![self.instance, block, session, window, remote],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let deferred = self.deferred.remove(block);
        let returning =
            deferred.is_some() || self.holds.contains_key(block) || prior.is_some_and(|p| p.0);
        let unplanned = deferred.flatten();
        if let Some(lineage) = unplanned.as_deref() {
            // Between the two listings a pane held for retirement can move or return through Undo.
            let tx = store.write()?;
            task::protect_moved(&tx, lineage, session, window)?;
            let closing: Option<String> = tx
                .query_row(
                    "SELECT id FROM task WHERE worker_lineage = ?1 AND pane_state = 'closing'",
                    [lineage],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = &closing
                && self.holds.contains_key(block)
            {
                task::keep(&tx, id, "the pane may return through Undo")?;
            }
            tx.commit()?;
            if closing.is_none() || self.holds.contains_key(block) {
                self.planned |=
                    crate::restore::plan(store, &self.instance, lineage, None)?.is_some();
            }
        }
        if baseline || returning || prior.and_then(|p| p.1).is_none() {
            self.read_block(rex, store, session, block, returning)?;
        }
        if !returning && prior == Some((false, Some(true))) {
            return Ok(());
        }
        let tx = store.write()?;
        let lineage = lineage_of(&tx, &self.instance, block)?.context("missing pane binding")?;
        if unplanned.is_none() {
            task::protect_moved(&tx, &lineage, session, window)?;
        }
        tx.execute(
            "UPDATE block SET session_id = ?2, window_id = ?3, missing_since = NULL, missing_instance_id = NULL
             WHERE lineage = ?1 AND (session_id IS NOT ?2 OR window_id IS NOT ?3 OR missing_since IS NOT NULL)",
            params![lineage, session, window],
        )?;
        tx.commit()?;
        self.holds.remove(block);
        Ok(())
    }

    // Lists of different sessions do not form one snapshot. Even a block_closed
    // with reason=request may be the source half of session.transfer_window.
    fn missing(&mut self, rex: &mut Rex, store: &mut Store, block: &str, all: bool) -> Result<()> {
        let lineage = lineage_of(store.conn(), &self.instance, block)?;
        let Some(lineage) = lineage else {
            // Neither the listing nor a saved worker identifies a pane to wait for.
            let tx = store.write()?;
            task::block_gone(&tx, block)?;
            tx.commit()?;
            return Ok(());
        };
        let reply = rex.resolve_block(block)?;
        match str_at(&reply, "/results/0/status") {
            Some("resolved") => {
                let target = &reply["results"][0]["target"];
                let session = require_str(target, "/session_id")?;
                let entry = rex.listed_block(&session, block)?;
                return self.present(rex, store, &session, block, &entry, true);
            }
            Some("not_found") => {}
            _ => bail!("Rex could not establish the location of {block}"),
        }
        let (child, since): (Option<i64>, Option<i64>) = store
            .conn()
            .query_row(
                "SELECT CASE WHEN instance_id = ?2 AND last_exit IS NULL THEN child_pid END,
                        missing_since FROM block WHERE lineage = ?1",
                params![lineage, self.instance],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let now = now_ms();
        let since = since.unwrap_or(now);
        let left = (since + MAX_HOLD_MS - now).clamp(0, MAX_HOLD_MS);
        let hold = self.holds.get(block);
        let closed = self.closed.contains(block) || hold.is_some_and(|h| h.closed);
        // A process can be unreadable while Rex still holds it for Undo.
        // Keep the exit watch until the kernel confirms its death.
        let exited = hold.is_some_and(|h| h.exited)
            || match child {
                Some(pid) => kill(Pid::from_raw(i32::try_from(pid)?), None) == Err(Errno::ESRCH),
                None => false,
            };
        let tx = store.write()?;
        // A source close followed by Undo in the destination can hide a live
        // child. A file run's child can also exit while hidden. Only Rex can
        // tell us its exit code, on child_exited or the first read after Undo.
        let pending_file = (closed || exited)
            && tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM task t JOIN task_round r ON r.task_id = t.id
                  WHERE t.worker_lineage = ?1 AND t.result_file IS NOT NULL
                    AND r.finished_at IS NULL AND NOT EXISTS (
                      SELECT 1 FROM remote_task x WHERE x.task_id = t.id))",
                [&lineage],
                |r| r.get::<_, bool>(0),
            )?;
        let deferred = self.deferred.contains_key(block);
        let gone =
            left == 0 || (!deferred && !pending_file && (exited || (closed && child.is_none())));
        if gone && (all || closed) {
            task::block_gone(&tx, &lineage)?;
            self.holds.remove(block);
            self.remote.remove(block);
            self.deferred.remove(block);
        } else {
            if !deferred {
                touch_block(&tx, &self.instance, block)?;
            }
            tx.execute(
                "UPDATE block SET missing_since = ?1, missing_instance_id = ?3
                 WHERE lineage = ?2 AND missing_since IS NULL",
                params![since, lineage, self.instance],
            )?;
            self.holds.insert(
                block.to_owned(),
                Hold {
                    exited,
                    closed,
                    child: child.filter(|_| !exited),
                    deadline: Instant::now()
                        + Duration::from_millis(if gone { 0 } else { left as u64 }),
                },
            );
        }
        tx.commit()?;
        Ok(())
    }
}
