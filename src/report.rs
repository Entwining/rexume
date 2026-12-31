use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

use crate::proc;
use crate::rex::{Cli, require_str, str_at};
use crate::runtime::{Runtime, agy, claude};
use crate::store::{Store, ensure_lineage, new_id, now_ms};

mod hook;
mod parse;
mod save;
pub use parse::{Report, Role, parse};
use save::save;

pub fn run(runtime: Runtime, state_dir: &Path) -> Result<()> {
    // The agent writes the whole input whether or not it is needed; reading it first keeps that
    // write from meeting a closed pipe.
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("failed to read stdin")?;
    let Some(block) = std::env::var_os("REX_BLOCK") else {
        return Ok(());
    };
    let block = block.to_string_lossy();
    let input: Value = serde_json::from_str(&input).context("failed to parse the hook input")?;
    if runtime == Runtime::Agy && !agy::begin(state_dir, &input)? {
        return Ok(());
    }
    if runtime == Runtime::Claude
        && let Some(event) = claude::turn_event(&input)
    {
        let native_id = require_str(&input, "/session_id")?;
        return hook::record(state_dir, &block, &native_id, &event);
    }
    let mut report = parse(runtime, &input)?;
    let turns = runtime.record(state_dir, &report.native_id, report.transcript.as_deref());
    let start_position = match (report.record_length, turns) {
        (Some(length), _) => length,
        (None, Some(path)) => record_length(&path)?,
        (None, None) => 0,
    };
    let socket = std::env::var_os("CLAUDE_CODE_MESSAGING_SOCKET");
    let transport = transport(&input, socket.as_deref());
    let program = proc::program_above(std::process::id());
    if runtime == Runtime::Agy {
        let Some(pid) = program else {
            return Ok(());
        };
        let Some(flags) = proc::launch(pid).and_then(|l| agy::launch_flags(&l.argv)) else {
            return Ok(());
        };
        report.settings.insert("launch_flags".into(), json!(flags));
        // A slow server or database must not keep Stop from finding this turn.
        agy::started(state_dir, &input, pid)?;
    }
    bind(
        state_dir,
        &block,
        runtime,
        report,
        program,
        start_position,
        transport,
    )?;
    runtime.started(state_dir, &input)
}

/// Records `program`'s conversation as the pane's, when `program` is the pane's foreground program.
pub fn bind(
    state_dir: &Path,
    block: &str,
    runtime: Runtime,
    mut report: Report,
    program: Option<u32>,
    start_position: u64,
    transport: Map<String, Value>,
) -> Result<()> {
    let observed_at = now_ms();
    let rex = Cli::from_env()?;
    let process = rex.block_method(block, "process")?;
    let Some((foreground, program)) =
        program.and_then(|program| Some((foreground_of(&process, program)?, program)))
    else {
        bail!(
            "this {runtime} process is not the pane's foreground program, so nothing was recorded"
        );
    };
    report.settings.extend(runtime.launch_settings(program));
    let pid = i64::from(foreground);
    let agent_pid = (foreground != program).then_some(i64::from(program));
    let pid_start = proc::start_key(pid);
    let agent_start = agent_pid.and_then(proc::start_key);
    let mut store = Store::open(state_dir)?;
    let instance = rex.instance(state_dir)?.id;
    let tx = store.write()?;
    let lineage = ensure_lineage(&tx, &instance, block)?;
    record(
        &tx,
        &lineage,
        runtime,
        &report,
        &Process {
            transport,
            instance,
            observed_at,
            pid,
            pid_start,
            agent_pid,
            agent_start,
            name: str_at(&process, "/foreground/name").map(str::to_owned),
            own_program: own_program(&process, program),
            start_position,
        },
    )?;
    tx.commit()?;
    Ok(())
}

/// An older integration may support fewer controls or take notices only between turns.
fn transport(input: &Value, messaging_socket: Option<&OsStr>) -> Map<String, Value> {
    let mut transport = Map::new();
    if let Some(socket) = messaging_socket {
        transport.insert("messaging_socket".into(), socket.to_string_lossy().into());
    }
    if let Some(controls) = input.get("controls").filter(|controls| controls.is_array()) {
        transport.insert("controls".into(), controls.clone());
    }
    if input.get("steers") == Some(&Value::Bool(true)) {
        transport.insert("steers".into(), true.into());
    }
    transport
}

