use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::definition::{DEFINITION_VAR, definition_id};
use super::{Install, Outcome, remove_file, run_manager, write};

pub(super) const KEY: &str = "systemd_unit";
pub(super) const NAME_KEY: &str = "systemd_unit_name";
pub(super) const NAME: &str = "rexume.service";

fn unit_path(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("systemd/user")
        .join(NAME)
}

pub(super) fn install(install: &Install, home: &Path) -> Result<&'static str> {
    let path = unit_path(home);
    let (wanted, id) = unit(install);
    let current = match std::fs::read(&path) {
        Ok(current) => Some(current),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("failed to read `{}`", path.display())),
    };
    let changed = current.as_deref() != Some(wanted.as_bytes());
    let state = state().context(
        "failed to reach the systemd user manager, which runs the daemon; without one, run \
         `rexume daemon` from another service manager",
    )?;
    if !changed && !state.stale && state.active && state.enabled && runs(state.pid, &id) {
        return Ok("unchanged");
    }
    // Stopping the old service before writing means that whichever step fails, the unit still
    // differs, the manager still needs a reload, or the service is not running, and the next
    // install finishes the restart.
    if state.running {
        systemctl(&["stop", NAME])?;
    }
    if changed {
        write(&path, wanted.as_bytes())?;
    }
    // Every start counts against the start limit, install's own too, and a service that reached it
    // refuses starts until the limit's window ends. The manager unloads a stopped service unless it
    // is enabled or failed, and refuses to reset one it has unloaded.
    if state.enabled || state.failed {
        systemctl(&["reset-failed", NAME])?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", NAME])?;
    Ok(if current.is_none() {
        "created"
    } else {
        "updated"
    })
}

pub(super) fn refresh(command: Install, argv: &[String], home: &Path) -> Result<&'static str> {
    let path = unit_path(home);
    let current = match std::fs::read_to_string(&path) {
        Ok(current) => current,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok("absent"),
        Err(e) => return Err(e).with_context(|| format!("failed to read `{}`", path.display())),
    };
    let exec_start = exec_start(argv);
    if !current
        .lines()
        .any(|line| line.strip_prefix("ExecStart=") == Some(exec_start.as_str()))
    {
        return Ok("kept");
    }
    let env: Option<Vec<(String, String)>> = current
        .lines()
        .filter_map(|line| line.strip_prefix("Environment="))
        .map(|word| {
            let pair = unquote(word)?;
            let (k, v) = pair.split_once('=')?;
            Some((k.to_owned(), v.to_owned()))
        })
        .collect();
    let Some(install) = env.and_then(|env| command.with_environment(env)) else {
        return Ok("kept");
    };
    let (wanted, _) = unit(&install);
    if wanted == current {
        return Ok("unchanged");
    }
    write(&path, wanted.as_bytes())?;
    systemctl(&["daemon-reload"])?;
    Ok("updated")
}

pub(super) fn unload(home: &Path) -> Result<()> {
    let state = match state() {
        Ok(state) => state,
        // Install writes the hooks before it fails to reach the manager, so uninstall still
        // removes them when install never wrote a unit.
        Err(_) if !unit_path(home).exists() => return Ok(()),
        Err(e) => return Err(e),
    };
    if state.loaded {
        systemctl(&["disable", "--now", NAME])?;
    } else if state.running {
        systemctl(&["stop", NAME])?;
    }
    Ok(())
}

pub(super) fn remove(home: &Path) -> Result<Outcome> {
    let outcome = remove_file(&unit_path(home), |_| true)?;
    if outcome.0 == "removed" {
        systemctl(&["daemon-reload"])?;
    }
    Ok(outcome)
}

pub(super) fn unit(install: &Install) -> (String, String) {
    let environment: Vec<String> = std::iter::once(("PATH", install.path.as_str()))
        .chain(install.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .map(|(k, v)| format!("Environment={}", quote(&format!("{k}={v}"), false)))
        .collect();
    // The service restarts after any exit, as it does after the daemon exits for a replaced
    // executable. With 2 seconds between starts, six never fall within the default window of 10
    // seconds, so the window is 30 seconds, and the retries end at the sixth start within it, as
    // once the executable is gone.
    let render = |environment: &[String]| {
        format!(
            "[Unit]
Description=rexume, which reopens agent conversations in restored Rex panes
StartLimitIntervalSec=30
StartLimitBurst=5

[Service]
ExecStart={}
{}
Restart=always
RestartSec=2

[Install]
WantedBy=default.target
",
            exec_start(&install.arguments()),
            environment.join("\n"),
        )
    };
    let id = definition_id(render(&environment).as_bytes());
    let line = format!(
        "Environment={}",
        quote(&format!("{DEFINITION_VAR}={id}"), false)
    );
    (render(&[environment, vec![line]].concat()), id)
}

/// systemd substitutes variables in a command's arguments but not in its executable path.
fn exec_start(args: &[String]) -> String {
    let command: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(i, arg)| quote(arg, i > 0))
        .collect();
    command.join(" ")
}

/// systemd expands `%` specifiers in every setting and, where `variables` says so, `$` variables,
/// and reads C escapes inside quotes.
fn quote(word: &str, variables: bool) -> String {
    let mut quoted = String::from('"');
    for c in word.chars() {
        match c {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            '\n' => quoted.push_str("\\n"),
            '%' => quoted.push_str("%%"),
            '$' if variables => quoted.push_str("$$"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Reads back a word `quote` wrote without `variables`.
pub(super) fn unquote(word: &str) -> Option<String> {
    let mut chars = word.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut unquoted = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                'n' => unquoted.push('\n'),
                c @ ('"' | '\\') => unquoted.push(c),
                _ => return None,
            },
            '%' => {
                if chars.next()? != '%' {
                    return None;
                }
                unquoted.push('%');
            }
            '"' => return None,
            _ => unquoted.push(c),
        }
    }
    Some(unquoted)
}

struct State {
    loaded: bool,
    /// Started and not between restarts.
    active: bool,
    running: bool,
    /// The service stopped on an error or its start limit.
    failed: bool,
    enabled: bool,
    stale: bool,
    pid: Option<i64>,
}

fn state() -> Result<State> {
    let output = systemctl(&[
        "show",
        "--property=LoadState,ActiveState,UnitFileState,NeedDaemonReload,MainPID",
        NAME,
    ])?;
    let value = |key: &str| {
        output
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or_default()
    };
    let active = value("ActiveState");
    Ok(State {
        loaded: value("LoadState") == "loaded",
        active: active == "active",
        running: !matches!(active, "inactive" | "failed"),
        failed: active == "failed",
        enabled: value("UnitFileState") == "enabled",
        stale: value("NeedDaemonReload") == "yes",
        pid: value("MainPID").parse().ok().filter(|pid| *pid != 0),
    })
}

fn systemctl(args: &[&str]) -> Result<String> {
    run_manager("systemctl", &[&["--user"], args].concat())
}

/// Whether the service's daemon was started from the definition `id` names. Read from the process,
/// because systemd's own view of the unit follows the file at the `daemon-reload` the daemon runs
/// after rewriting it.
fn runs(pid: Option<i64>, id: &str) -> bool {
    pid.and_then(|pid| u32::try_from(pid).ok())
        .and_then(crate::proc::launch)
        .is_some_and(|launch| launch.var(DEFINITION_VAR) == Some(id))
}
