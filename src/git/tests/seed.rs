use anyhow::Result;

use super::{git, holds, keeps, repository, staged, untouched_losing, write};
use crate::git::CONTENT_LIMIT;

#[test]
fn a_file_staged_with_crlf_keeps_it() -> Result<()> {
    for autocrlf in ["input", "true"] {
        let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let repo = repository(root.path())?;
        write(&repo.join("crlf.txt"), "one\r\ntwo\r\n")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-qm", "crlf"])?;
        git(&repo, &["config", "core.autocrlf", autocrlf])?;
        write(&repo.join("crlf.txt"), "one\r\nthree\r\n")?;
        let taken = holds(root.path(), &repo, state.path())?;
        assert!(taken.is_ok(), "{autocrlf}: {taken:?}");
    }
    Ok(())
}

#[test]
fn rules_left_out_of_a_sparse_checkout_apply() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    let sub = repository(&root.path().join("sub"))?;
    git(
        &repo,
        &["submodule", "add", "-q", &sub.to_string_lossy(), "sm"],
    )?;
    git(
        &repo,
        &["config", "-f", ".gitmodules", "submodule.sm.ignore", "all"],
    )?;
    write(&repo.join(".gitattributes"), "*.dat text\n")?;
    write(&repo.join("x.dat"), "one\n")?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-qm", "rules"])?;
    let set = ["sparse-checkout", "set", "--no-cone", "/*"];
    git(
        &repo,
        &[
            &set[..],
            &["!/.gitattributes", "!/.gitignore", "!/.gitmodules"],
        ]
        .concat(),
    )?;
    for rules in [".gitattributes", ".gitignore", ".gitmodules"] {
        assert!(!repo.join(rules).exists(), "{rules}");
    }
    write(&repo.join("x.dat"), "one\r\ntwo\r\n")?;
    // Over the limit, which counts only the files the rules leave.
    std::fs::File::create(repo.join("skip.log"))?.set_len(CONTENT_LIMIT + 1)?;
    write(&repo.join("sm/a.txt"), "later\n")?;
    git(&repo.join("sm"), &["commit", "-qam", "later"])?;
    let tree = holds(root.path(), &repo, state.path())?.expect("a tree");
    let listed = git(&repo, &["ls-tree", "--name-only", &tree])?;
    assert!(!listed.contains("skip.log"), "{listed}");
    Ok(())
}

#[test]
fn rules_of_a_file_gone_from_the_working_tree_apply() -> Result<()> {
    for (rules, mark) in [
        ("sub/.gitattributes", None),
        ("sub/.gitattributes", Some("--assume-unchanged")),
        (".gitignore", Some("--skip-worktree")),
    ] {
        // Git reads the rules to list the files and again to stage them.
        for listed in [false, true] {
            let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
            let repo = repository(root.path())?;
            write(&repo.join("sub/.gitattributes"), "*.dat text\n")?;
            // Sorted before its rules, so Git stages it before it stages their deletion.
            write(&repo.join("sub/-x.dat"), "one\n")?;
            git(&repo, &["add", "-A"])?;
            git(&repo, &["commit", "-qm", "rules"])?;
            if let Some(mark) = mark {
                git(&repo, &["update-index", mark, rules])?;
            }
            write(&repo.join("sub/-x.dat"), "one\r\ntwo\r\n")?;
            write(&repo.join("skip.log"), "ignored\n")?;
            if !listed {
                std::fs::remove_file(repo.join(rules))?;
            }
            let gone = listed.then_some(rules);
            let (top, taken) = untouched_losing(root.path(), &repo, state.path(), gone)?;
            let taken = staged(&top, taken)?;
            assert!(taken.is_ok(), "{rules} {mark:?} {listed}: {taken:?}");
        }
    }
    Ok(())
}

