mod agent;
mod agy;
mod claude_plugin;
mod definition;
mod dirs;
mod extension;
mod file;
mod hook;
#[cfg(target_os = "macos")]
mod launch_agent;
mod record;
mod refresh;
mod skill;
#[cfg(target_os = "linux")]
mod systemd_unit;

use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
#[cfg(target_os = "macos")]
use launch_agent as job;
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use systemd_unit as job;

pub use agent::Agent;
pub use definition::Install;
pub use dirs::Dirs;
use extension::{OMP_EXTENSION, OPENCODE_PLUGIN, PI_EXTENSION};
use file::{read_json, refresh_file, remove_file, remove_file_and_dir, write, write_json};
pub use hook::missing_claude_hooks;
use hook::{CLAUDE_EVENTS, CODEX_EVENTS, Targets, add_hook, remove_hook};
pub use record::Record;
pub use refresh::refresh_integrations;

/// Rewrites the job's definition in this version's template when it runs `argv`, the command this
/// daemon was started with, keeping the environment install gave it: the daemon's own environment
/// can hold variables the job never set, and install alone decides `PATH` and the runtimes'
/// directories. The running job keeps its definition until it is next loaded, which `install` does
/// at once.
pub fn refresh_job(
    home: &Path,
    argv: &[String],
    exe: &Path,
    rex: &Path,
    server: &str,
) -> Result<&'static str> {
    let command = Install {
        exe: exe.to_owned(),
        rex: rex.to_owned(),
        server: server.to_owned(),
        path: String::new(),
        env: Vec::new(),
    };
    job::refresh(command, argv, home)
}

fn run_manager(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("failed to run `{program}`"))?;
    check(&format!("{program} {}", args.join(" ")), &output)
}

