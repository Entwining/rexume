use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::params;

use super::{ACTIVE, Binding, Blocked, End, Event, Observation, receipt};
use crate::proc;
use crate::runtime::{Runtime, Tracker, Turn};
use crate::store::{Store, now_ms};
use crate::task::{Interest, blocked};

pub(super) struct Native {
    pub runtime: Runtime,
    pub native_id: String,
    pub controls: Vec<String>,
    pub present: bool,
    path: PathBuf,
    start: u64,
    idle: Option<crate::runtime::agy::Idle>,
}

impl Native {
    pub(super) fn tracker(&self) -> Tracker {
        Tracker::new(
            self.runtime,
            &self.path,
            self.start,
            Default::default(),
            None,
        )
    }
}

/// The worker's pane, with its conversation once its agent has reported one, which a dialog at
/// startup can hold up.
static STATE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT c.runtime, c.native_id, o.start_position, o.transport -> 'controls', c.transcript,
                CASE WHEN b.status='idle' AND b.status_pid=?3 THEN b.status_at END,
                COALESCE(o.agent_pid, ?3),
                b.fg_pid IS ?3 AND (b.fg_start IS NULL OR b.fg_start=?5)
                  AND b.missing_since IS NULL,
                b.status IS 'blocked' AND b.status_pid IS ?3,
                b.status_kind, b.status_message, b.status_at
         FROM remote_execution x
         JOIN block b ON b.lineage=x.lineage AND b.instance_id=?2
         LEFT JOIN occupant o ON o.block_lineage=x.lineage
           AND o.instance_id=?2 AND o.pid=?3 AND o.runtime=?4 AND o.pid_start=?5
         LEFT JOIN conversation c ON c.runtime=o.runtime AND c.native_id=o.native_id
         WHERE x.operation=?1 AND x.{ACTIVE} AND x.file IS NULL"
    )
});

fn state(store: &Store, binding: &Binding) -> Result<(Option<Blocked>, Option<Native>)> {
    let plan = &binding.plan;
    let mut statement = store.conn().prepare_cached(&STATE)?;
    let mut rows = statement.query(params![
        plan.operation,
        plan.target.instance,
        binding.pid,
        plan.program,
        binding.start_key
    ])?;
    let Some(row) = rows.next()? else {
        return Ok((None, None));
    };
    let present: bool = row.get(7)?;
    let blocked = if present && row.get(8)? {
        Some(Blocked {
            kind: row.get(9)?,
            message: row.get(10)?,
            at: row.get(11)?,
        })
    } else {
        None
    };
    let (Some(runtime), Some(native_id)) = (
        row.get::<_, Option<Runtime>>(0)?,
        row.get::<_, Option<String>>(1)?,
    ) else {
        return Ok((blocked, None));
    };
    let transcript: Option<String> = row.get(4)?;
    let idle = match row.get(5)? {
        Some(at) if present => Some(crate::runtime::agy::Idle {
            pid: row.get(6)?,
            at,
            reopened: false,
        }),
        _ => None,
    };
    let path = runtime
        .record(store.dir(), &native_id, transcript.as_deref())
        .context("no worker record")?;
    let controls = row
        .get::<_, Option<String>>(3)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    Ok((
        blocked,
        Some(Native {
            runtime,
            native_id,
            controls,
            present,
            idle,
            path,
            start: u64::try_from(row.get::<_, i64>(2)?)?,
        }),
    ))
}

pub(super) fn native(store: &Store, binding: &Binding) -> Result<Option<Native>> {
    Ok(state(store, binding)?.1)
}

pub(super) fn same_process(binding: &Binding) -> bool {
    proc::start_key(binding.pid) == Some(binding.start_key)
}

static UNFINISHED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT x.binding,(SELECT event FROM remote_receipt WHERE operation=x.operation
           ORDER BY sequence DESC LIMIT 1)
         FROM remote_execution x INDEXED BY remote_execution_open WHERE x.{ACTIVE}"
    )
});

#[derive(Default)]
pub(in crate::task) struct Observers {
    trackers: HashMap<String, (Tracker, Option<i64>)>,
    deadline: Option<Instant>,
}

