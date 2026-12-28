use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};

use super::command::Isolation;
use super::run::Git;
use super::{CONTENT_LIMIT, PATH_LIMIT, text};

pub(super) fn copy(index: &Path, copy: &Path) -> Result<()> {
    let mut source = match File::open(index) {
        Ok(source) => source,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("failed to read `{}`", index.display())),
    };
    let modified = source.metadata()?.modified()?;
    let mut target = File::create(copy)?;
    std::io::copy(&mut source, &mut target)?;
    // Git compares the index's modification time with each entry's to tell an entry written in
    // the same instant as its file.
    target.set_modified(modified)?;
    Ok(())
}

struct Entry<'a> {
    tag: &'a [u8],
    mode: &'a [u8],
    object: &'a str,
    stage: &'a [u8],
    path: &'a [u8],
}

fn entry(record: &[u8]) -> Result<Entry<'_>> {
    let tab = record.iter().position(|&b| b == b'\t');
    let parsed = tab.and_then(|tab| {
        let (head, path) = (&record[..tab], &record[tab + 1..]);
        let mut fields = head.split(|&b| b == b' ');
        Some(Entry {
            tag: fields.next()?,
            mode: fields.next()?,
            object: std::str::from_utf8(fields.next()?).ok()?,
            stage: fields.next()?,
            path,
        })
    });
    parsed.with_context(|| {
        format!(
            "`git ls-files` printed {:?}",
            String::from_utf8_lossy(record)
        )
    })
}

/// What the index names that Git reads from the repository, to list the files or to stage them.
#[derive(Default)]
pub(super) struct Required {
    /// The directories a sparse index leaves out, which Git expands it from.
    pub trees: Vec<String>,
    /// Git reads these blobs from the index when the working tree lacks the file, and without one
    /// goes on without its rules.
    pub rules: Vec<String>,
}

pub(super) fn required(git: &mut Git, worktree: &Path, isolation: &Isolation) -> Result<Required> {
    // Git expands a sparse index as it reads it, from trees not copied yet, and fails. These
    // leave it sparse, and come second: under them Git collapses the full index of a sparse
    // checkout, writing every tree.
    let stored = [
        "index.sparse=true",
        "core.sparseCheckout=true",
        "core.sparseCheckoutCone=true",
    ];
    match entries(git, worktree, isolation, &[])? {
        Ok(required) => Ok(required),
        Err(_) => entries(git, worktree, isolation, &stored)?,
    }
}

/// The inner error is Git's own.
fn entries(
    git: &mut Git,
    worktree: &Path,
    isolation: &Isolation,
    settings: &[&str],
) -> Result<Result<Required>> {
    let mut required = Required::default();
    // Otherwise Git looks in the working tree for each file left out, and expands a sparse index
    // one of whose directories is there.
    let present = ["sparse.expectFilesOutsideOfPatterns=true"];
    let config: Vec<OsString> = settings.iter().chain(&present).map(Into::into).collect();
    let command = Git::git(worktree, &config, Some(isolation));
    let args = ["ls-files", "-z", "-s", "-v", "--sparse"];
    let ran = git.stream(command, &args, &mut |record| {
        let entry = entry(record)?;
        let name = entry.path.rsplit(|&b| b == b'/').next().unwrap_or_default();
        let left_out = matches!(entry.tag, b"S" | b"s");
        if entry.mode == b"040000" {
            required.trees.push(entry.object.to_owned());
        } else if name == b".gitattributes"
            || entry.path == b".gitmodules"
            || (left_out && name == b".gitignore")
        {
            let file = worktree.join(OsStr::from_bytes(entry.path));
            // Whether or not the working tree has the file, which can go before Git reads it. Not
            // where a sparse checkout left the whole directory out: Git reads no rules there until
            // it finds a file, and a partial clone may not hold their blobs.
            if !left_out || file.parent().is_some_and(Path::is_dir) {
                required.rules.push(entry.object.to_owned());
            }
        }
        Ok(())
    })?;
    Ok(ran.check().map(|()| required))
}