fn check(command: &str, output: &Output) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.trim().is_empty() {
            bail!("`{command}` exited {}", output.status);
        }
        bail!("`{command}` failed: {}", stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Refuses an interactive worker whose agent `uninstall --agent` removed: nothing would report its
/// turns, so its round would stay open. Only that is certain: `seen` says what the daemon need not
/// set up, not what is in place, and a missing file may be one the user loads another way.
pub fn check_followed(state_dir: &Path, command: &[String]) -> Result<()> {
    let (Some(agent), Some(record)) = (Agent::started_by(command), Record::load(state_dir)?) else {
        return Ok(());
    };
    let name = agent.name();
    if record.is_disabled(agent) {
        bail!(
            "`rexume uninstall --agent {name}` removed what reports {name}'s turns, so no task can \
             follow its conversation; start it with `--result-file`, or set it up again with \
             `rexume install --agent {name}`"
        );
    }
    Ok(())
}

pub(crate) fn check_remote(program: &str) -> Result<()> {
    let dirs = Dirs::from_env(&std::env::home_dir().context("HOME is not set")?);
    let installed = match program {
        "pi" => PI_EXTENSION.installed(&dirs)?,
        "omp" => OMP_EXTENSION.installed(&dirs)?,
        "agy" => agy::installed(&dirs)?,
        _ => bail!(
            "use pi, omp or agy directly for remote interactive workers, or use --result-file"
        ),
    };
    if !installed {
        bail!("run rexume install --agent {program} on the executor first")
    }
    Ok(())
}

type Outcome = (&'static str, Option<String>);

fn outcomes<const N: usize>(entries: [(&str, Outcome); N]) -> Value {
    let mut out = serde_json::Map::from_iter([("version".to_owned(), json!(1))]);
    for (key, (value, note)) in entries {
        out.insert(key.to_owned(), json!(value));
        out.insert(format!("{key}_note"), json!(note));
    }
    Value::Object(out)
}

const NOT_SELECTED: &str = "not selected";

/// Why install leaves each agent alone, in `Agent::ALL`'s order: `--agent` names others, or the
/// record holds it as disabled.
fn left_alone(agents: &[Agent], record: &Record) -> [Option<String>; 6] {
    Agent::ALL.map(|agent| {
        if !agents.is_empty() {
            return (!agents.contains(&agent)).then(|| NOT_SELECTED.to_owned());
        }
        record.is_disabled(agent).then(|| {
            let name = agent.name();
            format!("disabled by `rexume uninstall --agent {name}`")
        })
    })
}

/// With `agents`, sets up only those and enables each again; the job and the other agents stay as
/// they are.
pub fn install(
    dirs: &Dirs,
    install: &Install,
    agents: &[Agent],
    state_dir: &Path,
) -> Result<Value> {
    let home = &dirs.home;
    let targets = Targets::new(dirs);
    let mut record = Record::load(state_dir)?.unwrap_or_default();
    for agent in agents {
        record.enable(*agent);
    }
    let left = left_alone(agents, &record);
    let part = |agent: Agent, run: &dyn Fn() -> Result<Outcome>| match &left[agent as usize] {
        Some(note) => Ok(("skipped", Some(note.clone()))),
        None => run(),
    };
    let claude = part(Agent::Claude, &|| {
        let hook = json!({ "type": "command", "command": "rexume report claude", "timeout": 5 });
        add_hook(dirs, &targets.claude, "claude", &CLAUDE_EVENTS, &hook)
    })?;
    let codex = part(Agent::Codex, &|| {
        let hook = json!({ "command": "rexume report codex", "timeout": 5, "type": "command" });
        add_hook(dirs, &targets.codex, "codex", &CODEX_EVENTS, &hook)
    })?;
    let pi = part(Agent::Pi, &|| PI_EXTENSION.install(dirs))?;
    let omp = part(Agent::Omp, &|| OMP_EXTENSION.install(dirs))?;
    let opencode = part(Agent::Opencode, &|| OPENCODE_PLUGIN.install(dirs))?;
    let agy = part(Agent::Agy, &|| agy::install(dirs))?;
    for (agent, outcome) in Agent::ALL
        .into_iter()
        .zip([&claude, &codex, &pi, &omp, &opencode, &agy])
    {
        if outcome.0 != "skipped" {
            record.see(agent);
        }
    }
    // Before the job, so that the daemon it starts reads what was set up here.
    record.save(state_dir)?;
    let daemon = if agents.is_empty() {
        (job::install(install, home)?, None)
    } else {
        ("skipped", Some(NOT_SELECTED.to_owned()))
    };
    // After the job, so that a stub that cannot be written does not keep the daemon from running.
    let [agents_skill, claude_skill] = skill::install(dirs, &|agent| left[agent as usize].clone())?;
    // Last: notices and requests reach Claude Code without the plugin, so a failing `claude`
    // leaves only the plugin for the next install.
    let plugin = part(Agent::Claude, &|| {
        claude_plugin::install(dirs, &install.path)
    })?;
    let mut out = outcomes([
        ("claude_hook", claude),
        (claude_plugin::KEY, plugin),
        ("codex_hook", codex),
        ("pi_extension", pi),
        ("omp_extension", omp),
        ("opencode_plugin", opencode),
        ("agy_plugin", agy),
        agents_skill,
        claude_skill,
        (job::KEY, daemon),
    ]);
    out[job::NAME_KEY] = json!(job::NAME);
    Ok(out)
}

/// With `agents`, removes only theirs and records each as disabled, so that neither the daemon nor
/// a later install sets it up again; the job keeps running.
pub fn uninstall(dirs: &Dirs, path: &str, agents: &[Agent], state_dir: &Path) -> Result<Value> {
    let home = &dirs.home;
    let targets = Targets::new(dirs);
    let all = agents.is_empty();
    let mut record = Record::load(state_dir)?.unwrap_or_default();
    if all {
        // The daemon rewrites the plugin, the extensions, and the stub when it starts, so it is
        // stopped before they are removed.
        job::unload(home)?;
    } else {
        // Before anything is removed, so that a daemon starting meanwhile leaves the agent alone.
        for agent in agents {
            record.disable(*agent);
        }
        record.save(state_dir)?;
    }
    let part = |agent: Agent, run: &dyn Fn() -> Result<Outcome>| {
        if all || agents.contains(&agent) {
            run()
        } else {
            Ok(("kept", Some(NOT_SELECTED.to_owned())))
        }
    };
    let claude = part(Agent::Claude, &|| {
        remove_hook(&targets.claude, "claude", &CLAUDE_EVENTS)
    })?;
    let codex = part(Agent::Codex, &|| {
        remove_hook(&targets.codex, "codex", &CODEX_EVENTS)
    })?;
    let pi = part(Agent::Pi, &|| PI_EXTENSION.uninstall(dirs))?;
    let omp = part(Agent::Omp, &|| OMP_EXTENSION.uninstall(dirs))?;
    let opencode = part(Agent::Opencode, &|| OPENCODE_PLUGIN.uninstall(dirs))?;
    let agy = part(Agent::Agy, &|| agy::uninstall(dirs))?;
    let daemon = if all {
        job::remove(home)?
    } else {
        ("kept", Some(NOT_SELECTED.to_owned()))
    };
    let [agents_skill, claude_skill] = skill::uninstall(dirs, &|agent| {
        if all || agents.contains(&agent) {
            skill::Reader::Removed
        } else if record.is_disabled(agent) {
            skill::Reader::Disabled
        } else {
            skill::Reader::Stays
        }
    })?;
    if all {
        Record::remove(state_dir)?;
    }
    // Last, so that a missing or failing `claude` leaves only the plugin for the next uninstall.
    let plugin = part(Agent::Claude, &|| {
        Ok((claude_plugin::uninstall(dirs, path)?, None))
    })?;
    Ok(outcomes([
        ("claude_hook", claude),
        (claude_plugin::KEY, plugin),
        ("codex_hook", codex),
        ("pi_extension", pi),
        ("omp_extension", omp),
        ("opencode_plugin", opencode),
        ("agy_plugin", agy),
        agents_skill,
        claude_skill,
        (job::KEY, daemon),
    ]))
}

#[cfg(test)]
mod tests;
