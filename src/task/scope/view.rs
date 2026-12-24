use std::sync::LazyLock;

use super::*;
use crate::task::blocked::OPEN_EPISODE;
use crate::task::{CURRENT_ROUND, turns};

static VISIBLE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "FROM work_scope s LEFT JOIN scope_transfer x
           ON x.scope_id = s.id AND x.{PREPARED}
         WHERE ((s.owner_runtime = ?1 AND s.owner_native_id = ?2)
           OR (x.to_runtime = ?1 AND x.to_native_id = ?2 AND x.to_lineage = ?3))"
    )
});

const SUMMARY: &str = "SELECT json_object('id', s.id, 'goal', s.goal,
  'coordinator', s.coordinator, 'runtime', s.owner_runtime, 'native_id', s.owner_native_id,
  'generation', s.generation, 'finished_at', s.finished_at, 'transfer', x.id, 'to', x.to_name)";

fn rows(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Value>> {
    Ok(conn
        .prepare(sql)?
        .query_map(args, |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn incoming(conn: &Connection, scope: &str) -> Result<Value> {
    conn.query_row(
        "SELECT json_group_array(json_object('task', t.id, 'owner_runtime', t.owner_runtime,
               'owner_native_id', t.owner_native_id) ORDER BY t.id)
         FROM task t JOIN work_scope s ON s.owner_runtime = t.worker_runtime
           AND s.owner_native_id = t.worker_native_id
         WHERE s.id = ?1 AND t.released_at IS NULL",
        [scope],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn tasks(conn: &Connection, scope: &str) -> Result<Vec<Value>> {
    let mut tasks = rows(conn, &format!(
        "SELECT json_object('id', m.task_id, 'parent', m.parent_task_id,
           'title', t.title, 'start_key', a.request_key, 'dismissed_at', m.dismissed_at,
           'registration', CASE WHEN t.id IS NOT NULL THEN 'registered'
             WHEN m.dismissed_at IS NOT NULL THEN 'dismissed'
             WHEN EXISTS (SELECT 1 FROM archive WHERE entity_type = 'task' AND entity_id = m.task_id)
               THEN 'archived' ELSE 'reserved' END,
           'owner_runtime', COALESCE(t.owner_runtime, a.owner_runtime),
           'owner_native_id', COALESCE(t.owner_native_id, a.owner_native_id),
           'worker_runtime', t.worker_runtime, 'worker_native_id', t.worker_native_id,
           'worker', l.live_id, 'host', host.host_id, 'remote', x.task_id, 'worktree', t.worktree,
           'round', r.round, 'state', r.state, 'result_ref', r.result_ref,
           'released_at', t.released_at, 'pane', t.pane_state, 'pane_note', t.pane_note,
           'keep_pane', t.keep_pane, 'blocker', e.id, 'blocker_kind', e.kind,
           'unread', NULL, 'open_turn', NULL,
           'rounds', json((SELECT json_group_array(json_object('round', z.round, 'state', z.state,
             'acked_at', z.acked_at, 'result_ref', z.result_ref, 'waiter_pid', z.waiter_pid,
             'request', q.id, 'request_state', q.state) ORDER BY z.round)
             FROM task_round z LEFT JOIN request q ON q.task_id = z.task_id AND q.round = z.round
             WHERE z.task_id = t.id)),
           'notices', json((SELECT json_group_array(json_object('id', n.id, 'kind', n.kind, 'state', n.state,
             'sent_before_transfer', sn.transfer_id) ORDER BY n.id)
             FROM notice n LEFT JOIN scope_notice sn ON sn.notice_id = n.id
             WHERE n.task_id = t.id AND n.state NOT IN ('delivered','superseded'))))
         FROM scope_member m LEFT JOIN task t ON t.id = m.task_id
         LEFT JOIN remote_task x ON x.task_id = t.id
         LEFT JOIN task_start a ON a.task_id = m.task_id
         LEFT JOIN task_round r ON r.task_id = t.id AND r.round = {current}
         LEFT JOIN epoch host ON host.id = (SELECT MAX(id) FROM epoch)
         LEFT JOIN live l ON l.lineage = t.worker_lineage AND l.instance_id = host.instance_id
           AND t.pane_state != 'closed'
         LEFT JOIN blocked_episode e ON e.task_id = t.id AND {OPEN_EPISODE}
         WHERE m.scope_id = ?1 ORDER BY m.task_id", current = *CURRENT_ROUND
    ), [scope])?;
    for task in &mut tasks {
        if let Some(id) = task["remote"].as_str() {
            let remote = crate::task::remote::describe(conn, id)?.context("missing remote task")?;
            task["host"] = remote["host_id"].clone();
            task["remote"] = remote;
        }
    }
    Ok(tasks)
}

impl Session {
    pub(crate) fn list(&self) -> Result<Value> {
        let actor = &self.actor;
        let conn = self.store.conn();
        let scopes = rows(
            conn,
            &format!("{SUMMARY} {} ORDER BY s.id", *VISIBLE),
            params![actor.runtime.as_str(), actor.native_id, actor.lineage],
        )?;
        // Workers see their coordinator without gaining access to sibling tasks.
        let assignments = rows(conn,
            "SELECT json_object('scope', s.id, 'task', t.id, 'title', t.title,
               'coordinator', s.coordinator, 'generation', s.generation,
               'owner_runtime', t.owner_runtime, 'owner_native_id', t.owner_native_id)
             FROM task t JOIN scope_member m ON m.task_id = t.id JOIN work_scope s ON s.id = m.scope_id
             WHERE t.worker_runtime = ?1 AND t.worker_native_id = ?2 AND t.released_at IS NULL
             ORDER BY t.id", params![actor.runtime.as_str(), actor.native_id])?;
        let reservations: Value = conn.query_row(
            "SELECT json_group_array(json_object('scope', m.scope_id, 'task', m.task_id,
               'key', a.request_key) ORDER BY m.task_id)
             FROM task_start a JOIN scope_member m ON m.task_id = a.task_id
             JOIN work_scope s ON s.id = m.scope_id
             WHERE a.owner_runtime = ?1 AND a.owner_native_id = ?2 AND m.dismissed_at IS NULL
               AND s.finished_at IS NULL AND NOT EXISTS (SELECT 1 FROM task WHERE id = m.task_id)",
            params![actor.runtime.as_str(), actor.native_id],
            |r| r.get(0),
        )?;
        Ok(
            json!({"version":1, "scopes":scopes, "assignments":assignments, "reservations":reservations}),
        )
    }

    pub(crate) fn show(&self, scope: &str) -> Result<Value> {
        let actor = &self.actor;
        let conn = self.store.conn();
        let tx = conn.unchecked_transaction()?;
        let actor_scope = params![
            actor.runtime.as_str(),
            actor.native_id,
            actor.lineage,
            scope
        ];
        let mut view: Value = tx
            .query_row(
                &format!("{SUMMARY} {} AND s.id = ?4", *VISIBLE),
                actor_scope,
                |r| r.get(0),
            )
            .optional()?
            .context("no scope for this conversation")?;
        let items = rows(
            &tx,
            &format!(
                "SELECT json_object('item', i.item, 'state', i.state, 'revision', i.revision,
                    'detail', i.detail, 'evidence', i.evidence, 'generation', i.generation)
             {CURRENT_ITEMS} ORDER BY i.item"
            ),
            [scope],
        )?;
        let mut tasks = tasks(&tx, scope)?;
        let history = rows(
            &tx,
            "SELECT json_object('id', id, 'state', state, 'from', from_name, 'to', to_name,
               'context', context, 'generation', generation,
               'coordinator_assignments_outside_scope', json(incoming))
             FROM scope_transfer WHERE scope_id = ?1 AND state != 'aborted' ORDER BY id",
            [scope],
        )?;
        let incoming = incoming(&tx, scope)?;
        tx.commit()?;
        let mut outstanding = Vec::new();
        for item in &items {
            if item["state"] != "resolved" {
                outstanding.push(json!({"item":item["item"],"state":item["state"]}));
            }
        }
        for task in &mut tasks {
            let id = task["id"].as_str().context("missing task id")?.to_owned();
            if task["registration"] == "reserved" {
                outstanding.push(json!({"task":id,"state":"reserved"}));
            } else if task["registration"] == "registered" && task["released_at"].is_null() {
                if task["owner_runtime"] == actor.runtime.as_str()
                    && task["owner_native_id"] == actor.native_id.as_str()
                    && let Some(record) = turns(conn, self.store.dir(), &id)?
                {
                    task["unread"] = json!(record.unread());
                    task["open_turn"] = json!(record.open_turn());
                }
                if let Err(reason) = acknowledge::settled_controls(conn, self.store.dir(), &id) {
                    task["control"] = json!(reason.to_string());
                }
                outstanding.push(json!({"task":id,"state":task["state"]}));
            } else if task["registration"] == "registered" {
                for round in task["rounds"].as_array().context("missing rounds")? {
                    if round["acked_at"].is_null() {
                        outstanding.push(
                            json!({"task":id,"round":round["round"],"state":"unacknowledged"}),
                        );
                    }
                }
            }
        }
        let generation: i64 = conn
            .query_row(
                &format!("SELECT s.generation {} AND s.id = ?4", *VISIBLE),
                actor_scope,
                |r| r.get(0),
            )
            .optional()?
            .context("the scope changed ownership")?;
        ensure!(
            view["generation"] == generation,
            "the scope changed ownership"
        );
        view["version"] = json!(1);
        view["items"] = Value::Array(items);
        view["tasks"] = Value::Array(tasks);
        view["outstanding"] = Value::Array(outstanding);
        view["transfers"] = Value::Array(history);
        view["coordinator_assignments_outside_scope"] = incoming;
        Ok(view)
    }
}
