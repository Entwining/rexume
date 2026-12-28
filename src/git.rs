mod command;
mod filter;
mod index;
mod pack;
mod run;
mod scratch;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use command::Isolation;
use filter::Filters;
use index::Listing;
use run::Git;
pub use run::{Blocked, Stopped};
use scratch::Scratch;
pub use scratch::{Left, captured, claim, left, object_directory};

pub const BUDGET: Duration = Duration::from_secs(5);
pub const CONTENT_LIMIT: u64 = 64 << 20;
pub const PATH_LIMIT: usize = 10_000;

pub fn revision(dir: &Path) -> Result<String> {
    let mut git = Git::new(BUDGET)?;
    let args = ["rev-parse", "--verify", "HEAD^{commit}"];
    let head = git
        .run(Git::git(dir, &[], None), &args, Stdio::null(), false)?
        .output()?;
    Ok(text(&head)?.trim_end_matches('\n').to_owned())
}

pub fn worktree(dir: &Path) -> Result<PathBuf> {
    let mut git = Git::new(BUDGET)?;
    let args = ["rev-parse", "--show-toplevel"];
    let top = git
        .run(Git::git(dir, &[], None), &args, Stdio::null(), false)?
        .output()?;
    Ok(PathBuf::from(text(&top)?.trim_end_matches('\n')))
}

pub struct Capture {
    git: Git,
    scratch: Scratch,
    repository: [PathBuf; 3],
    filters: Filters,
    listing: Listing,
    unchanged: Option<String>,
}

