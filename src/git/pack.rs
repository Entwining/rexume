use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};

use super::command::Isolation;
use super::index::list;
use super::run::{Git, Stopped};
use super::scratch::{delete, files, move_objects};
use crate::store::create_private_dir;

/// Puts the loose objects a capture staged in one pack: each takes at least a disk block, several
/// times the size of most. A failure, such as the capture's budget running out, leaves them loose,
/// so that no snapshot is lost to it.
pub(super) fn pack(git: &mut Git, worktree: &Path, staged: &Isolation) -> Result<()> {
    let (ids, loose) = loose(&staged.objects)?;
    // A pack takes two files itself.
    if ids.len() <= 2 {
        return Ok(());
    }
    // Apart from what is staged, so that what a failure leaves can be told from it.
    let packing = Isolation {
        index: staged.index.clone(),
        objects: staged.objects.join("packing"),
        alternates: staged.objects.clone().into_os_string(),
        unfiltered: staged.unfiltered.clone(),
    };
    create_private_dir(&packing.objects)?;
    match write(git, worktree, &packing, &ids) {
        Ok(()) => {
            move_objects(&packing.objects, &staged.objects)?;
            for file in loose {
                std::fs::remove_file(file)?;
            }
        }
        Err(e) if e.is::<Stopped>() => return Err(e),
        Err(e) => log::debug!("a snapshot's objects stay loose: {e:#}"),
    }
    delete(&packing.objects)
}

fn write(git: &mut Git, worktree: &Path, packing: &Isolation, ids: &[String]) -> Result<()> {
    let name = packing.objects.join("pack/pack");
    let name = name.to_str().context("the state directory is not UTF-8")?;
    // Git reads the pack without the reverse index, which takes a block of its own.
    let config = ["pack.writeReverseIndex=false".into()];
    let command = Git::git(worktree, &config, Some(packing));
    let ids = Stdio::from(list(ids.iter().map(String::as_str))?);
    git.run(command, &["pack-objects", "-q", name], ids, false)?
        .check()
}

/// Not every file is one: `git add` can write a large file to a pack itself.
fn loose(objects: &Path) -> Result<(Vec<String>, Vec<PathBuf>)> {
    let mut found = (Vec::new(), Vec::new());
    for file in files(objects)? {
        let path = file.strip_prefix(objects)?.to_str();
        if let Some((fanout, rest)) = path.and_then(|path| path.split_once('/'))
            && fanout.len() == 2
        {
            found.0.push(format!("{fanout}{rest}"));
            found.1.push(file);
        }
    }
    Ok(found)
}
