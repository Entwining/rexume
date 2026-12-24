use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, ensure};

pub(crate) fn directory(dir: &Path) -> Result<std::path::PathBuf> {
    let locks = dir.join("task-locks");
    crate::store::create_private_dir(&locks)?;
    Ok(locks)
}

pub(crate) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock(locks: &Path, id: &str, exclusive: bool) -> Result<Lock> {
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
    .with_context(|| format!("task {id} is busy with another command"))?;
    Ok(Lock(file))
}

#[test]
fn a_descriptor_inherited_during_a_command_does_not_hold_the_next_one_up() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let held = lock(dir.path(), "task", true)?;
    let _inherited = held.0.try_clone()?;
    drop(held);
    let _next = lock(dir.path(), "task", true)?;
    Ok(())
}
