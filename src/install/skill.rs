use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::dirs::Dir;
use super::file::physical;
use super::{Agent, Dirs, Outcome, remove_file_and_dir, write};
use crate::skill::STUB;

const WRITTEN_BY: &str = "<!-- Written by `rexume install`";

struct Target {
    key: &'static str,
    /// Where the skills are, or why install leaves them alone.
    skills: fn(&Dirs) -> Result<PathBuf, String>,
    /// The runtimes that read these skills; the stub is written only when one is set up.
    runtimes: fn(&Dirs) -> Vec<(Agent, &Dir)>,
}

const TARGETS: [Target; 2] = [
    Target {
        key: "agents_skill",
        skills: |dirs| Ok(dirs.home.join(".agents/skills")),
        runtimes: |dirs| {
            vec![
                (Agent::Codex, &dirs.codex),
                (Agent::Pi, &dirs.pi),
                (Agent::Opencode, &dirs.opencode),
            ]
        },
    },
    Target {
        key: "claude_skill",
        skills: |dirs| dirs.claude.known().map(|claude| claude.join("skills")),
        runtimes: |dirs| vec![(Agent::Claude, &dirs.claude)],
    },
];

fn skipped(note: String) -> Outcome {
    ("skipped", Some(note))
}

pub(super) fn is_ours(text: &str) -> bool {
    text.lines().any(|line| line.starts_with(WRITTEN_BY))
}

/// `skipped` is the outcome for skills whose directory install cannot resolve.
fn each<T: Clone>(
    dirs: &Dirs,
    skipped: impl Fn(String) -> T,
    mut apply: impl FnMut(&[&Target], &Path) -> Result<T>,
) -> Result<[(&'static str, T); 2]> {
    let [agents, claude] = &TARGETS;
    let agents_skills = (agents.skills)(dirs).map_err(anyhow::Error::msg)?;
    let agents_path = agents_skills.join("rexume/SKILL.md");
    let claude_skills = match (claude.skills)(dirs) {
        Ok(skills) => skills,
        Err(note) => {
            return Ok([
                (agents.key, apply(&[agents], &agents_path)?),
                (claude.key, skipped(note)),
            ]);
        }
    };
    if physical(&claude_skills)? == physical(&agents_skills)? {
        let result = apply(&[agents, claude], &agents_path)?;
        return Ok([(agents.key, result.clone()), (claude.key, result)]);
    }
    let claude_path = claude_skills.join("rexume/SKILL.md");
    Ok([
        (agents.key, apply(&[agents], &agents_path)?),
        (claude.key, apply(&[claude], &claude_path)?),
    ])
}

/// Writes the stub at `path` unless a skill install did not write is there.
fn write_stub(path: &Path) -> Result<Outcome> {
    match std::fs::read_to_string(path) {
        Ok(text) if !is_ours(&text) => {
            return Ok(("kept", Some("not written by install".to_owned())));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("failed to read `{}`", path.display()));
        }
    }
    Ok((write(path, STUB.as_bytes())?, None))
}

