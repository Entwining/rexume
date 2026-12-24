use std::convert::Infallible;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::ValueEnum;
use rusqlite::params;
use serde_json::json;

use super::view::View;
use super::{ADAPTER, Daemon, Exit, FIRST_FILE, PIPE, PROCESS_EXIT, WAL};
use crate::restore::Restorer;
use crate::rex::{Pipe, Rex, str_at};
use crate::runtime::Runtime;
use crate::store::{self, archive, now_ms};
use crate::task::{self, Follow, Interest};

const MAX_BACKOFF: Duration = Duration::from_secs(30);

impl Daemon<'_> {
    pub(super) fn serve(&mut self) -> Result<Infallible> {
        let mut backoff = Duration::from_secs(1);
        loop {
            self.wait_for_server()?;
            let started = Instant::now();
            match self.observe() {
                Ok(reason) => log::info!("epoch ended: {reason}"),
                Err(e) if e.is::<Exit>() => return Err(e),
                Err(e) => log::error!("epoch ended with an error: {e:#}"),
            }
            if started.elapsed() > MAX_BACKOFF {
                backoff = Duration::from_secs(1);
            }
            self.sleep(backoff)?;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    fn observe(&mut self) -> Result<&'static str> {
        let (mut child, mut pipe) = self.connect()?;
        self.queue.read(pipe.fd(), PIPE)?;
        let witnessed = self.witness(&mut pipe);
        let mut rex = Rex::Pipe(pipe);
        let result = witnessed.and_then(|(instance, host)| {
            let epoch = {
                let tx = self.store.write()?;
                tx.execute(
                    "INSERT INTO epoch (instance_id, host_id, daemon_version, started_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![instance, host, env!("CARGO_PKG_VERSION"), now_ms()],
                )?;
                let id = tx.last_insert_rowid();
                tx.commit()?;
                id
            };
            log::info!("observing instance {instance} as epoch {epoch}");
            let observed = self.observe_epoch(&mut rex, &instance);
            let reason = match self.options.cli.call("server.status", &json!({})) {
                Ok(status) if str_at(&status, "/instance_id") == Some(instance.as_str()) => {
                    "disconnected"
                }
                _ => "server_gone",
            };
            let error = observed
                .as_ref()
                .err()
                .filter(|e| !e.is::<Exit>())
                .map(|e| format!("{e:#}"));
            let tx = self.store.write()?;
            tx.execute(
                "UPDATE epoch SET ended_at = ?1, end_reason = ?2, error = ?3 WHERE id = ?4",
                params![now_ms(), reason, error, epoch],
            )?;
            tx.commit()?;
            observed.map(|()| reason)
        });
        self.queue.forget_exit(i64::from(child.id()));
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    fn sweep_conversations(&self) -> Result<()> {
        let dir = self.store.dir();
        store::sweep_records(&self.store, Runtime::record_dirs(dir))?;
        for runtime in Runtime::value_variants() {
            let records = runtime.records(dir);
            store::sweep_conversation_files(
                &self.store,
                runtime.as_str(),
                runtime.conversation_dirs(dir),
                records.as_deref(),
            )?;
        }
        Ok(())
    }

    // Calls made while listing a session can themselves buffer a close or Undo.
    // Drain those events before the restores and task pass act on the view.
    fn sync_view(
        &mut self,
        rex: &mut Rex,
        view: &mut View,
        follow: &mut Follow,
    ) -> Result<Option<bool>> {
        let mut recorded = false;
        loop {
            let (events, ended) = pipe_of(rex).events();
            let mut exited = std::mem::take(&mut view.exited);
            for event in &events {
                match str_at(event, "/event") {
                    Some("child_exited") => exited = true,
                    Some("session_view_changed") => follow.view_changed(),
                    _ => {}
                }
                recorded |= view.handle(&mut self.store, event)?;
            }
            if ended {
                return Ok(None);
            }
            // The baseline or the previous flush may have seen an exit just
            // before a close. Collect the result before forgetting the terminal.
            if exited {
                follow.evaluate_open(&mut self.store, &mut Interest::default())?;
            }
            if view.flush(rex, &mut self.store)? {
                follow.view_changed();
                recorded = true;
            }
            if !pipe_of(rex).pending() {
                return Ok(Some(recorded));
            }
        }
    }

    fn observe_epoch(&mut self, rex: &mut Rex, instance: &str) -> Result<()> {
        let gate = vec![
            self.options.exe.to_string_lossy().into_owned(),
            "gate".to_owned(),
            "--state-dir".to_owned(),
            self.options.state_dir.to_string_lossy().into_owned(),
        ];
        let mut follow = Follow::new(self.options.cli.clone());
        follow.instance_started(&mut self.store, instance)?;
        let mut restorer = Restorer::new(gate);
        let handled = restorer.start(rex, &mut self.store, instance)?;
        let mut view = View::new(instance);
        view.baseline(rex, &mut self.store, handled)?;
        {
            let tx = self.store.write()?;
            store::sweep(&tx, instance)?;
            tx.commit()?;
        }
        // Taken before the first restores read the state, so that a hook's commit between that read
        // and the loop, such as the report of a conversation Rex resumed, still wakes them.
        let mut version = self.store.data_version()?;
        if self.sync_view(rex, &mut view, &mut follow)?.is_none() {
            return Ok(());
        }
        restorer.reconcile(rex, &mut self.store, instance);
        // After the first restores so as not to delay them; the next epoch retries what fails here.
        if let Err(e) = archive::sweep(&mut self.store, instance, now_ms()) {
            log::warn!("failed to archive finished records: {e:#}");
        }
        if let Err(e) = self.sweep_conversations() {
            log::warn!("failed to sweep the runtimes' records: {e:#}");
        }
        if let Err(e) = task::sweep_snapshots(&mut self.store) {
            log::warn!("failed to sweep the snapshots: {e:#}");
        }
        let mut follow_due = true;
        loop {
            // `data_version` misses this connection's own commits, so `recorded` wakes the
            // restores for a pane change recorded here.
            let Some(recorded) = self.sync_view(rex, &mut view, &mut follow)? else {
                return Ok(());
            };
            follow_due |= recorded;
            let now = Instant::now();
            let changed = self.store.data_version()?;
            if restorer.deadline().is_some_and(|at| at <= now)
                || restorer.startup_changed(rex, now)
                || recorded
                || changed != version
            {
                version = changed;
                if std::mem::take(&mut view.planned) {
                    restorer.wake();
                }
                restorer.reconcile(rex, &mut self.store, instance);
                follow_due = true;
            }
            if follow_due || follow.deadline().is_some_and(|at| at <= now) {
                follow_due = false;
                match follow.pass(&mut self.store, Some((rex, instance))) {
                    Ok(mut interest) => {
                        interest.pids.extend(view.children());
                        follow_due = self.register(interest, &mut view)?;
                    }
                    Err(e) => log::error!("task pass failed: {e:#}"),
                }
            }
            if follow_due || pipe_of(rex).pending() {
                continue;
            }
            let deadline = [
                restorer.deadline(),
                restorer.probe_deadline(),
                follow.deadline(),
                view.deadline(),
            ]
            .into_iter()
            .flatten()
            .min();
            match self.sleep_until(deadline, &mut view)? {
                Some(woken) => follow_due = woken,
                None => return Ok(()),
            }
        }
    }

    fn sleep_until(&mut self, deadline: Option<Instant>, view: &mut View) -> Result<Option<bool>> {
        let mut follow_due = false;
        for fired in self.wait(deadline.map(|at| at.saturating_duration_since(Instant::now())))? {
            match fired.token {
                ADAPTER => {
                    log::warn!("`rex do` exited; reconnecting");
                    return Ok(None);
                }
                WAL => self.store.settle()?,
                token if token >= PROCESS_EXIT => {
                    view.child_exited(i64::try_from(token - PROCESS_EXIT)?);
                    follow_due = true;
                }
                token if token >= FIRST_FILE => follow_due = true,
                _ => {}
            }
        }
        Ok(Some(follow_due))
    }

    fn register(&mut self, interest: Interest, view: &mut View) -> Result<bool> {
        let mut again = false;
        self.files.retain(|path, token| {
            let keep = interest.files.contains(path);
            if !keep {
                self.queue.forget_file(*token);
                self.via_dir.remove(token);
            }
            keep
        });
        for path in interest.files {
            if self.files.contains_key(&path) {
                continue;
            }
            let token = self.next_file;
            let via_dir = if self.queue.file(&path, token)? {
                false
            } else if let Some(dir) = path.parent()
                && self.queue.file(dir, token)?
            {
                true
            } else {
                continue;
            };
            self.next_file += 1;
            if via_dir {
                self.via_dir.insert(token);
            }
            self.files.insert(path, token);
            // A change between the pass's read and this watch would otherwise go unseen.
            again = true;
        }
        for pid in self.pids.difference(&interest.pids) {
            self.queue.forget_exit(*pid);
        }
        for pid in &interest.pids {
            if !self.pids.contains(pid)
                && !self.queue.exit(*pid, PROCESS_EXIT + u64::try_from(*pid)?)?
            {
                view.child_exited(*pid);
                again = true;
            }
        }
        self.pids = interest.pids;
        Ok(again)
    }
}

fn pipe_of(rex: &mut Rex) -> &mut Pipe {
    match rex {
        Rex::Pipe(pipe) => pipe,
        Rex::Cli(_) => unreachable!("the daemon observes through its adapter"),
    }
}
