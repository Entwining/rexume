use anyhow::{Result, ensure};
use rusqlite::{Transaction, params};

use super::{ACTIVE, Binding, Event, receiver};
use crate::store::{Store, ensure_lineage, now_ms};
use crate::task::register;

// Before the layout can register the task, it must have a binding it can
// follow even if the grant never reaches the launcher.
pub(super) fn reserve(tx: &Transaction, binding: &Binding) -> Result<()> {
    let plan = &binding.plan;
    plan.target.check(tx)?;
    let lineage = ensure_lineage(tx, &plan.target.instance, &binding.block)?;
    register::worker::refuse_taken(tx, &lineage, &binding.block)?;
    register::worker::refuse_shared_result(tx, plan.result_file.as_deref())?;
    tx.execute(
        "INSERT INTO remote_execution(operation,task_id,lineage,binding,file)
        VALUES(?1,?2,?3,?4,?5)",
        params![
            plan.operation,
            plan.task,
            lineage,
            serde_json::to_string(binding)?,
            plan.result_file.as_ref().map(|p| p.to_string_lossy())
        ],
    )?;
    Ok(())
}

pub(super) fn accept(tx: &Transaction, binding: &Binding) -> Result<()> {
    binding.plan.target.check(tx)?;
    receiver::check(tx, binding, &binding.plan.target)?;
    ensure!(
        append(tx, &binding.plan.operation, &Event::Accepted)?,
        "remote launch already settled"
    );
    Ok(())
}

pub(super) fn record(store: &mut Store, operation: &str, event: &Event) -> Result<()> {
    let tx = store.write()?;
    append(&tx, operation, event)?;
    Ok(tx.commit()?)
}

fn append(tx: &Transaction, operation: &str, event: &Event) -> Result<bool> {
    // A launcher and a daemon observing its exit can race. Only the first
    // receipt can accept or refuse the command, never both.
    let changed = tx.execute(
        &format!(
            "INSERT INTO remote_receipt(operation,sequence,event)
             SELECT ?1, COALESCE((SELECT MAX(sequence) FROM remote_receipt WHERE operation=?1),0)+1, ?2
             FROM remote_execution WHERE operation=?1 AND {ACTIVE}
               AND (NOT EXISTS (SELECT 1 FROM remote_receipt WHERE operation=?1))=?3"
        ),
        params![operation, serde_json::to_string(event)?, event.first()],
    )?;
    if changed == 1 && event.terminal() {
        tx.execute(
            "UPDATE remote_execution SET ended_at=?2 WHERE operation=?1",
            params![operation, now_ms()],
        )?;
    }
    Ok(changed == 1)
}
