use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{Command, control};

/// Keep ownership stable from the caller check through snapshots and result reads, including
/// the intervals where a wait has no database transaction. A process exit drops its locks.
pub(super) fn acquire(command: &Command, dir: &Path) -> Result<Vec<File>> {
    let ids = match command {
        Command::Start { .. } | Command::Add { .. } | Command::List => return Ok(Vec::new()),
        Command::Wait { ids, .. } => ids.as_slice(),
        Command::Handoff { task, .. }
        | Command::Show { task, .. }
        | Command::Next(task)
        | Command::Send { task, .. }
        | Command::Ack { task, .. }
        | Command::Abandon { task, .. }
        | Command::Answer(control::Answer { task, .. })
        | Command::Cancel(control::Cancel { task, .. })
        | Command::Release(task) => std::slice::from_ref(&task.id),
    };
    let exclusive = matches!(command, Command::Handoff { .. });
    let locks = directory(dir)?;
    ids.iter().map(|id| lock(&locks, id, exclusive)).collect()
}

pub(super) fn reserve(dir: &Path) -> Result<(String, File)> {
    let id = crate::store::new_id();
    let file = lock(&directory(dir)?, &id, false)?;
    Ok((id, file))
}

fn directory(dir: &Path) -> Result<std::path::PathBuf> {
    let locks = dir.join("task-locks");
    crate::store::create_private_dir(&locks)?;
    Ok(locks)
}

fn lock(locks: &Path, id: &str, exclusive: bool) -> Result<File> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid task ID"
    );
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(locks.join(id))?;
    if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .with_context(|| format!("task {id} is busy during handoff"))?;
    Ok(file)
}
