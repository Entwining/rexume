use super::{PANE_WAIT, Restorer, located, millis, pane};
use crate::rex::Rex;
use crate::store::{Store, now_ms};
use crate::task;
use anyhow::Result;
use pane::Pane;
use rusqlite::params;

pub(super) struct Retired {
    task: String,
    pub(super) block: String,
    pub(super) until: i64,
}

pub(super) fn held(store: &Store) -> Result<Vec<Retired>> {
    let until = now_ms() + millis(PANE_WAIT);
    Ok(task::held(store.conn())?
        .into_iter()
        .map(|(task, block)| Retired { task, block, until })
        .collect())
}

impl Restorer {
    pub(super) fn close_retired(
        &mut self,
        rex: &mut Rex,
        store: &mut Store,
        instance: &str,
    ) -> Vec<i64> {
        let mut due = Vec::new();
        for retired in std::mem::take(&mut self.retired) {
            match self.try_close(rex, store, instance, &retired) {
                Ok(false) => {
                    due.push(retired.until);
                    self.retired.push(retired);
                }
                Ok(true) => {}
                Err(e) if now_ms() < retired.until => {
                    log::error!("task {}: closing its worker's pane: {e:#}", retired.task);
                    due.push(retired.until);
                    self.retired.push(retired);
                }
                // Past the wait a retry would come at once and fail the same way, and nothing later
                // would wake one.
                Err(e) => {
                    let reason = format!("the pane could not be checked: {e:#}");
                    match keep(store, &retired.task, &reason) {
                        Ok(()) => log::warn!("task {}: worker pane kept: {reason}", retired.task),
                        Err(e) => {
                            log::error!("task {}: keeping its worker's pane: {e:#}", retired.task)
                        }
                    }
                }
            }
        }
        due
    }

    fn try_close(
        &mut self,
        rex: &mut Rex,
        store: &mut Store,
        instance: &str,
        retired: &Retired,
    ) -> Result<bool> {
        let eligible: bool = store.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM task WHERE id = ?1 AND pane_state = 'closing'
               AND NOT EXISTS (SELECT 1 FROM block WHERE lineage = worker_lineage
                               AND missing_since IS NOT NULL))",
            params![retired.task],
            |r| r.get(0),
        )?;
        if !eligible {
            keep(store, &retired.task, "the pane may return through Undo")?;
            return Ok(true);
        }
        let now = now_ms();
        if self.unchanged(store, &retired.block, retired.until, now)? {
            return Ok(false);
        }
        // A conversation that reported from the pane on this instance, as one Rex resumed there
        // does, used the pane, which a shell at its prompt after the conversation exits hides.
        let reported: bool = store.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM occupant WHERE block_lineage = ?1 AND instance_id = ?2)",
            params![retired.block, instance],
            |row| row.get(0),
        )?;
        let located = located(rex, store, instance, &retired.block)?;
        let pane = match &located {
            Some((session, live)) => pane::read(rex, session, live)?,
            None => Pane::Gone,
        };
        let kept = match (pane, located) {
            (Pane::Shell { .. }, Some(_)) if reported => {
                Some("a conversation was opened in the pane".into())
            }
            (Pane::Shell { typed_after: false }, Some((session, live))) => {
                task::close_unfocused(rex, store.conn(), &retired.block, &session, &live)?
            }
            (Pane::Shell { typed_after: true }, _) => {
                Some("text is typed after the cursor in the pane".into())
            }
            (Pane::Starting, Some(location)) => {
                if now < retired.until {
                    self.starting.insert(retired.block.clone(), location);
                }
                Some(pane::STARTING.into())
            }
            (Pane::Busy(reason), _) => Some(reason),
            _ => Some("the pane is missing and may return through Undo".into()),
        };
        if kept.is_some() && now < retired.until {
            return Ok(false);
        }
        match &kept {
            Some(reason) => keep(store, &retired.task, reason)?,
            None => {
                let tx = store.write()?;
                task::block_gone(&tx, &retired.block)?;
                tx.commit()?;
            }
        }
        match kept {
            Some(reason) => log::info!("task {}: worker pane kept: {reason}", retired.task),
            None => log::info!("task {}: worker pane closed", retired.task),
        }
        Ok(true)
    }
}

fn keep(store: &mut Store, task: &str, reason: &str) -> Result<()> {
    let tx = store.write()?;
    task::keep(&tx, task, reason)?;
    tx.commit()?;
    Ok(())
}