impl Observers {
    pub(in crate::task) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub(in crate::task) fn pass(
        &mut self,
        store: &mut Store,
        interest: &mut Interest,
    ) -> Result<()> {
        let active = store
            .conn()
            .prepare_cached(&UNFINISHED)?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.deadline = None;
        for (binding, previous) in active {
            let binding: Binding = serde_json::from_str(&binding)?;
            let op = &binding.plan.operation;
            let Some(previous) = previous else {
                if same_process(&binding) {
                    interest.pids.insert(binding.pid);
                } else {
                    receipt::record(
                        store,
                        op,
                        &Event::Refused("launcher exited before acceptance".into()),
                    )?;
                }
                continue;
            };
            let mut previous: Event = serde_json::from_str(&previous)?;
            let event = self
                .read(store, &binding, interest, &previous)
                .unwrap_or_else(|e| {
                    Some(Event::Finished(End::Failed(format!(
                        "executor evidence unavailable: {e}"
                    ))))
                });
            if let Event::Native(worker) = &mut previous {
                worker.resolutions.clear();
            }
            if let Some(event) = event
                && event != previous
            {
                receipt::record(store, op, &event)?;
                if event.terminal() {
                    self.trackers.remove(op);
                } else if let Some((tracker, _)) = self.trackers.get_mut(op) {
                    tracker.resolutions_saved();
                }
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        store: &Store,
        binding: &Binding,
        interest: &mut Interest,
        previous: &Event,
    ) -> Result<Option<Event>> {
        let plan = &binding.plan;
        let alive = same_process(binding);
        if alive {
            interest.pids.insert(binding.pid);
        }
        let gone = || {
            End::Failed("executor process ended without a recorded result; outcome unknown".into())
        };
        if plan.result_file.is_some() {
            return Ok((!alive).then(|| Event::Finished(gone())));
        }
        let last = match previous {
            Event::Native(last) => Some(&**last),
            _ => None,
        };
        let known = last.and_then(|last| last.native_id.as_ref());
        let (blocked, worker) = state(store, binding)?;
        let Some(worker) = worker else {
            if !alive {
                return Ok(Some(Event::Finished(gone())));
            }
            if known.is_some() {
                return Ok(None);
            }
            let blocked = self.hold(blocked, last, None, false)?;
            // Without a dialog there is nothing to tell, unless one was told and is over.
            return Ok((blocked.is_some() || last.is_some()).then(|| {
                Event::Native(Box::new(Observation {
                    blocked,
                    ..Default::default()
                }))
            }));
        };
        ensure!(
            known.is_none_or(|known| *known == worker.native_id),
            "worker conversation changed"
        );
        let (tracker, ended) = self
            .trackers
            .entry(plan.operation.clone())
            .or_insert_with(|| (worker.tracker(), None));
        ensure!(tracker.path() == worker.path, "worker record moved");
        tracker.update_with_idle(worker.idle)?;
        ensure!(!tracker.replaced(), "worker record replaced");
        let end = if let Some(sealed) = tracker.chosen() {
            Some(match &sealed.turn {
                Turn::Completed { reference, text } => End::Completed {
                    reference: reference.clone(),
                    text: text.clone(),
                },
                Turn::Failed { text } => End::Failed(text.clone()),
                Turn::Cancelled => End::Cancelled,
                _ => anyhow::bail!("unsealed turn"),
            })
        } else {
            (!alive).then(gone)
        };
        let mut observation = Observation {
            native_id: Some(worker.native_id),
            resolutions: tracker.resolutions().to_vec(),
            end,
            ..Default::default()
        };
        if observation.end.is_none() {
            interest.files.insert(worker.path);
            observation.turn = tracker.open_turn();
            observation.request = tracker.pending_request().cloned();
            if observation.request.is_some() {
                observation.blocked = blocked;
            } else {
                if last.is_some_and(|last| last.request.is_some()) {
                    *ended = Some(now_ms());
                }
                let ended = *ended;
                observation.blocked = self.hold(blocked, last, ended, true)?;
            }
        }
        Ok(Some(Event::Native(Box::new(observation))))
    }

    /// Holds back a block that only the status shows until it has lasted its grace, counted from
    /// the end of the request before it. A fresh status timestamp doesn't restart a block already
    /// reported.
    fn hold(
        &mut self,
        blocked: Option<Blocked>,
        last: Option<&Observation>,
        ended: Option<i64>,
        started: bool,
    ) -> Result<Option<Blocked>> {
        let now = now_ms();
        if !last.is_some_and(|last| last.request.is_none() && last.blocked.is_some())
            && let Some(status) = &blocked
            && let Some(due) = blocked::due_at(started, status.kind.as_deref(), status.at, ended)
            && due > now
        {
            let at = Instant::now() + Duration::from_millis(u64::try_from(due - now)?);
            self.deadline = Some(self.deadline.map_or(at, |prior| prior.min(at)));
            return Ok(None);
        }
        Ok(blocked)
    }
}
