mod reconcile;

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

use super::block::{
    agent_gone, exited_agent, foreground_pid, set_foreground, set_status, touch_block,
};
use crate::proc;
use crate::rex::{Rex, is_root, items, root_status, str_at};
use crate::store::{Store, bind_live};

#[derive(Default)]
pub(super) struct View {
    instance: String,
    host: Option<String>,
    sessions: HashSet<String>,
    closed: HashSet<String>,
    remote: HashSet<String>,
    holds: HashMap<String, Hold>,
    // A lineage still needs planning unless start already handled it.
    deferred: HashMap<String, Option<String>>,
    destroyed: bool,
    pub(super) exited: bool,
    pub(super) planned: bool,
}

struct Hold {
    exited: bool,
    child: Option<i64>,
    deadline: Instant,
    closed: bool,
}

enum Change<'a> {
    Foreground(Option<&'a Value>, Option<i64>),
    Status(Option<&'a Value>),
    Exit(Option<i64>),
    None,
}

impl View {
    // An earlier listing can have bound the ID without finishing restore planning.
    // Keep the old foreground until the first read on this instance.
    fn defer_hidden(&mut self, store: &mut Store, handled: &HashSet<String>) -> Result<()> {
        let tx = store.write()?;
        let hidden = tx
            .prepare(
                "SELECT DISTINCT COALESCE(current.live_id, l.live_id), b.lineage
             FROM task t JOIN block b ON b.lineage = t.worker_lineage
             JOIN live l ON l.lineage = b.lineage
             LEFT JOIN live current ON current.instance_id = ?1 AND current.lineage = b.lineage
             WHERE t.pane_state != 'closed' AND b.instance_id != ?1",
            )?
            .query_map([&self.instance], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, lineage) in hidden {
            bind_live(&tx, &self.instance, &id, &lineage)?;
            self.deferred
                .insert(id, (!handled.contains(&lineage)).then_some(lineage));
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn new(instance: &str) -> Self {
        Self {
            instance: instance.to_owned(),
            ..Self::default()
        }
    }

    fn read_block(
        &mut self,
        rex: &mut Rex,
        store: &mut Store,
        session: &str,
        block: &str,
        returning: bool,
    ) -> Result<()> {
        let process = rex.block_method(session, block, "process");
        let status = rex.block_method(session, block, "program_status");
        // Never clear a hold from cached process or status evidence.
        let (process, status) = if returning && store.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM live l WHERE l.instance_id = ?1 AND l.live_id = ?2
               AND (EXISTS (SELECT 1 FROM occupant WHERE block_lineage = l.lineage)
                    OR EXISTS (SELECT 1 FROM task WHERE worker_lineage = l.lineage AND pane_state != 'closed')
                    OR EXISTS (SELECT 1 FROM restore WHERE instance_id = ?1 AND block_lineage = l.lineage)))",
            params![self.instance,block], |r| r.get::<_, bool>(0),
        )? {
            (Some(process?), Some(status?))
        } else {
            (process.ok(), status.ok())
        };
        let local = !self.remote.contains(block);
        let identity = process
            .as_ref()
            .filter(|_| local)
            .and_then(|p| foreground_pid(p.get("foreground")))
            .and_then(proc::identity);
        let exited = exited_agent(store.conn(), &self.instance, block)?;
        let tx = store.write()?;
        let lineage = touch_block(&tx, &self.instance, block)?;
        if let Some(agent) = exited {
            agent_gone(&tx, &lineage, agent)?;
        }
        if let Some(process) = process {
            let child = process
                .pointer("/child/pid")
                .and_then(Value::as_i64)
                .filter(|pid| *pid > 0 && local);
            tx.execute(
                "UPDATE block SET child_pid = ?1 WHERE lineage = ?2",
                params![child, lineage],
            )?;
            set_foreground(&tx, &lineage, process.get("foreground"), None, identity)?;
            if let Some(code) = process
                .pointer("/last_exit/exit_code")
                .and_then(Value::as_i64)
            {
                tx.execute(
                    "UPDATE block SET last_exit = ?1 WHERE lineage = ?2",
                    params![code, lineage],
                )?;
                self.exited = true;
            }
        }
        // A failed read leaves the status as recorded, so a server dying mid-read cannot erase the
        // `working` a restore continues from.
        if let Some(status) = status {
            set_status(&tx, &lineage, root_status(&status))?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn handle(&mut self, store: &mut Store, event: &Value) -> Result<bool> {
        let payload = event.get("payload").unwrap_or(&Value::Null);
        match str_at(event, "/event") {
            Some(
                name @ ("session_created"
                | "session_destroyed"
                | "block_created"
                | "session_view_changed"
                | "block_closed"),
            ) => {
                let session = str_at(event, "/session_id")
                    .or(str_at(payload, "/session/session_id"))
                    .or(str_at(payload, "/session_id"));
                if name == "block_closed" {
                    if let Some(block) = str_at(payload, "/block_id").or(str_at(event, "/block_id"))
                    {
                        self.closed.insert(block.to_owned());
                    }
                } else if name == "session_destroyed" {
                    self.destroyed = true;
                } else if let Some(session) = session
                    && (name != "session_view_changed" || self.tracks(store, session)?)
                {
                    self.sessions.insert(session.to_owned());
                }
                Ok(true)
            }
            Some(name) => {
                let changed = self.block_event(store, name, event, payload)?;
                if name == "child_exited"
                    && let Some(block) = str_at(event, "/block_id")
                    && self.holds.get(block).is_some_and(|h| h.closed)
                {
                    self.closed.insert(block.to_owned());
                }
                // At creation Rex may not have started the terminal's child yet.
                if name == "process_changed"
                    && let (Some(block), Some(session)) =
                        (str_at(event, "/block_id"), str_at(event, "/session_id"))
                    && !self.remote.contains(block)
                    && store.conn().query_row(
                        "SELECT EXISTS (SELECT 1 FROM live l JOIN block b ON b.lineage = l.lineage
                          WHERE l.instance_id = ?1 AND l.live_id = ?2 AND b.child_pid IS NULL
                            AND b.fg_pid IS NOT NULL AND b.last_exit IS NULL)",
                        params![self.instance, block],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    self.sessions.insert(session.to_owned());
                }
                Ok(changed)
            }
            None => Ok(false),
        }
    }

    pub(super) fn block_event(
        &self,
        store: &mut Store,
        name: &str,
        event: &Value,
        payload: &Value,
    ) -> Result<bool> {
        let change = match name {
            "process_changed" => Change::Foreground(
                payload.get("foreground"),
                payload.get("generation").and_then(Value::as_i64),
            ),
            "program_status_changed" if is_root(payload) => Change::Status(payload.get("record")),
            // Rex drops `working` and `blocked` at a new shell prompt, and Pi marks prompts inside
            // its own turns, so a removal for a prompt is not the program's report.
            "program_status_removed"
                if removes_root(payload) && str_at(payload, "/reason") != Some("prompt") =>
            {
                Change::Status(None)
            }
            "child_exited" => Change::Exit(payload.get("exit_code").and_then(Value::as_i64)),
            // Such as `program_resume_changed`, subscribed to because Rex sends it when the record of
            // a program it resumed goes after the program's exit, which may move nothing else.
            _ => Change::None,
        };
        let Some(block) = str_at(event, "/block_id") else {
            return Ok(false);
        };
        // The first full read after Undo needs the old foreground to plan the restore.
        if self.deferred.contains_key(block) {
            return Ok(false);
        }
        let exited = exited_agent(store.conn(), &self.instance, block)?;
        if matches!(change, Change::None) && exited.is_none() {
            return Ok(false);
        }
        let identity = match change {
            Change::Foreground(foreground, _) if !self.remote.contains(block) => {
                foreground_pid(foreground).and_then(proc::identity)
            }
            _ => None,
        };
        let tx = store.write()?;
        let lineage = touch_block(&tx, &self.instance, block)?;
        if let Some(agent) = exited {
            agent_gone(&tx, &lineage, agent)?;
        }
        match change {
            Change::Foreground(foreground, generation) => {
                set_foreground(&tx, &lineage, foreground, generation, identity)?;
            }
            Change::Status(record) => set_status(&tx, &lineage, record)?,
            // Rex reports the empty foreground late or never, as after a program that printed
            // just before it exited.
            Change::Exit(code) => {
                set_foreground(&tx, &lineage, None, None, None)?;
                tx.execute(
                    "UPDATE block SET last_exit = ?1 WHERE lineage = ?2",
                    params![code, lineage],
                )?;
            }
            Change::None => {}
        }
        tx.commit()?;
        Ok(true)
    }
}

fn removes_root(payload: &Value) -> bool {
    items(payload, "/ids")
        .iter()
        .any(|id| id.as_str() == Some(""))
}
