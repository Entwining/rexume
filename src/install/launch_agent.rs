use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::definition::{DEFINITION_VAR, definition_id};
use super::{Install, Outcome, remove_file, run_manager, write};
use crate::event::Queue;

pub(super) const KEY: &str = "launch_agent";
pub(super) const NAME_KEY: &str = "launch_agent_label";
pub(super) const NAME: &str = "io.github.entwining.rexume";

/// launchd kills a job that outlives its exit timeout, so this bounds only a stop that neither the
/// daemon nor launchd ends.
const EXIT_DEADLINE: Duration = Duration::from_secs(30);

fn plist_path(home: &Path) -> PathBuf {
    home.join(format!("Library/LaunchAgents/{NAME}.plist"))
}

pub(super) fn install(install: &Install, home: &Path) -> Result<&'static str> {
    let path = plist_path(home);
    let logs = home.join("Library/Logs");
    std::fs::create_dir_all(&logs)
        .with_context(|| format!("failed to create `{}`", logs.display()))?;
    let (wanted, id) = plist(install, &log_path(home))?;
    let current = match plist::Value::from_file(&path) {
        Ok(current) => Some(current),
        Err(e) if e.as_io().is_some_and(|io| io.kind() == ErrorKind::NotFound) => None,
        Err(e) => {
            return Err(e).with_context(|| format!("failed to parse `{}`", path.display()));
        }
    };
    let changed = current.as_ref() != Some(&wanted);
    let job = loaded()?;
    if !changed && job.as_ref().and_then(|job| job.definition.as_deref()) == Some(&*id) {
        return Ok("unchanged");
    }
    // Stopping the old job before writing means that whichever step fails, the plist still
    // differs or the job is not loaded, and the next install finishes the reload.
    if let Some(job) = job {
        stop(&job)?;
    }
    if changed {
        write(&path, &xml(&wanted)?)?;
    }
    launchctl(&["bootstrap", &domain(), &path.to_string_lossy()])?;
    Ok(if current.is_none() {
        "created"
    } else {
        "updated"
    })
}

pub(super) fn refresh(command: Install, argv: &[String], home: &Path) -> Result<&'static str> {
    let path = plist_path(home);
    let current = match plist::Value::from_file(&path) {
        Ok(current) => current,
        Err(e) if e.as_io().is_some_and(|io| io.kind() == ErrorKind::NotFound) => {
            return Ok("absent");
        }
        Err(e) => {
            return Err(e).with_context(|| format!("failed to parse `{}`", path.display()));
        }
    };
    let dict = current.as_dictionary();
    let arguments: Option<Vec<&str>> = dict
        .and_then(|d| d.get("ProgramArguments"))
        .and_then(plist::Value::as_array)
        .and_then(|args| args.iter().map(plist::Value::as_string).collect());
    if arguments.is_none_or(|args| args != argv) {
        return Ok("kept");
    }
    let env: Option<Vec<(String, String)>> = dict
        .and_then(|d| d.get("EnvironmentVariables"))
        .and_then(plist::Value::as_dictionary)
        .and_then(|env| {
            env.iter()
                .map(|(k, v)| Some((k.clone(), v.as_string()?.to_owned())))
                .collect()
        });
    let Some(install) = env.and_then(|env| command.with_environment(env)) else {
        return Ok("kept");
    };
    let (wanted, _) = plist(&install, &log_path(home))?;
    if wanted == current {
        return Ok("unchanged");
    }
    write(&path, &xml(&wanted)?)
}

pub(super) fn unload(_home: &Path) -> Result<()> {
    if let Some(job) = loaded()? {
        stop(&job)?;
    }
    Ok(())
}

pub(super) fn remove(home: &Path) -> Result<Outcome> {
    remove_file(&plist_path(home), |_| true)
}

struct Loaded {
    pid: Option<i64>,
    /// The `REXUME_JOB_DEFINITION` of the plist launchd loaded, which the plist on disk no longer
    /// shows once the daemon has rewritten it.
    definition: Option<String>,
}

/// `bootout` returns once launchd has sent `SIGTERM`, but the job stays loaded until its process
/// exits, and a `bootstrap` before then fails with `5: Input/output error`.
fn stop(job: &Loaded) -> Result<()> {
    let queue = Queue::new()?;
    // Watched before the bootout, so that an exit in between is not missed.
    let running = match job.pid {
        Some(pid) => queue.exit(pid, 0)?,
        None => false,
    };
    launchctl(&["bootout", &service()])?;
    if running && queue.wait(Some(EXIT_DEADLINE))?.is_empty() {
        bail!(
            "the daemon did not exit within {}s of `launchctl bootout`",
            EXIT_DEADLINE.as_secs()
        );
    }
    Ok(())
}

pub(super) fn plist(install: &Install, log: &Path) -> Result<(plist::Value, String)> {
    let log = log.to_string_lossy().into_owned();
    let exe = install.exe.to_string_lossy().into_owned();
    let dict =
        |pairs: Vec<(&str, plist::Value)>| plist::Value::Dictionary(pairs.into_iter().collect());
    let env = std::iter::once(("PATH", &install.path))
        .chain(install.env.iter().map(|(k, v)| (k.as_str(), v)))
        .map(|(k, v)| (k, v.clone().into()))
        .collect();
    // The job runs only while the executable exists, so removing rexume without uninstall stops
    // it instead of leaving launchd to restart a missing program.
    let mut value = dict(vec![
        ("Label", NAME.to_owned().into()),
        (
            "ProgramArguments",
            plist::Value::Array(install.arguments().map(plist::Value::from).into()),
        ),
        ("EnvironmentVariables", dict(env)),
        // No `ProcessType`: Background limits would slow the restores users wait on at login.
        (
            "KeepAlive",
            dict(vec![("PathState", dict(vec![(exe.as_str(), true.into())]))]),
        ),
        ("ThrottleInterval", 2.into()),
        ("StandardOutPath", log.clone().into()),
        ("StandardErrorPath", log.into()),
    ]);
    let id = definition_id(&xml(&value)?);
    if let Some(env) = value
        .as_dictionary_mut()
        .and_then(|d| d.get_mut("EnvironmentVariables"))
        .and_then(plist::Value::as_dictionary_mut)
    {
        env.insert(DEFINITION_VAR.to_owned(), id.clone().into());
    }
    Ok((value, id))
}

fn xml(value: &plist::Value) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    value.to_writer_xml(&mut bytes)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn log_path(home: &Path) -> PathBuf {
    home.join("Library/Logs/rexume.log")
}

fn domain() -> String {
    format!("gui/{}", nix::unistd::getuid())
}

fn service() -> String {
    format!("{}/{NAME}", domain())
}

fn loaded() -> Result<Option<Loaded>> {
    let output = Command::new("launchctl")
        .args(["print", &service()])
        .output()
        .context("failed to run `launchctl`")?;
    if !output.status.success() {
        return Ok(None);
    }
    // The service's own properties are indented by one tab, those of its sections by more.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let pid = stdout
        .lines()
        .find_map(|line| line.strip_prefix("\tpid = ")?.parse().ok());
    let entry = format!("\t\t{DEFINITION_VAR} => ");
    let definition = stdout
        .lines()
        .skip_while(|line| *line != "\tenvironment = {")
        .take_while(|line| *line != "\t}")
        .find_map(|line| Some(line.strip_prefix(&entry)?.to_owned()));
    Ok(Some(Loaded { pid, definition }))
}

fn launchctl(args: &[&str]) -> Result<()> {
    run_manager("launchctl", args).map(drop)
}