#[test]
fn rules_a_partial_clone_never_fetched_are_not_copied() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let origin = repository(root.path())?;
    write(&origin.join("out/.gitattributes"), "*.dat text\n")?;
    write(&origin.join("out/.gitignore"), "*.tmp\n")?;
    git(&origin, &["add", "-A"])?;
    git(&origin, &["commit", "-qm", "rules"])?;
    git(&origin, &["config", "uploadpack.allowFilter", "true"])?;
    // Its sparse checkout leaves `out` out, so the clone holds no blob of a file there.
    let url = format!("file://{}", origin.display());
    let partial = ["clone", "-q", "--filter=blob:none", "--sparse"];
    git(
        root.path(),
        &[&partial[..], &[url.as_str(), "clone"]].concat(),
    )?;
    let clone = root.path().join("clone");
    write(&clone.join("a.txt"), "changed\n")?;
    let taken = holds(root.path(), &clone, state.path())?;
    assert!(taken.is_ok(), "{taken:?}");
    Ok(())
}

#[test]
fn a_sparse_index_gets_the_tree_git_stages() -> Result<()> {
    for scenario in [
        "an ignored file left out",
        "a left-out file changed",
        "settings that no longer allow it",
        "the setting turned off",
        "the setting turned on for a full index",
        "every directory in the cone",
        "a left-out directory staged as an earlier commit had it",
    ] {
        let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let repo = repository(root.path())?;
        write(&repo.join("out/c.txt"), "c\n")?;
        write(&repo.join("out/deep/d.txt"), "d\n")?;
        write(&repo.join("other/e.txt"), "e\n")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-qm", "out"])?;
        git(
            &repo,
            &["sparse-checkout", "set", "--cone", "--sparse-index", "dir"],
        )?;
        // Packed, so that Git refreshing its pack would show.
        git(&repo, &["gc", "-q"])?;
        assert!(!repo.join("out").exists());
        match scenario {
            "an ignored file left out" => write(&repo.join("out/x.log"), "ignored\n")?,
            "a left-out file changed" => write(&repo.join("out/c.txt"), "changed\n")?,
            // The index then names a tree for `out` that `HEAD` does not have, and Git says it
            // could not read that tree only after more warnings than a note quotes.
            "a left-out directory staged as an earlier commit had it" => {
                git(&repo, &["reset", "-q", "--soft", "HEAD~1"])?;
                let unknown = ["unknown"; 100].join(",");
                git(&repo, &["config", "core.fsync", &unknown])?;
            }
            // The index stays sparse until Git next writes it.
            "the setting turned off" => drop(git(
                &repo,
                &["config", "--worktree", "index.sparse", "false"],
            )?),
            // The index stays full until Git next writes it, and Git reading it collapses it.
            "the setting turned on for a full index" => {
                git(&repo, &["sparse-checkout", "reapply", "--no-sparse-index"])?;
                git(&repo, &["config", "--worktree", "index.sparse", "true"])?;
            }
            // Sparse in form alone, which Git reading it as a full index expands.
            "every directory in the cone" => {
                drop(git(&repo, &["sparse-checkout", "add", "out", "other"])?);
            }
            _ => drop(git(
                &repo,
                &["config", "--worktree", "core.sparseCheckoutCone", "false"],
            )?),
        }
        let taken = holds(root.path(), &repo, state.path())?;
        assert!(taken.is_ok(), "{scenario}: {taken:?}");
        let untouched = git(&repo, &["rev-parse", "HEAD:dir"])?;
        let again = keeps(&repo, state.path(), &untouched)?;
        assert!(!again, "{scenario}: an unchanged directory's tree written");
    }
    Ok(())
}

#[test]
fn staged_versions_over_the_limit_are_not_copied() -> Result<()> {
    let (root, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let repo = repository(root.path())?;
    // Git packs the zeros at their full size, and spends none of the capture's budget compressing.
    git(&repo, &["config", "core.compression", "0"])?;
    std::fs::File::create(repo.join("big.bin"))?.set_len(CONTENT_LIMIT + (1 << 20))?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-qm", "big"])?;
    write(&repo.join("big.bin"), "small\n")?;
    let note = holds(root.path(), &repo, state.path())?.expect_err("no tree");
    assert!(note.contains("may total more than 64 MiB"), "{note}");
    Ok(())
}