/// `left` is why install leaves an agent alone, if it does. A stub is written when one of the
/// others that read it is set up.
pub(super) fn install(
    dirs: &Dirs,
    left: &dyn Fn(Agent) -> Option<String>,
) -> Result<[(&'static str, Outcome); 2]> {
    install_where(dirs, left, &|_| true)
}

/// `create` says whether a missing stub is written for the agents that read it.
fn install_where(
    dirs: &Dirs,
    left: &dyn Fn(Agent) -> Option<String>,
    create: &dyn Fn(&[Agent]) -> bool,
) -> Result<[(&'static str, Outcome); 2]> {
    each(dirs, skipped, |targets, path| {
        let readers = targets.iter().flat_map(|t| (t.runtimes)(dirs));
        let readers: Vec<Agent> = readers.map(|(agent, _)| agent).collect();
        if !path.exists() && !create(&readers) {
            return Ok(("absent", None));
        }
        let mut notes = Vec::new();
        let mut runtimes = Vec::new();
        for (agent, dir) in targets.iter().flat_map(|t| (t.runtimes)(dirs)) {
            match left(agent) {
                Some(note) => notes.push(note),
                None => runtimes.push(dir.usable()),
            }
        }
        if runtimes.iter().flatten().any(|r| r.is_dir()) {
            return write_stub(path);
        }
        let missing: Vec<String> = runtimes
            .iter()
            .flatten()
            .map(|r| format!("`{}`", dirs.show(r)))
            .collect();
        let missing = (!missing.is_empty()).then(|| format!("no {}", missing.join(" or ")));
        let blocked = runtimes.iter().filter_map(|r| r.as_ref().err().cloned());
        notes.dedup();
        let note: Vec<String> = missing.into_iter().chain(blocked).chain(notes).collect();
        Ok(("skipped", Some(note.join("; "))))
    })
}

/// What an uninstall does to an agent that reads a stub.
pub(super) enum Reader {
    Removed,
    Disabled,
    Stays,
}

/// A stub goes when an agent that reads it is removed and no other that stays is set up.
pub(super) fn uninstall(
    dirs: &Dirs,
    reader: &dyn Fn(Agent) -> Reader,
) -> Result<[(&'static str, Outcome); 2]> {
    each(dirs, skipped, |targets, path| {
        let (mut removed, mut stays) = (false, None);
        for (agent, dir) in targets.iter().flat_map(|t| (t.runtimes)(dirs)) {
            match reader(agent) {
                Reader::Removed => removed = true,
                Reader::Disabled => {}
                Reader::Stays => {
                    if let Ok(dir) = dir.usable()
                        && dir.is_dir()
                    {
                        stays = Some(dir);
                    }
                }
            }
        }
        match (removed, stays) {
            (false, _) => Ok(("kept", Some(super::NOT_SELECTED.to_owned()))),
            (true, Some(dir)) if path.exists() => {
                Ok(("kept", Some(format!("`{}` reads it", dirs.show(dir)))))
            }
            (true, _) => remove_file_and_dir(path, is_ours),
        }
    })
}

/// Replaces a stub install wrote, and writes a missing one only for an agent in `new`, which the
/// daemon has just set up for the first time: any other missing stub is one the user removed.
pub(super) fn refresh(
    dirs: &Dirs,
    enabled: &dyn Fn(Agent) -> bool,
    new: &[Agent],
) -> Result<[(&'static str, &'static str); 2]> {
    let left = |agent| (!enabled(agent)).then(String::new);
    let create = |readers: &[Agent]| readers.iter().any(|agent| new.contains(agent));
    Ok(install_where(dirs, &left, &create)?.map(|(key, (outcome, _))| (key, outcome)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stub(home: &Path, skills: &str) -> PathBuf {
        home.join(skills).join("rexume/SKILL.md")
    }

    #[test]
    fn linked_skills_directories_report_one_file_twice() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        std::fs::create_dir_all(home.join(".claude"))?;
        std::os::unix::fs::symlink("../.agents/skills", home.join(".claude/skills"))?;
        let values =
            |outcomes: [(&'static str, Outcome); 2]| outcomes.map(|(key, (v, _))| (key, v));
        assert_eq!(
            values(install(&Dirs::new(home), &|_| None)?),
            [("agents_skill", "created"), ("claude_skill", "created")]
        );
        assert_eq!(std::fs::read_to_string(stub(home, ".claude/skills"))?, STUB);
        assert_eq!(
            values(install(&Dirs::new(home), &|_| None)?),
            [("agents_skill", "unchanged"), ("claude_skill", "unchanged")]
        );
        assert_eq!(
            values(uninstall(&Dirs::new(home), &|_| Reader::Removed)?),
            [("agents_skill", "removed"), ("claude_skill", "removed")]
        );
        assert!(!home.join(".agents/skills/rexume").exists());
        assert_eq!(
            refresh(&Dirs::new(home), &|_| true, &[])?,
            [("agents_skill", "absent"), ("claude_skill", "absent")],
            "a removed stub is not written back"
        );
        assert_eq!(
            refresh(&Dirs::new(home), &|_| true, &[Agent::Claude])?,
            [("agents_skill", "created"), ("claude_skill", "created")]
        );
        Ok(())
    }

    #[test]
    fn a_linked_stub_is_written_through_and_its_link_removed() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        std::fs::create_dir_all(home.join(".pi/agent"))?;
        std::fs::create_dir_all(home.join(".claude"))?;
        let existing = home.join("dotfiles/agents/SKILL.md");
        std::fs::create_dir_all(existing.parent().unwrap())?;
        std::fs::write(
            &existing,
            format!("{WRITTEN_BY}, by an older version -->\n"),
        )?;
        let missing = home.join("dotfiles/claude/SKILL.md");
        let links = [
            (stub(home, ".agents/skills"), &existing),
            (stub(home, ".claude/skills"), &missing),
        ];
        for (link, target) in &links {
            std::fs::create_dir_all(link.parent().unwrap())?;
            std::os::unix::fs::symlink(target, link)?;
        }
        let values =
            |outcomes: [(&'static str, Outcome); 2]| outcomes.map(|(key, (v, _))| (key, v));
        assert_eq!(
            values(install(&Dirs::new(home), &|_| None)?),
            [("agents_skill", "updated"), ("claude_skill", "created")]
        );
        assert_eq!(
            values(uninstall(&Dirs::new(home), &|_| Reader::Removed)?),
            [("agents_skill", "removed"), ("claude_skill", "removed")]
        );
        for (link, target) in links {
            assert!(!link.is_symlink() && !link.parent().unwrap().exists());
            assert_eq!(std::fs::read_to_string(target)?, STUB);
        }
        Ok(())
    }

    #[test]
    fn a_linked_rexume_directory_stays() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        std::fs::create_dir_all(home.join(".pi/agent"))?;
        let target = home.join("dotfiles/rexume");
        std::fs::create_dir_all(&target)?;
        let file = target.join("SKILL.md");
        std::fs::write(&file, format!("{WRITTEN_BY}, by an older version -->\n"))?;
        let link = home.join(".agents/skills/rexume");
        std::fs::create_dir_all(link.parent().unwrap())?;
        std::os::unix::fs::symlink(&target, &link)?;
        assert_eq!(install(&Dirs::new(home), &|_| None)?[0].1.0, "updated");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&file)?, STUB);
        assert_eq!(
            uninstall(&Dirs::new(home), &|_| Reader::Removed)?[0].1.0,
            "removed"
        );
        assert!(link.is_symlink() && target.is_dir() && !file.exists());
        Ok(())
    }

    #[test]
    fn a_skill_install_did_not_write_stays() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        let (agents, claude) = (stub(home, ".agents/skills"), stub(home, ".claude/skills"));
        let (outcome, note) = install(&Dirs::new(home), &|_| None)?[0].1.clone();
        assert_eq!(
            (outcome, note.as_deref()),
            (
                "skipped",
                Some("no `~/.codex` or `~/.pi/agent` or `~/.config/opencode`")
            )
        );
        assert!(!agents.exists());

        std::fs::create_dir_all(home.join(".pi/agent"))?;
        std::fs::create_dir_all(claude.parent().unwrap())?;
        std::fs::write(&claude, "the user's own skill\n")?;
        let [(_, agents_outcome), (_, claude_outcome)] = install(&Dirs::new(home), &|_| None)?;
        assert_eq!(agents_outcome.0, "created");
        assert_eq!(
            claude_outcome,
            ("kept", Some("not written by install".to_owned()))
        );

        std::fs::write(
            &agents,
            format!("---\n---\n{WRITTEN_BY}, by an older version -->\n"),
        )?;
        assert_eq!(
            refresh(&Dirs::new(home), &|_| true, &[])?,
            [("agents_skill", "updated"), ("claude_skill", "kept")]
        );
        assert_eq!(std::fs::read_to_string(&agents)?, STUB);
        let [(_, agents_outcome), (_, claude_outcome)] =
            uninstall(&Dirs::new(home), &|_| Reader::Removed)?;
        assert_eq!((agents_outcome.0, claude_outcome.0), ("removed", "kept"));
        assert_eq!(std::fs::read_to_string(&claude)?, "the user's own skill\n");
        Ok(())
    }
}
