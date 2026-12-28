use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use super::{TEST_BUDGET, git, holds, objects, repository, script, write};
use crate::git::{Capture, worktree};

fn arrange(scenario: &str, root: &Path, repo: &Path) -> Result<PathBuf> {
    match scenario {
        "every kind of change" => {
            write(&repo.join("a.txt"), "changed\n")?;
            std::fs::remove_file(repo.join("dir/b.txt"))?;
            write(&repo.join("new.txt"), "untracked\n")?;
            write(&repo.join("skip.log"), "ignored\n")?;
            write(&repo.join("kept.log"), "forced\n")?;
            git(repo, &["add", "-f", "kept.log"])?;
            write(&repo.join("kept.log"), "forced, then changed\n")?;
            std::os::unix::fs::symlink("a.txt", repo.join("link"))?;
            std::fs::set_permissions(repo.join("a.txt"), std::fs::Permissions::from_mode(0o755))?;
        }
        // Git refreshes an object it is asked to write again; this content is packed already.
        "content the pack holds" => {
            git(repo, &["gc", "-q"])?;
            write(&repo.join("a.txt"), "one\n")?;
        }
        "an index hook" => {
            script(
                &repo.join("hooks"),
                "post-index-change",
                "touch .git/hook-ran",
            )?;
            git(repo, &["config", "core.hooksPath", "hooks"])?;
            write(&repo.join("a.txt"), "changed\n")?;
        }
        "a file system monitor hook" => {
            script(repo, "monitor", "touch .git/monitor-ran")?;
            git(repo, &["config", "core.fsmonitor", "./monitor"])?;
        }
        "split index configured" => {
            git(repo, &["config", "core.splitIndex", "true"])?;
            write(&repo.join("a.txt"), "changed\n")?;
        }
        "many files" => {
            git(repo, &["config", "feature.manyFiles", "true"])?;
            git(
                repo,
                &["update-index", "--index-version", "4", "--untracked-cache"],
            )?;
            write(&repo.join("new.txt"), "untracked\n")?;
        }
        // Git LFS stores what it cleans under the Git directory, unless told otherwise.
        "a file Git LFS stores" => {
            git(
                repo,
                &["config", "filter.lfs.process", "git-lfs filter-process"],
            )?;
            git(repo, &["config", "filter.lfs.required", "true"])?;
            write(&repo.join(".gitattributes"), "*.bin filter=lfs -text\n")?;
            write(&repo.join("big.bin"), "large\n")?;
            git(repo, &["add", "-A"]).context("this scenario runs Git LFS")?;
            git(repo, &["commit", "-qm", "lfs"])?;
            write(&repo.join("big.bin"), "large, changed\n")?;
            write(&repo.join("new.bin"), "large, new\n")?;
        }
        "a linked worktree" => {
            let linked = root.join("linked");
            git(repo, &["worktree", "add", "-q", &linked.to_string_lossy()])?;
            write(&linked.join("a.txt"), "changed in the linked tree\n")?;
            return Ok(linked);
        }
        "nothing but a staged file" => {
            write(&repo.join("a.txt"), "staged\n")?;
            git(repo, &["add", "a.txt"])?;
        }
        "nothing but a staged submodule that settings ignore" => {
            let sub = repository(&root.join("sub"))?;
            git(
                repo,
                &["submodule", "add", "-q", &sub.to_string_lossy(), "sm"],
            )?;
            git(repo, &["commit", "-qm", "submodule"])?;
            write(&repo.join("sm/a.txt"), "later\n")?;
            git(&repo.join("sm"), &["commit", "-qam", "later"])?;
            git(repo, &["add", "sm"])?;
            git(repo, &["config", "submodule.sm.ignore", "all"])?;
        }
        // Each stage of the renamed file holds what the working tree does, so nothing is listed.
        "nothing but a file renamed here that a merged branch deleted" => {
            git(repo, &["branch", "other"])?;
            git(repo, &["mv", "a.txt", "renamed.txt"])?;
            git(repo, &["commit", "-qm", "rename"])?;
            git(repo, &["checkout", "-q", "other"])?;
            git(repo, &["rm", "-q", "a.txt"])?;
            git(repo, &["commit", "-qm", "delete"])?;
            git(repo, &["checkout", "-q", "main"])?;
            git(repo, &["merge", "-q", "other"]).expect_err("a conflict");
        }
        _ => unreachable!("{scenario}"),
    }
    Ok(repo.to_path_buf())
}

#[test]
fn a_snapshot_is_what_git_add_stages_and_leaves_the_repository_as_it_was() -> Result<()> {
    for scenario in [
        "every kind of change",
        "content the pack holds",
        "an index hook",
        "a file system monitor hook",
        "split index configured",
        "many files",
        "a file Git LFS stores",
        "a linked worktree",
        "nothing but a staged file",
        "nothing but a staged submodule that settings ignore",
        "nothing but a file renamed here that a merged branch deleted",
    ] {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let repo = repository(root.path())?;
        let dir = arrange(scenario, root.path(), &repo)?;
        holds(root.path(), &dir, state.path())?.map_err(|note| anyhow!("{scenario}: {note}"))?;
    }
    Ok(())
}

#[test]
fn an_unchanged_working_tree_is_the_tree_of_head_and_keeps_nothing() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    // `holds` changes every file's modification time, so Git compares each one's content.
    let tree = holds(root.path(), &repo, state.path())?.map_err(|note| anyhow!(note))?;
    assert_eq!(tree, git(&repo, &["rev-parse", "HEAD^{tree}"])?);
    assert_eq!(objects(state.path())?, Vec::<PathBuf>::new());
    // Told from the index, without staging it.
    let capture = Capture::list(&worktree(&repo)?, state.path(), TEST_BUDGET)?;
    assert_eq!(capture.unchanged(), Some(tree.as_str()));
    Ok(())
}