/// The pane's foreground as Rex reports it: the program itself, or the login shell Rex resumed it
/// through, which runs it in the shell's own process group and which Rex may name instead.
fn foreground_of(process: &Value, program: u32) -> Option<u32> {
    let foreground = process.get("foreground")?;
    let pid = u32::try_from(foreground.get("pid")?.as_u64()?).ok()?;
    let launcher = || {
        str_at(foreground, "/argv0").is_some_and(|argv0| argv0.starts_with('-'))
            && proc::parent(i64::from(program)) == Some(i64::from(pid))
            && proc::launch(pid).is_some_and(|launch| launch.argv.len() > 1)
    };
    (pid == program || launcher()).then_some(pid)
}

/// Whether the agent is the terminal's own program. The agent, not a launcher Rex names as the
/// foreground, since `daemon::block::agent_gone` moves the occupant to the agent at its exit.
fn own_program(process: &Value, program: u32) -> bool {
    process.pointer("/child/pid").and_then(Value::as_u64) == Some(u64::from(program))
}

pub fn record_length(path: &Path) -> Result<u64> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

pub struct Process {
    pub transport: Map<String, Value>,
    pub instance: String,
    pub observed_at: i64,
    pub pid: i64,
    pub pid_start: Option<i64>,
    pub agent_pid: Option<i64>,
    pub agent_start: Option<i64>,
    pub name: Option<String>,
    pub own_program: bool,
    pub start_position: u64,
}

pub fn record(
    tx: &Transaction,
    lineage: &str,
    runtime: Runtime,
    report: &Report,
    process: &Process,
) -> Result<()> {
    if report.role == Role::Inner {
        return Ok(());
    }
    let now = process.observed_at;
    let prior = tx
        .query_row(
            "SELECT reported_at > ?2,
               (instance_id IS NULL OR instance_id = ?3) AND pid = ?4
                 AND (pid_start IS NULL OR ?5 IS NULL OR pid_start = ?5)
                 AND agent_pid IS ?6 AND (agent_start IS NULL OR ?7 IS NULL OR agent_start = ?7),
               pid_name IS NULL OR pid_name IS ?8,
               CASE WHEN instance_id = ?3 AND runtime = ?9 THEN native_id END,
               CASE WHEN pid_start = ?5 AND (agent_pid IS NULL OR agent_start = ?7)
                 AND bound_at <= ?2 THEN binding_id END
             FROM occupant WHERE block_lineage = ?1",
            params![
                lineage,
                now,
                process.instance,
                process.pid,
                process.pid_start,
                process.agent_pid,
                process.agent_start,
                process.name,
                runtime.as_str()
            ],
            |row| <(bool, bool, bool, Option<String>, Option<String>)>::try_from(row),
        )
        .optional()?;
    let had_occupant = prior.is_some();
    let (stale, execution, name, current, binding) = prior.unwrap_or_default();
    if report.role == Role::Unmarked && execution && name {
        return Ok(());
    }
    let same = execution && current.as_ref() == Some(&report.native_id);
    // A saved chat keeps its side-chat header on a standalone resume. To share
    // the parent or replace another thread in this process we need its start times.
    let side = match &report.role {
        Role::Side { parent, resume } if !same => match (execution, current, binding) {
            (true, Some(active), Some(id)) if &active == parent => Some((active, id)),
            (true, Some(_), Some(_)) if *resume && !stale => None,
            (false, ..) if *resume => None,
            _ => return Ok(()),
        },
        _ => None,
    };
    if had_occupant && !same {
        crate::task::occupant_changed(tx, lineage, &process.instance, now)?;
    }
    if stale && side.is_none() {
        // A delayed report can reveal a switch away and back between two identical reports.
        // Keep the latest settings and recipient, but revoke the earlier binding's close.
        if !same {
            tx.execute(
                "UPDATE occupant SET binding_id = ?1, bound_at = reported_at, previous_pid = NULL
                 WHERE block_lineage = ?2 AND instance_id = ?3 AND bound_at <= ?4",
                params![new_id(), lineage, process.instance, now],
            )?;
        }
        return Ok(());
    }
    save(tx, lineage, runtime, report, process, same, side)
}

#[cfg(test)]
mod tests;
