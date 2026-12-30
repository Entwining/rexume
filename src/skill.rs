use anyhow::{Context, Result};

pub const STUB: &str = include_str!("../skills/rexume/SKILL.md");
const GUIDE: &str = include_str!("../skills/rexume/guide.md");
const AGENTS: &str = include_str!("../skills/rexume/agents.md");
const RUNTIMES: &str = include_str!("../skills/rexume/runtimes.md");
const CLI: &str = include_str!("../docs/cli.md");

/// A part of the guide to read before a given action.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Topic {
    /// Inspecting Rex state and reading from another host without launching a worker
    Inspect,
    /// Starting, prompting, and collecting from other coding agents, and running a panel
    Agents,
    /// What differs between runtimes, as the host or as a participant
    Runtimes,
    /// The task commands' contract: the `task` section of Rexume's command-line reference, after
    /// the conventions every command shares
    Task,
}

/// `disabled` names the agents `rexume uninstall --agent` removed, which the guide then says, so
/// that an orchestrator plans no interactive worker a task cannot follow.
pub fn text(topic: Option<Topic>, disabled: &[String]) -> Result<String> {
    Ok(match topic {
        None if disabled.is_empty() => GUIDE.to_owned(),
        None => format!(
            "{GUIDE}\n## Agents without Rexume on this machine\n\n`rexume uninstall --agent` \
             removed what reports the turns of {}. `rexume task start --interactive` refuses these \
             agents: start one with `--result-file`, or ask the user to run `rexume install \
             --agent NAME`.\n",
            disabled.join(", ")
        ),
        Some(Topic::Inspect) => {
            let (inspect, _) = GUIDE
                .split_once("\n## Label and place work\n")
                .context("the Rexume guide has no end to its inspection section")?;
            format!("{inspect}\nBefore going beyond a lookup, read `rexume skill show` in full.\n")
        }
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
    fn inspection_includes_the_remote_read_but_stops_before_launching_workers() -> Result<()> {
        let inspect = text(Some(Topic::Inspect), &[])?;
        assert!(inspect.contains("rex.exec.session"));
        assert!(!inspect.contains("rexume task start"));
        assert!(text(None, &[])?.contains("rexume task start"));
        Ok(())
    }

    #[test]
    fn the_task_topic_is_the_conventions_and_the_whole_task_section() -> Result<()> {
        let conventions = CLI.split_once("\n## ").unwrap().0;
        let after = CLI.split_once("\n## task\n").unwrap().1;
        let body = after.split_once("\n## ").map_or(after, |(task, _)| task);
        assert_eq!(
            text(Some(Topic::Task), &[])?,
            format!("{conventions}\n## task\n{body}\n")
        );
        Ok(())
    }
}
