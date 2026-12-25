//! Follows an interactive task's worker from `task add` until `task release`, between rounds as well
//! as during them: a dialog it waits on, and the turns it finishes that no round took.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::Connection;

use super::blocked::{self, OPEN_EPISODE, Told};
use super::evidence::{self, PANE_COLUMNS, Pane};
use super::notice::{self, Kind};
use super::{Interest, OPEN};
use crate::runtime::{InputRequest, Resolution, Runtime, Tracker};
use crate::store::{Store, now_ms};

/// The tasks the daemon watches, with the pane `b` and process of each one's conversation. Until its
/// agent reports one, which a dialog at startup can hold up, the process is the one registered.
pub(super) static WATCHED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {PANE_COLUMNS}, t.id, t.worker_runtime, t.worker_native_id, c.transcript,
           t.position,
           CASE WHEN t.worker_native_id IS NOT NULL THEN o.pid
                WHEN b.instance_id = t.worker_instance_id THEN t.worker_pid END,
           r.round, e.id IS NOT NULL,
           (SELECT MAX(m.round) FROM task_round m WHERE m.task_id = t.id),
           (SELECT MAX(n.unread_end) FROM notice n WHERE n.task_id = t.id),
           EXISTS (SELECT 1 FROM notice n WHERE n.task_id = t.id AND n.state = 'pending'),
           e.input_request
         FROM task t
         LEFT JOIN conversation c ON c.runtime = t.worker_runtime AND c.native_id = t.worker_native_id
         LEFT JOIN block b ON b.lineage = t.worker_lineage
         LEFT JOIN epoch i ON i.id = (SELECT MAX(id) FROM epoch)
         LEFT JOIN occupant o ON o.block_lineage = t.worker_lineage
           AND o.runtime = t.worker_runtime AND o.native_id = t.worker_native_id
           AND (o.instance_id IS NULL OR o.instance_id = b.instance_id)
         LEFT JOIN task_round r ON r.task_id = t.id AND {OPEN}
         LEFT JOIN blocked_episode e ON e.task_id = t.id AND {OPEN_EPISODE}
         WHERE t.result_file IS NULL AND t.released_at IS NULL AND t.pane_state != 'closed'
           AND NOT EXISTS (SELECT 1 FROM remote_task x WHERE x.task_id=t.id)"
    )
});

struct Watched {
    pane: Pane,
    task: String,
    conversation: Option<(Runtime, String)>,
    transcript: Option<String>,
    position: i64,
    process: Option<i64>,
    round: Option<i64>,
    told: Option<Told>,
    latest: i64,
    reported: Option<i64>,
    pending: bool,
}

#[derive(Default)]
pub(super) struct Watch {
    /// Keyed by the task's latest round: the rounds the tracker knows to have taken turns are those
    /// that existed when it was made.
    trackers: HashMap<(String, i64), Tracker>,
    next: Option<Instant>,
}

/// What a pass read before its transaction.
#[derive(Default)]
struct Observed {
    /// Where the unread turns of each task with no open round end, keyed as the trackers are.
    ends: HashMap<(String, i64), i64>,
    /// The request each task's worker waits on, for the tasks whose record could be read.
    pending: HashMap<String, Option<InputRequest>>,
    /// How requests that an episode shows without a response ended.
    resolutions: Vec<(String, Vec<Resolution>)>,
    /// Whether an episode, a response, or an unread notice may need writing.
    write: bool,
}

impl Watch {
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// `rounds`: the trackers of the open rounds, keyed by task and round and read in this pass.
    pub fn pass(
        &mut self,
        store: &mut Store,
        rounds: &HashMap<(String, i64), Tracker>,
        interest: &mut Interest,
    ) -> Result<()> {
        let observed = self.observe(store, rounds, interest)?;
        self.apply(store, &observed)?;
        for tracker in self.trackers.values_mut() {
            tracker.resolutions_saved();
        }
        Ok(())
    }

    /// Reads the watched tasks and, for each whose open round has no tracker, its worker's record,
    /// outside any transaction.
    fn observe(
        &mut self,
        store: &Store,
        rounds: &HashMap<(String, i64), Tracker>,
        interest: &mut Interest,
    ) -> Result<Observed> {
        let watched = read(store.conn())?;
        let mut kept = HashSet::new();
        let mut observed = Observed::default();
        for task in &watched {
            let of_round = task
                .round
                .and_then(|round| rounds.get(&(task.task.clone(), round)));
            let tracker = match of_round {
                Some(tracker) => Some(tracker),
                None => self.read_record(store, task, interest, &mut kept)?,
            };
            let Some(tracker) = tracker.filter(|tracker| !tracker.replaced()) else {
                continue;
            };
            observed
                .pending
                .insert(task.task.clone(), tracker.pending_request().cloned());
            if task.round.is_none()
                && let Some(end) = tracker.unread_end()
            {
                observed
                    .ends
                    .insert((task.task.clone(), task.latest), i64::try_from(end)?);
            }
        }
        // The pane of a task that is no longer watched may have closed right after an answer, so
        // its record is read once more.
        for (_, tracker) in self
            .trackers
            .iter_mut()
            .filter(|(key, _)| !kept.contains(key))
        {
            if let Err(e) = tracker.update() {
                log::debug!("`{}` could not be read: {e:#}", tracker.path().display());
            }
        }
        for ((task, _), tracker) in &self.trackers {
            if !blocked::answered(store.conn(), task, tracker.resolutions())?.is_empty() {
                observed
                    .resolutions
                    .push((task.clone(), tracker.resolutions().to_vec()));
            }
        }
        self.trackers.retain(|key, _| kept.contains(key));
        observed.write = !observed.resolutions.is_empty()
            || watched
                .iter()
                .any(|task| changing(task, &observed) || unread_untold(task, &observed.ends));
        Ok(observed)
    }

