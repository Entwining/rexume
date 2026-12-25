use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, params};

use super::channel::{Channel, read};
use super::{End, Event, Observation, Receipt, Request, Route};
use crate::event::Queue;
use crate::store::{Store, now_ms};
use crate::task::{OPEN, blocked, control::shown_request, evidence::Pane, outcome, queue::Queued};

#[derive(Default)]
pub(in crate::task) struct Streams(HashMap<String, Link>);

struct Link {
    stop: UnixStream,
    disconnecting: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Drop for Streams {
    fn drop(&mut self) {
        // Even a daemon stopped by hand must release Rex's foreground forwards.
        for (_, link) in self.0.drain() {
            drop(link.stop);
            let _ = link.thread.join();
        }
    }
}

impl Streams {
    pub(in crate::task) fn pass(&mut self, store: &Store, local: &crate::rex::Cli) -> Result<()> {
        // A reconnect can clear the disconnect note before the old thread exits.
        // Finish its write before reading which tasks need a new stream.
        for (_, link) in self.0.extract_if(|_, link| {
            link.disconnecting.load(Ordering::Acquire) || link.thread.is_finished()
        }) {
            let _ = link.thread.join();
        }
        let mut active = store
            .conn()
            .prepare_cached(&format!(
                "SELECT x.task_id,x.route,x.cursor FROM task_round r CROSS JOIN remote_task x
             ON x.task_id=r.task_id WHERE {OPEN} AND x.note IS NULL"
            ))?
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<HashMap<String, (String, i64)>>>()?;
        self.0.retain(|id, _| active.remove(id).is_some());
        for (id, (route, cursor)) in active {
            let route: Route = serde_json::from_str(&route)?;
            let (stop, signal) = UnixStream::pair()?;
            let mut db = Store::open(store.dir())?;
            let key = id.clone();
            let local = local.clone();
            let disconnecting = Arc::new(AtomicBool::new(false));
            let failed = Arc::clone(&disconnecting);
            let thread = std::thread::Builder::new().spawn(move || {
                if let Err(error) = receive(&local, &mut db, &route, cursor, &signal) {
                    log::warn!("task {key}: remote link stopped: {error:#}");
                    failed.store(true, Ordering::Release);
                    if let Err(e) = disconnected(&mut db, &key) {
                        log::warn!("task {key}: recording disconnect: {e}");
                    }
                }
            })?;
            self.0.insert(
                id,
                Link {
                    stop,
                    disconnecting,
                    thread,
                },
            );
        }
        Ok(())
    }
}

fn disconnected(store: &mut Store, id: &str) -> Result<()> {
    let tx = store.write()?;
    tx.execute(
        "UPDATE remote_task SET note='delivery unknown; use task reconnect to read receipts'
        WHERE task_id=?1",
        [id],
    )?;
    Ok(tx.commit()?)
}

fn receive(
    local: &crate::rex::Cli,
    store: &mut Store,
    route: &Route,
    cursor: i64,
    signal: &UnixStream,
) -> Result<()> {
    let binding = &route.binding;
    let request = Request::Follow {
        binding: binding.clone(),
        after: cursor,
    };
    let channel = Channel::open(
        local,
        &route.host,
        &route.session,
        &binding.plan.target,
        &request,
    )?;
    let queue = &mut Queue::new()?;
    queue.read(channel.io.as_fd(), 1)?;
    queue.read(signal.as_fd(), 2)?;
    loop {
        if queue.wait(None)?.iter().any(|f| f.token == 2) {
            return Ok(());
        }
        let receipt: Receipt = read(&channel.io)?;
        let tx = store.write()?;
        apply(&tx, &binding.plan.task, &receipt)?;
        tx.commit()?;
        if receipt.event.terminal() {
            return Ok(());
        }
    }
}

pub(super) fn apply(tx: &Transaction, id: &str, receipt: &Receipt) -> Result<()> {
    let route = super::route(tx, id)?.context("no remote route")?;
    ensure!(
        route.binding.plan.operation == receipt.operation,
        "receipt for another operation"
    );
    let (cursor, state): (i64, String) = tx.query_row(
        "SELECT x.cursor,r.state FROM remote_task x JOIN task_round r ON r.task_id=x.task_id
         WHERE x.task_id=?1 AND r.round=1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if receipt.sequence <= cursor || crate::task::finished(&state) {
        return Ok(());
    }
    ensure!(receipt.sequence == cursor + 1, "gap in remote evidence");
    ensure!(receipt.event.first() == (cursor == 0), "invalid acceptance");
    tx.execute(
        "UPDATE remote_task SET cursor=?2,turn=NULL,note=NULL WHERE task_id=?1",
        params![id, receipt.sequence],
    )?;
    let end = match &receipt.event {
        Event::Accepted => return Ok(()),
        Event::Refused(note) => {
            return outcome::finish(tx, id, 1, "failed", None, Some(note), Queued::End);
        }
        Event::Native(worker) => {
            let changed = tx.execute(
                "UPDATE remote_task SET native_id=COALESCE(?2,native_id),turn=?3
                WHERE task_id=?1 AND (?2 IS NULL OR native_id IS NULL OR native_id=?2)",
                params![id, worker.native_id, worker.turn],
            )?;
            ensure!(changed == 1, "remote conversation changed");
            ensure!(
                route.binding.plan.result_file.is_none(),
                "file worker reported a conversation"
            );
            blocked::respond(tx, id, &worker.resolutions)?;
            let Some(end) = &worker.end else {
                return follow_block(tx, id, worker, state == "blocked");
            };
            end
        }
        Event::Finished(end) => end,
    };
    let (state, done, note) = match end {
        End::Completed { reference, text } => (
            "completed",
            Some(outcome::Finished {
                result: text.clone(),
                reference: reference.clone(),
            }),
            None,
        ),
        End::Failed(note) => ("failed", None, Some(note.as_str())),
        End::Cancelled => ("cancelled", None, Some("remote turn cancelled")),
    };
    blocked::end(tx, id, now_ms(), blocked::EndReason::StatusChanged)?;
    outcome::finish(tx, id, 1, state, done, note, Queued::End)
}

fn follow_block(tx: &Transaction, id: &str, worker: &Observation, open: bool) -> Result<()> {
    let now = now_ms();
    if worker.blocked.is_none() && worker.request.is_none() {
        return blocked::end(tx, id, now, blocked::EndReason::StatusChanged);
    }
    if open {
        let told = blocked::Told {
            request: shown_request(tx, id)?,
        };
        if !blocked::changed(&told, Some(&worker.request)) {
            return Ok(());
        }
        blocked::end(tx, id, now, blocked::EndReason::InputRequestChanged)?;
    }
    let status = worker.blocked.as_ref();
    let pane = Pane {
        status_kind: status
            .and_then(|b| b.kind.clone())
            .or_else(|| worker.request.as_ref().map(|_| "permission".into())),
        status_message: status.and_then(|b| b.message.clone()),
        status_at: status.and_then(|b| b.at),
        ..Default::default()
    };
    blocked::begin(tx, id, Some(1), &pane, worker.request.as_ref(), now)
}