#[derive(Default)]
pub(super) struct Listing {
    /// Not those marked assume-unchanged or skip-worktree: `git add -A` leaves such a gitlink as
    /// it is, and rewriting the entry would drop the mark.
    pub gitlinks: BTreeMap<Vec<u8>, String>,
    /// The changed and untracked files `git add` reads, and their sizes together.
    pub files: Vec<Vec<u8>>,
    pub bytes: u64,
    /// Git reads a changed file's staged blob to tell whether a file it converts from CRLF had CRLF
    /// already, and without the blob converts what it would keep.
    pub blobs: Vec<String>,
    /// Whether `git add -A` has anything to stage: a file changed, gone, or untracked, or an
    /// unmerged entry. Set too where only `git add` can tell.
    pub changed: bool,
}

impl Listing {
    fn entry(&mut self, entry: &Entry<'_>) {
        if entry.stage != b"0" {
            self.changed = true;
            // Git reads the second stage of an unmerged file, changed or not.
            if entry.mode != b"160000" {
                self.blobs.push(entry.object.to_owned());
            }
        } else if (entry.tag, entry.mode) == (b"H", b"160000") {
            self.gitlinks
                .insert(entry.path.to_vec(), entry.object.to_owned());
        }
    }
}

/// Every entry of the index, and what `git add -A` would stage: the untracked files as `?`, and
/// again as `C` each entry whose file is changed or gone. The inner error is Git's own.
pub(super) fn listing(
    git: &mut Git,
    worktree: &Path,
    isolation: &Isolation,
    config: &[OsString],
) -> Result<Result<Listing>> {
    let mut found = Listing::default();
    let (mut listed, mut last) = (0, Vec::new());
    let command = Git::git(worktree, config, Some(isolation));
    let args = [
        "ls-files",
        "-z",
        "-v",
        "-s",
        "--others",
        "--modified",
        "--exclude-standard",
    ];
    let ran = git.stream(command, &args, &mut |record| {
        let (path, staged) = match record.strip_prefix(b"? ") {
            Some(path) => (path, None),
            None => {
                let entry = entry(record)?;
                if !matches!(entry.tag, b"C" | b"c") {
                    found.entry(&entry);
                    return Ok(());
                }
                (entry.path, Some(entry))
            }
        };
        // An unmerged file is listed once for each of its stages.
        if path == last {
            return Ok(());
        }
        last = path.to_vec();
        found.changed = true;
        listed += 1;
        if listed > PATH_LIMIT {
            bail!(
                "more than {PATH_LIMIT} files are changed or untracked, the most a snapshot takes"
            );
        }
        // `--modified` lists a deleted file too, which `git add` does not read.
        if let Ok(meta) = std::fs::symlink_metadata(worktree.join(OsStr::from_bytes(path)))
            && meta.is_file()
        {
            found.bytes += meta.len();
            found.files.push(path.to_vec());
            if let Some(entry) = staged
                && entry.stage == b"0"
                && entry.mode != b"160000"
            {
                found.blobs.push(entry.object.to_owned());
            }
        }
        if found.bytes > CONTENT_LIMIT {
            bail!(
                "the changed and untracked files total more than the {} MiB a snapshot copies",
                CONTENT_LIMIT >> 20
            );
        }
        Ok(())
    })?;
    Ok(ran.check().map(|()| found))
}

/// Git reads `HEAD:.gitmodules` once neither the working tree nor the index has a `.gitmodules`,
/// as after `git add -A` staged its deletion, and only for a submodule.
pub(super) fn head_gitmodules(git: &mut Git, worktree: &Path) -> Result<Vec<String>> {
    let names = ["HEAD", "HEAD^{tree}", "HEAD:.gitmodules"];
    let command = Git::git(worktree, &[], None);
    let args = ["cat-file", "--batch-check=%(objectname)"];
    let found = git
        .run(command, &args, Stdio::from(list(names)?), false)?
        .output()?;
    // A name that resolves to no object is printed back with ` missing`.
    let objects: Vec<String> = text(&found)?.lines().map(str::to_owned).collect();
    if objects.iter().any(|object| object.contains(' ')) {
        return Ok(Vec::new());
    }
    Ok(objects)
}