    fn apply(&mut self, store: &mut Store, observed: &Observed) -> Result<()> {
        if !observed.write {
            self.next = None;
            return Ok(());
        }
        let mut recheck: Option<i64> = None;
        let tx = store.write()?;
        for (task, resolutions) in &observed.resolutions {
            blocked::respond(&tx, task, resolutions)?;
        }
        // A task command may have released the task, started a round, or ended the episode since
        // the read.
        for task in &read(&tx)? {
            let id = &task.task;
            if changing(task, observed)
                && let Some(at) = blocked::follow(
                    &tx,
                    id,
                    task.round,
                    task.told.as_ref(),
                    &task.pane,
                    (task.process, task.conversation.is_some()),
                    observed.pending.get(id),
                )?
            {
                recheck = Some(recheck.map_or(at, |r| r.min(at)));
            }
            if unread_untold(task, &observed.ends) {
                notice::write(&tx, Kind::Unread, id, None, now_ms(), None)?;
            }
        }
        tx.commit()?;
        self.next = recheck
            .map(|at| -> Result<Instant> {
                Ok(Instant::now() + Duration::from_millis(u64::try_from((at - now_ms()).max(0))?))
            })
            .transpose()?;
        Ok(())
    }

    /// The tracker of the worker's record, read to its end.
    fn read_record(
        &mut self,
        store: &Store,
        task: &Watched,
        interest: &mut Interest,
        kept: &mut HashSet<(String, i64)>,
    ) -> Result<Option<&Tracker>> {
        let Some((runtime, native_id)) = &task.conversation else {
            return Ok(None);
        };
        let Some(path) = runtime.record(store.dir(), native_id, task.transcript.as_deref()) else {
            return Ok(None);
        };
        let key = (task.task.clone(), task.latest);
        if self.trackers.get(&key).is_none_or(|t| t.path() != path) {
            let position = u64::try_from(task.position)?;
            let taken = evidence::taken(store.conn(), &task.task)?;
            let tracker = Tracker::new(*runtime, &path, position, taken, None);
            self.trackers.insert(key.clone(), tracker);
        }
        let Some(tracker) = self.trackers.get_mut(&key) else {
            return Ok(None);
        };
        if let Err(e) = evidence::update(store.conn(), &task.task, *runtime, tracker) {
            log::debug!(
                "task {}: the worker's record could not be read: {e:#}",
                task.task
            );
            return Ok(None);
        }
        interest.files.insert(path);
        kept.insert(key);
        Ok(Some(tracker))
    }
}

fn read(conn: &Connection) -> Result<Vec<Watched>> {
    Ok(conn
        .prepare_cached(&WATCHED)?
        .query_map([], |row| {
            Ok(Watched {
                pane: Pane::from_row(row)?,
                task: row.get(9)?,
                conversation: row.get::<_, Option<_>>(10)?.zip(row.get(11)?),
                transcript: row.get(12)?,
                position: row.get(13)?,
                process: row.get(14)?,
                round: row.get(15)?,
                told: if row.get(16)? {
                    let request = blocked::recorded(row, 20)?;
                    Some(Told { request })
                } else {
                    None
                },
                latest: row.get(17)?,
                reported: row.get(18)?,
                pending: row.get(19)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether the task's episode begins or ends with what its pane reports and its record shows.
fn changing(task: &Watched, observed: &Observed) -> bool {
    let reported = blocked::reported(&task.pane, task.process);
    match &task.told {
        Some(told) => !reported || blocked::changed(told, observed.pending.get(&task.task)),
        None => reported,
    }
}

/// Whether the task, with no round open and no notice pending, has turns past those its notices
/// reported. A notice still pending reports them itself when it is sent.
fn unread_untold(task: &Watched, ends: &HashMap<(String, i64), i64>) -> bool {
    task.round.is_none()
        && !task.pending
        && ends
            .get(&(task.task.clone(), task.latest))
            .is_some_and(|&end| task.reported.is_none_or(|reported| end > reported))
}

#[cfg(test)]
mod tests;
