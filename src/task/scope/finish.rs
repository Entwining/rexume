use super::*;
use crate::runtime::Tracker;
use crate::task::turns;

fn candidate(
    conn: &Connection,
    dir: &Path,
    task: &str,
    interactive: bool,
) -> Result<Option<Tracker>> {
    acknowledge::settled_controls(conn, dir, task)?;
    if !interactive {
        return Ok(None);
    }
    let record = turns(conn, dir, task)?.context("the worker record is unavailable")?;
    ensure!(record.unread() == 0, "the worker has unread turns");
    Ok(Some(record))
}

impl Session {
    pub(crate) fn finish(&mut self, scope: &str, release: &[String]) -> Result<Value> {
        let conn = self.store.conn();
        coordinator(conn, scope, &self.actor)?;
        let _locks = exclusive(self.store.dir(), release)?;
        let mut held = Vec::new();
        let mut candidates = Vec::new();
        for id in release {
            let (released, interactive): (bool, bool) = conn.query_row(
                "SELECT t.id IS NULL OR t.released_at IS NOT NULL,
                        t.result_file IS NULL AND NOT EXISTS (SELECT 1 FROM remote_task WHERE task_id = t.id)
                 FROM scope_member m LEFT JOIN task t ON t.id = m.task_id
                 WHERE m.scope_id = ?1 AND m.task_id = ?2 AND m.parent_task_id IS NULL
                   AND (t.id IS NOT NULL OR EXISTS
                     (SELECT 1 FROM archive WHERE entity_type = 'task' AND entity_id = m.task_id))",
                params![scope,id], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?.context("--release requires a registered direct task of this scope")?;
            if released {
                continue;
            }
            owned(conn, id, &self.actor)?;
            match candidate(conn, self.store.dir(), id, interactive) {
                Ok(record) => candidates.push((id, record)),
                Err(e) => held.push(json!({"task":id, "reason":e.to_string()})),
            }
        }
        let tx = self.store.write()?;
        coordinator(&tx, scope, &self.actor)?;
        let finished: bool = tx.query_row(
            "SELECT finished_at IS NOT NULL FROM work_scope WHERE id = ?1",
            [scope],
            |r| r.get(0),
        )?;
        if !finished {
            active(&tx, scope)?;
            for (id, record) in candidates {
                owned(&tx, id, &self.actor)?;
                let ready: bool = tx.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM task_round WHERE task_id = ?1 AND acked_at IS NULL)",
                    [id], |r| r.get(0),
                )?;
                if !ready {
                    held.push(
                        json!({"task":id, "reason":"finish and acknowledge every round first"}),
                    );
                } else if crate::task::round_state(&tx, id, None)?.1 != "completed" {
                    held.push(json!({"task":id, "reason":"inspect the outcome and release this task explicitly"}));
                } else if let Err(e) = acknowledge::can_release(&tx, id, record.as_ref(), false) {
                    held.push(json!({"task":id, "reason":e.to_string()}));
                } else {
                    acknowledge::release_task(
                        &tx,
                        id,
                        record.as_ref().map_or(&[], Tracker::resolutions),
                    )?;
                }
            }
            tx.execute(
                &format!("UPDATE work_scope SET finished_at = ?2 WHERE id = ?1
                   AND NOT EXISTS (SELECT 1 {CURRENT_ITEMS} AND i.state != 'resolved')
                   AND NOT EXISTS (SELECT 1 FROM scope_member m LEFT JOIN task t ON t.id = m.task_id
                      WHERE m.scope_id = ?1 AND m.dismissed_at IS NULL AND (t.released_at IS NULL
                        OR EXISTS (SELECT 1 FROM task_round WHERE task_id = t.id AND acked_at IS NULL)))"),
                params![scope, now_ms()],
            )?;
        }
        tx.commit()?;
        let mut result = self.show(scope)?;
        result["held"] = Value::Array(held);
        Ok(result)
    }
}