/// Copies `objects` from the repository to the seed, and each of `trees` with every tree under it.
pub(super) fn copy_objects(
    git: &mut Git,
    worktree: &Path,
    trees: &[String],
    objects: &[String],
    seed: &Path,
    limit: u64,
) -> Result<()> {
    if trees.is_empty() && objects.is_empty() {
        return Ok(());
    }
    // With a name instead of `--stdout`, `pack-objects` would build the pack in the repository.
    // The copy is read once, so no time goes to making it smaller.
    let mut pack_args = vec!["pack-objects", "-q", "--stdout", "--window=0"];
    if !trees.is_empty() {
        pack_args.extend(["--revs", "--filter=blob:none"]);
    }
    let pack = Git::git(worktree, &[], None);
    let mut unpack = Git::git(worktree, &[], None);
    unpack.env("GIT_OBJECT_DIRECTORY", seed);
    // `index-pack` takes 0 for no limit.
    let limit = format!("--max-input-size={}", limit.max(1));
    // The filter leaves out a blob Git reaches through a tree, so those named come first.
    let named = objects.iter().chain(trees).map(String::as_str);
    git.pipe(
        (pack, &pack_args),
        Stdio::from(list(named)?),
        (unpack, &["index-pack", "--stdin", &limit]),
    )
    .with_context(|| {
        format!(
            "failed to copy the objects of the repository Git reads for the snapshot, which may \
             total more than {} MiB",
            CONTENT_LIMIT >> 20
        )
    })
}

pub(super) fn list<'a>(objects: impl IntoIterator<Item = &'a str>) -> Result<File> {
    let mut list = tempfile::tempfile()?;
    for object in objects {
        writeln!(list, "{object}")?;
    }
    std::io::Seek::rewind(&mut list)?;
    Ok(list)
}

fn mask(object: &str) -> String {
    format!("{}1", "0".repeat(object.len().saturating_sub(1)))
}

fn set(
    git: &mut Git,
    worktree: &Path,
    isolation: &Isolation,
    gitlinks: &BTreeMap<Vec<u8>, String>,
    masked: bool,
) -> Result<()> {
    if gitlinks.is_empty() {
        return Ok(());
    }
    let mut info = tempfile::tempfile()?;
    for (path, object) in gitlinks {
        let object = if masked { mask(object) } else { object.clone() };
        write!(info, "160000 {object}\t")?;
        info.write_all(path)?;
        info.write_all(b"\0")?;
    }
    std::io::Seek::rewind(&mut info)?;
    let command = Git::git(worktree, &[], Some(isolation));
    let args = ["update-index", "-z", "--index-info"];
    let modified = std::fs::metadata(&isolation.index)?.modified()?;
    git.run(command, &args, Stdio::from(info), false)?.check()?;
    // A newer index could let `git add` skip a file Git just compared without its filter.
    Ok(File::open(&isolation.index)?.set_modified(modified)?)
}

/// `git add -A` runs `git status`, with the submodule's own index, objects, and filters, in a
/// populated submodule whose commit the gitlink names, and records any other by its checked-out
/// commit.
pub(super) fn mask_gitlinks(
    git: &mut Git,
    worktree: &Path,
    isolation: &Isolation,
    gitlinks: &BTreeMap<Vec<u8>, String>,
) -> Result<()> {
    set(git, worktree, isolation, gitlinks, true)
}

/// `git add -A` leaves the mask on a submodule it could not read, such as an empty directory.
pub(super) fn unmask_gitlinks(
    git: &mut Git,
    worktree: &Path,
    isolation: &Isolation,
    gitlinks: &BTreeMap<Vec<u8>, String>,
) -> Result<()> {
    if gitlinks.is_empty() {
        return Ok(());
    }
    let mut left = BTreeMap::new();
    let command = Git::git(worktree, &[], Some(isolation));
    git.stream(command, &["ls-files", "-z", "-s", "-v"], &mut |record| {
        let entry = entry(record)?;
        if entry.mode == b"160000"
            && let Some(object) = gitlinks.get(entry.path)
            && entry.object == mask(object)
        {
            left.insert(entry.path.to_vec(), object.clone());
        }
        Ok(())
    })?
    .check()?;
    set(git, worktree, isolation, &left, false)
}
