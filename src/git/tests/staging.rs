use std::os::unix::fs::MetadataExt as _;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::{
    TEST_BUDGET, fake_lfs, git, holds, keeps, left, lfs_repository, objects, random, repository,
    write,
};
use crate::git::{Capture, object_directory, worktree};

#[test]
fn a_file_changed_as_the_index_was_written_is_found() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    git(&repo, &["config", "core.trustctime", "false"])?;
    let at = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::open(repo.join("a.txt"))?.set_modified(at)?;
    git(&repo, &["update-index", "--refresh"])?;
    std::fs::File::open(repo.join(".git/index"))?.set_modified(at)?;
    std::fs::write(repo.join("a.txt"), "six\n")?;
    std::fs::File::open(repo.join("a.txt"))?.set_modified(at)?;
    let top = worktree(&repo)?;
    let tree = super::capture(&top, state.path())?;
    git(&top, &["add", "-A"])?;
    assert_eq!(tree, git(&top, &["write-tree"])?);
    Ok(())
}

#[test]
fn a_capture_writes_only_its_lock_file_before_it_stages() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    random(&repo.join("big.bin"), 1 << 20)?;
    git(&repo, &["add", "big.bin"])?;
    git(&repo, &["commit", "-qm", "big"])?;
    write(&repo.join("big.bin"), "x\n")?;
    let capture = Capture::list(&worktree(&repo)?, state.path(), TEST_BUDGET)?;
    assert_eq!(capture.estimate(), 2);
    let lock = std::ffi::OsString::from(format!("{}.lock", capture.id()));
    assert_eq!(left(state.path())?, [lock]);
    assert_eq!(objects(state.path())?, Vec::<std::path::PathBuf>::new());
    Ok(())
}

#[test]
fn a_capture_keeps_its_objects_only_whole_and_once() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    write(&repo.join("new.txt"), "untracked\n")?;
    let top = worktree(&repo)?;
    holds(root.path(), &repo, state.path())?.expect("a tree");
    let mut again = Capture::list(&top, state.path(), TEST_BUDGET)?;
    assert_eq!(again.stage()?.1, 0, "the second capture wrote objects");
    drop(again);
    // A nested repository without a commit fails `git add` after it stored the files before it.
    write(&repo.join("a-new.txt"), "untracked\n")?;
    std::fs::create_dir(repo.join("nested"))?;
    git(&repo.join("nested"), &["init", "-q"])?;
    let note = holds(root.path(), &repo, state.path())?.expect_err("no tree");
    assert!(
        note.contains("does not have a commit checked out"),
        "{note}"
    );
    Ok(())
}

#[test]
fn a_capture_keeps_no_loose_object_and_a_later_one_reuses_the_packed() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    // Some versions of Git, such as 2.47, write a file this large to a pack when they add it.
    git(&repo, &["config", "core.bigFileThreshold", "1k"])?;
    write(&repo.join("large.txt"), &"large\n".repeat(1000))?;
    // Two small blobs and the root tree reach the packing threshold even if Git packed large.txt.
    write(&repo.join("small.txt"), "small\n")?;
    write(&repo.join("new.txt"), "untracked\n")?;
    let top = worktree(&repo)?;
    let mut before = Capture::list(&top, state.path(), TEST_BUDGET)?;
    let (first, bytes) = before.stage()?;
    before.keep()?;
    assert_eq!(bytes, kept(state.path())?);
    // Git found the tree of a directory nothing changed in, and wrote only the changed ones.
    let untouched = git(&repo, &["rev-parse", "HEAD:dir"])?;
    assert!(keeps(&repo, state.path(), &first)?);
    assert!(!keeps(&repo, state.path(), &untouched)?);
    write(&repo.join("new.txt"), "changed\n")?;
    write(&repo.join("dir/c.txt"), "another\n")?;
    let mut after = Capture::list(&top, state.path(), TEST_BUDGET)?;
    let (second, more) = after.stage()?;
    after.keep()?;
    assert_eq!(bytes + more, kept(state.path())?);
    let diff = std::process::Command::new("git")
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            object_directory(state.path()),
        )
        .arg("-C")
        .arg(&repo)
        .args(["diff-tree", "-r", "-p", &first, &second])
        .output()?;
    let diff = String::from_utf8(diff.stdout)?;
    assert!(diff.contains("-untracked\n+changed\n"), "{diff}");
    assert!(diff.contains("+another\n"), "{diff}");
    assert!(!diff.contains("large"), "{diff}");
    Ok(())
}

/// What the files take on disk, all of which are packs and their indexes.
fn kept(state: &std::path::Path) -> Result<u64> {
    let mut bytes = 0;
    for path in objects(state)?.iter().filter(|path| path.is_file()) {
        let dir = path.parent().and_then(|dir| dir.file_name());
        assert_eq!(dir, Some("pack".as_ref()), "{}", path.display());
        bytes += std::fs::metadata(path)?.blocks() * 512;
    }
    Ok(bytes)
}

#[test]
fn objects_that_cannot_be_packed_are_kept_loose() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    // Without a commit, so that Rexume copies nothing from it, which packs too.
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "-q"])?;
    for name in ["a", "b", "c"] {
        write(&repo.join(name), name)?;
    }
    git(&repo, &["config", "pack.window", "none"])?;
    let mut capture = Capture::list(&worktree(&repo)?, state.path(), TEST_BUDGET)?;
    capture.stage()?;
    capture.keep()?;
    let mut kept = objects(state.path())?;
    kept.retain(|path| path.is_file());
    assert_eq!(kept.len(), 4, "{kept:?}");
    Ok(())
}

#[test]
fn a_file_grown_after_the_listing_gets_no_snapshot() -> Result<()> {
    let (root, tools, state) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let grow = format!(
        "head -c {} /dev/zero >> grow.txt\nprintf '0013status=success\\n000000000000'\ncat >/dev/null",
        crate::git::CONTENT_LIMIT + (1 << 20)
    );
    let repo = lfs_repository(root.path(), &fake_lfs(tools.path(), &grow)?)?;
    // Git stores the zeros at their full size, and spends none of the capture's budget compressing.
    git(&repo, &["config", "core.compression", "0"])?;
    write(&repo.join("a.bin"), "changed\n")?;
    write(&repo.join("grow.txt"), "small\n")?;
    let before = objects(state.path())?;
    let note = super::capture(&worktree(&repo)?, state.path()).unwrap_err();
    assert!(
        format!("{note:#}").contains("the snapshot's objects take"),
        "{note:#}"
    );
    assert!(objects(state.path())? == before);
    Ok(())
}
