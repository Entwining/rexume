use std::path::Path;

use anyhow::Result;

use crate::task::locks::{Lock, directory, lock};

use super::{Command, control};

/// Keep ownership stable from the caller check through snapshots and result reads, including
/// the intervals where a wait has no database transaction. A process exit drops its locks.
pub(super) fn acquire(command: &Command, dir: &Path) -> Result<Vec<Lock>> {
    let ids = match command {
        Command::Scope(_)
        | Command::Start { .. }
        | Command::Add { .. }
        | Command::Lookup { .. }
        | Command::List { .. } => return Ok(Vec::new()),
        Command::Wait { ids, .. } => ids.as_slice(),
        Command::Release { ids } => {
            crate::task::distinct_ids(ids)?;
            ids.as_slice()
        }
        Command::Handoff { task, .. }
        | Command::Keep(task)
        | Command::Show { task, .. }
        | Command::Reconnect { task, .. }
        | Command::Next(task)
        | Command::Send { task, .. }
        | Command::Ack { task, .. }
        | Command::Abandon { task, .. }
        | Command::Answer(control::Answer { task, .. })
        | Command::Cancel(control::Cancel { task, .. }) => std::slice::from_ref(&task.id),
    };
    let exclusive = matches!(command, Command::Handoff { .. } | Command::Release { .. });
    let locks = directory(dir)?;
    ids.iter().map(|id| lock(&locks, id, exclusive)).collect()
}

pub(super) fn reserve(dir: &Path) -> Result<(String, Lock)> {
    let id = crate::store::new_id();
    let file = lock(&directory(dir)?, &id, false)?;
    Ok((id, file))
}
