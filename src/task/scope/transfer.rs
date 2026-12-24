use super::*;
use crate::task::{handoff, queue};

fn members(conn: &Connection, scope: &str) -> Result<Vec<String>> {
    Ok(conn.prepare(
        "SELECT task_id FROM scope_member WHERE scope_id = ?1 AND dismissed_at IS NULL ORDER BY task_id"
    )?.query_map([scope], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

const VISIBLE_TAB: &str = "the coordinator needs a visible tab";

fn visible_recipient(
    conn: &Connection,
    actor: &mut Caller,
    block: &str,
) -> Result<handoff::Recipient> {
    let (target, window) = handoff::verify(conn, actor, block)?;
    ensure!(window.is_some(), VISIBLE_TAB);
    Ok(target)
}

fn check_target(
    conn: &Connection,
    scope: &str,
    actor: &Caller,
    block: &str,
    target: &handoff::Recipient,
) -> Result<()> {
    let matched: bool = conn.query_row(
        "SELECT daemon_version IS ?1 FROM epoch WHERE id = (SELECT MAX(id) FROM epoch)",
        [env!("CARGO_PKG_VERSION")],
        |r| r.get(0),
    )?;
    ensure!(matched, "use a matching daemon for scope handoff");
    ensure!(
        *target == handoff::recipient(conn, &actor.instance, block)?,
        "the recipient changed during handoff"
    );
    let visible: bool = conn.query_row(
        "SELECT window_id IS NOT NULL FROM block WHERE lineage = ?1",
        [&target.lineage],
        |r| r.get(0),
    )?;
    ensure!(visible, VISIBLE_TAB);
    let remote: Option<String> = conn
        .query_row(
            "SELECT x.task_id FROM scope_member m JOIN remote_task x ON x.task_id = m.task_id
         JOIN task t ON t.id = x.task_id
         WHERE m.scope_id = ?1 AND (t.released_at IS NULL OR EXISTS
           (SELECT 1 FROM task_round r WHERE r.task_id = t.id AND r.acked_at IS NULL))
         LIMIT 1",
            [scope],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = remote {
        anyhow::bail!("collect and release remote task {id} before handoff");
    }
    handoff::eligible(conn, target)
}

impl Session {
    pub(crate) fn prepare(
        &mut self,
        scope: &str,
        to: &str,
        name: &str,
        context: &str,
    ) -> Result<Value> {
        nonempty(name)?;
        nonempty(context)?;
        let conn = self.store.conn();
        let generation = coordinator(conn, scope, &self.actor)?;
        active(conn, scope)?;
        let ids = members(conn, scope)?;
        let _locks = exclusive(self.store.dir(), &ids)?;
        let stale = ids
            .iter()
            .map(|id| handoff::stale_waiters(conn, id))
            .collect::<Result<Vec<_>>>()?;
        let target = visible_recipient(conn, &mut self.actor, to)?;
        ensure!(
            target.lineage != self.actor.lineage
                && (target.runtime != self.actor.runtime
                    || target.native_id != self.actor.native_id),
            "choose a different conversation in another pane"
        );
        let tx = self.store.write()?;
        ensure!(
            coordinator(&tx, scope, &self.actor)? == generation && ids == members(&tx, scope)?,
            "the scope changed during handoff"
        );
        active(&tx, scope)?;
        check_target(&tx, scope, &self.actor, to, &target)?;
        for (id, stale) in ids.iter().zip(stale) {
            handoff::clear_waiters(&tx, id, stale)?;
            let ready: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM task WHERE id = ?1) AND NOT EXISTS
                   (SELECT 1 FROM task_round WHERE task_id = ?1 AND waiter_pid IS NOT NULL)",
                [id],
                |r| r.get(0),
            )?;
            ensure!(ready, "task {id} has a waiter or an unregistered launch");
        }
        let transfer = new_id();
        tx.execute(
            "INSERT INTO scope_transfer (id, scope_id, generation, from_runtime, from_native_id,
               from_name, to_runtime, to_native_id, to_lineage, to_name, context, incoming)
             SELECT ?1, id, generation, owner_runtime, owner_native_id, coordinator, ?3, ?4, ?5, ?6, ?7, ?8
             FROM work_scope WHERE id = ?2",
            params![transfer, scope, target.runtime.as_str(), target.native_id, target.lineage, name, context,
                    view::incoming(&tx, scope)?],
        )?;
        tx.commit()?;
        self.status(&transfer)
    }

    pub(crate) fn status(&self, transfer: &str) -> Result<Value> {
        self.store
            .conn()
            .query_row(
                "SELECT json_object('version', 1, 'id', id, 'scope', scope_id, 'state', state,
               'generation', generation + (state = 'accepted'), 'from', from_name,
               'to', to_name, 'decided_at', decided_at)
             FROM scope_transfer WHERE id = ?1 AND ((from_runtime = ?2 AND from_native_id = ?3)
               OR (to_runtime = ?2 AND to_native_id = ?3))",
                params![transfer, self.actor.runtime.as_str(), self.actor.native_id],
                |r| r.get(0),
            )
            .optional()?
            .context("no transfer for this conversation")
    }

    pub(crate) fn decide(&mut self, transfer: &str, accept: bool) -> Result<Value> {
        let status = self.status(transfer)?;
        let decision = if accept { "accepted" } else { "aborted" };
        if status["state"] == decision {
            return Ok(status);
        }
        ensure!(status["state"] == "prepared", "transfer already decided");
        let scope = status["scope"].as_str().context("missing scope")?;
        let conn = self.store.conn();
        let ids = members(conn, scope)?;
        let _locks = exclusive(self.store.dir(), &ids)?;
        let target = if accept {
            for id in &ids {
                acknowledge::settled_controls(conn, self.store.dir(), id)?;
            }
            let block = self.actor.block.clone();
            let target = visible_recipient(conn, &mut self.actor, &block)?;
            ensure!(
                target.runtime == self.actor.runtime && target.native_id == self.actor.native_id,
                "accept from the recipient's foreground conversation"
            );
            Some(target)
        } else {
            None
        };
        let tx = self.store.write()?;
        let changed = tx.execute(
            &format!("UPDATE scope_transfer SET state = ?2, decided_at = ?3 WHERE id = ?1 AND {PREPARED}
               AND generation = (SELECT generation FROM work_scope WHERE id = scope_transfer.scope_id)
               AND ((to_runtime = ?4 AND to_native_id = ?5 AND (to_lineage = ?6 OR ?2 = 'aborted'))
                 OR (?2 = 'aborted' AND from_runtime = ?4 AND from_native_id = ?5))"),
            params![transfer, decision, now_ms(), self.actor.runtime.as_str(), self.actor.native_id, self.actor.lineage],
        )?;
        ensure!(changed == 1, "stale transfer or wrong recipient");
        if let Some(target) = target {
            check_target(&tx, scope, &self.actor, &self.actor.block, &target)?;
            replace(&tx, scope, transfer)?;
        }
        for id in ids {
            queue::advance(&tx, &id, None)?;
        }
        tx.commit()?;
        self.status(transfer)
    }
}

pub(super) fn replace(tx: &Transaction, scope: &str, transfer: &str) -> Result<()> {
    // A sent notice can only be reconciled against its original recipient. A pending
    // one follows the new owner and is claimed only after rechecking that owner.
    let refusal: Option<String> = tx.query_row(
        "SELECT t.id FROM scope_member m JOIN task t ON t.id = m.task_id
         JOIN work_scope s ON s.id = m.scope_id
         WHERE m.scope_id = ?1 AND m.parent_task_id IS NULL AND
           (t.owner_runtime != s.owner_runtime OR t.owner_native_id != s.owner_native_id
            OR EXISTS (SELECT 1 FROM notice WHERE task_id = t.id AND state = 'sending')
            OR EXISTS (SELECT 1 FROM request WHERE task_id = t.id AND state IN ('sending','unknown')))
         LIMIT 1",
        [scope], |r| r.get(0),
    ).optional()?;
    if let Some(id) = refusal {
        anyhow::bail!("task {id} has a different owner or an unsettled send");
    }
    tx.execute(
        "INSERT INTO scope_notice (notice_id, transfer_id)
         SELECT n.id, ?2 FROM notice n JOIN scope_member m ON m.task_id = n.task_id
         WHERE m.scope_id = ?1 AND m.parent_task_id IS NULL
           AND n.state IN ('sent','accepted','unknown')
         ON CONFLICT (notice_id) DO NOTHING",
        params![scope, transfer],
    )?;
    tx.execute(
        "UPDATE work_scope SET owner_runtime = x.to_runtime, owner_native_id = x.to_native_id,
           generation = x.generation + 1, coordinator = x.to_name
         FROM scope_transfer x WHERE work_scope.id = ?1 AND x.id = ?2 AND x.scope_id = work_scope.id",
        params![scope, transfer],
    )?;
    tx.execute(
        "UPDATE task SET owner_runtime = s.owner_runtime, owner_native_id = s.owner_native_id
         FROM scope_member m JOIN work_scope s ON s.id = m.scope_id
         WHERE m.scope_id = ?1 AND m.parent_task_id IS NULL AND task.id = m.task_id",
        [scope],
    )?;
    Ok(())
}
