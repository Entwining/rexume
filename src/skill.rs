use anyhow::{Context, Result};

pub const STUB: &str = include_str!("../skills/rexume/SKILL.md");
const GUIDE: &str = include_str!("../skills/rexume/guide.md");
const AGENTS: &str = include_str!("../skills/rexume/agents.md");
const RUNTIMES: &str = include_str!("../skills/rexume/runtimes.md");
const CLI: &str = include_str!("../docs/cli.md");

/// A part of the guide that its main text tells the agent to read before a given action.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Topic {
    /// Starting, prompting, and collecting from other coding agents, and running a panel
    Agents,
    /// What differs between Claude Code, Codex, and Pi, as the host or as a participant
    Runtimes,
    /// The task commands' contract: the `task` section of Rexume's command-line reference, after
    /// the conventions every command shares
    Task,
}

pub fn text(topic: Option<Topic>) -> Result<String> {
    Ok(match topic {
        None => GUIDE.to_owned(),
        Some(Topic::Agents) => AGENTS.to_owned(),
        Some(Topic::Runtimes) => RUNTIMES.to_owned(),
        Some(Topic::Task) => task_contract()?,
    })
}

fn task_contract() -> Result<String> {
    let mut starts: Vec<usize> = CLI.match_indices("\n## ").map(|(i, _)| i + 1).collect();
    starts.insert(0, 0);
    starts.push(CLI.len());
    let parts: Vec<&str> = starts.windows(2).map(|w| &CLI[w[0]..w[1]]).collect();
    let task = parts
        .iter()
        .find(|part| part.starts_with("## task\n"))
        .context("docs/cli.md has no `task` section")?;
    Ok(format!("{}{task}", parts[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_topic_is_the_conventions_and_the_whole_task_section() -> Result<()> {
        let task = text(Some(Topic::Task))?;
        assert!(task.starts_with("# Rexume command line\n"));
        let sections: Vec<&str> = task.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(sections, ["## task"], "only the task section follows");
        assert!(
            task.contains("`task wait` exits 3"),
            "the exit codes are kept"
        );
        assert!(task.contains("`TASK` has `id`"), "the section is whole");
        Ok(())
    }
}