impl Capture {
    pub fn list(worktree: &Path, task_dir: &Path, budget: Duration) -> Result<Self> {
        let mut git = Git::new(budget)?;
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--git-path",
            "index",
            "--verify",
            "--quiet",
            "HEAD^{tree}",
        ];
        let mut ran = git.run(Git::git(worktree, &[], None), &args, Stdio::null(), false)?;
        // Exits 1 after the paths where `HEAD` names no commit yet.
        if ran.status.code() != Some(1) {
            ran.check()?;
        }
        let found = ran.printed()?;
        let found = text(&found)?;
        let mut lines = found.lines();
        let (Some(top), Some(git_dir), Some(common_dir), Some(index)) =
            (lines.next(), lines.next(), lines.next(), lines.next())
        else {
            bail!("`git rev-parse` printed {found:?}");
        };
        let head = lines.next();
        if Path::new(top) != worktree {
            bail!(
                "`{}` is no longer the top level of a working tree",
                worktree.display()
            );
        }
        refuse_split_index(Path::new(git_dir))?;
        let filters = Filters::configured(&mut git, worktree)?;
        let scratch = Scratch::create(task_dir)?;
        index::copy(Path::new(index), &scratch.index())?;
        let isolation = scratch.reading(filters.off(false));
        let copy = |git: &mut Git, trees: &[String], objects: &[String]| -> Result<()> {
            let left = CONTENT_LIMIT.saturating_sub(scratch.seeded()?);
            index::copy_objects(git, worktree, trees, objects, &scratch.seed(), left)
        };
        let required = index::required(&mut git, worktree, &isolation)?;
        let mut trees = required.trees;
        let sparse = !trees.is_empty();
        // Git writes again each tree of an unchanged directory that it cannot find, one file a
        // tree, so `HEAD`'s are copied before a tree is written: in one pack with the directories
        // a sparse index leaves out, most of which they hold, since such a capture always stages,
        // and otherwise once the capture is known to stage.
        let mut head_trees: Vec<String> = head.map(str::to_owned).into_iter().collect();
        if sparse {
            trees.append(&mut head_trees);
        }
        copy(&mut git, &trees, &required.rules)?;
        // Listed first with every filter required: Git stops at a file it would have to clean to
        // compare, so a listing it finishes names all `git add -A` would stage. One it does not is
        // taken again with such a file compared as it is, and `git add` decides.
        let mut listed = index::listing(&mut git, worktree, &isolation, &filters.off(true))?;
        let exact = listed.is_ok() || !filters.any();
        if !exact {
            listed = index::listing(&mut git, worktree, &isolation, &[])?;
        }
        let mut listing = listed?;
        listing.changed |= !exact;
        let mut unchanged = None;
        if let Some(head) = head
            && !listing.changed
            && !sparse
        {
            copy(&mut git, &[], &[head.to_owned()])?;
            if staged(&mut git, worktree, &isolation, head)? {
                unchanged = Some(head.to_owned());
            }
        }
        if unchanged.is_none() {
            // Whether or not the working tree has a `.gitmodules`, which can go before `git add`
            // reads it.
            if listing.changed && !listing.gitlinks.is_empty() {
                let head = index::head_gitmodules(&mut git, worktree)?;
                copy(&mut git, &[], &head)?;
            }
            copy(&mut git, &head_trees, &listing.blobs)?;
        }
        Ok(Self {
            git,
            scratch,
            repository: [top, git_dir, common_dir].map(PathBuf::from),
            filters,
            listing,
            unchanged,
        })
    }

    pub fn id(&self) -> &str {
        &self.scratch.id
    }

    /// `HEAD`'s tree where it is the snapshot: nothing is changed or untracked, and the index
    /// records that tree. The repository holds it, so such a capture is not staged and keeps
    /// nothing.
    pub fn unchanged(&self) -> Option<&str> {
        self.unchanged.as_deref()
    }

    /// What the capture writes can exceed it: the trees, Git's overhead on small or incompressible
    /// files, and a file that grew.
    pub fn estimate(&self) -> u64 {
        self.listing.bytes
    }

    pub fn stage(&mut self) -> Result<(String, u64)> {
        let isolation = &self.scratch.staging(self.filters.off(false))?;
        let Self {
            git,
            scratch,
            repository,
            filters,
            listing,
            ..
        } = self;
        let repository = repository.each_ref().map(PathBuf::as_path);
        let worktree = repository[0];
        if listing.changed {
            index::mask_gitlinks(git, worktree, isolation, &listing.gitlinks)?;
            let needed = filters.needed(git, worktree, isolation, &listing.files)?;
            let storage = if filters.runs_lfs(&needed)? {
                Some(scratch.lfs()?)
            } else {
                None
            };
            filters.add(git, isolation, &needed, storage, repository)?;
            index::unmask_gitlinks(git, worktree, isolation, &listing.gitlinks)?;
        }
        let command = Git::git(worktree, &[], Some(isolation));
        // The tree names the blobs and trees of the repository's index without holding them.
        let args = ["write-tree", "--missing-ok"];
        let tree = git.run(command, &args, Stdio::null(), false)?.output()?;
        let tree = text(&tree)?.trim_end().to_owned();
        let bytes = scratch.staged()?;
        if bytes > CONTENT_LIMIT {
            bail!(
                "the snapshot's objects take {} MiB, over the {} MiB a snapshot copies",
                bytes >> 20,
                CONTENT_LIMIT >> 20
            );
        }
        pack::pack(git, worktree, isolation)?;
        Ok((tree, scratch.taken()?))
    }

    pub fn keep(self) -> Result<()> {
        self.scratch.keep()
    }

    pub fn into_left(self) -> Result<Left> {
        self.scratch.into_left()
    }
}

/// Whether the index is known to record exactly `tree`, the only object copied for it: Git takes
/// a directory whose tree the index caches by that tree's name, and fails at one it would have to
/// read, which the capture then stages. Not compared in the repository's objects, where Git
/// writes the trees of an index it collapses or expands as it reads it.
fn staged(git: &mut Git, worktree: &Path, isolation: &Isolation, tree: &str) -> Result<bool> {
    let command = Git::git(worktree, &[], Some(isolation));
    // A submodule's `ignore` setting would hide a staged commit of it.
    let args = [
        "diff-index",
        "--cached",
        "--quiet",
        "--ignore-submodules=none",
        tree,
    ];
    Ok(git
        .run(command, &args, Stdio::null(), false)?
        .status
        .success())
}

/// Reading a split index refreshes its shared file in the repository, from whichever copy of the
/// index Git reads.
fn refuse_split_index(git_dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(git_dir)? {
        if entry?
            .file_name()
            .to_string_lossy()
            .starts_with("sharedindex.")
        {
            bail!("the repository has a split index");
        }
    }
    Ok(())
}

fn text(output: &[u8]) -> Result<&str> {
    std::str::from_utf8(output).context("`git` printed text that is not UTF-8")
}

#[cfg(test)]
pub(crate) mod tests;
