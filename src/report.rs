use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};

use crate::proc;
use crate::rex::{Cli, require_str, str_at};
use crate::runtime::{Runtime, agy, claude};
use crate::store::{Store, ensure_lineage, now_ms};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Own,
    Inner,
    Unmarked,
}

pub struct Report {
    pub native_id: String,
    pub role: Role,
    pub transcript: Option<String>,
    pub resumable: bool,
    /// A JSON merge patch (RFC 7396) over the recorded settings.
    pub settings: Map<String, Value>,
    /// Measured by the Pi and omp extensions and the OpenCode plugin, whose session goes on while the
    /// report runs; a Claude Code or Codex hook holds the session until the report ends, so the
    /// report measures it.
    pub record_length: Option<u64>,
}

mod parse;
pub use parse::parse;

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
        return claude::append(state_dir, &native_id, &event);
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
    let instance = require_str(&rex.call("server.status", &json!({}))?, "/instance_id")?;
    let mut store = Store::open(state_dir)?;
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
            pid: i64::from(foreground),
            agent_pid: (foreground != program).then_some(i64::from(program)),
            name: str_at(&process, "/foreground/name").map(str::to_owned),
            own_program: own_program(&process, program),
            start_position,
        },
    )?;
    tx.commit()?;
    Ok(())
}

/// How a message or a control reaches the process that reports: Claude Code's socket, and the
/// controls its integration handles, which one loaded before an upgrade may not name.
fn transport(input: &Value, messaging_socket: Option<&OsStr>) -> Map<String, Value> {
    let mut transport = Map::new();
    if let Some(socket) = messaging_socket {
        transport.insert("messaging_socket".into(), socket.to_string_lossy().into());
    }
    if let Some(controls) = input.get("controls").filter(|controls| controls.is_array()) {
        transport.insert("controls".into(), controls.clone());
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
    pub pid: i64,
    pub agent_pid: Option<i64>,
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
    let inner = match report.role {
        Role::Own => false,
        Role::Inner => true,
        Role::Unmarked => tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM occupant
               WHERE block_lineage = ?1 AND pid = ?2 AND (pid_name IS NULL OR pid_name = ?3)
                 AND (instance_id IS NULL OR instance_id = ?4))",
            params![lineage, process.pid, process.name, process.instance],
            |row| row.get(0),
        )?,
    };
    if inner {
        return Ok(());
    }
    let now = now_ms();
    // The update patches with the report's own settings: `excluded.settings` is the inserted
    // value, which no longer holds the `null`s that remove a key.
    tx.execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, settings, reported_at)
           VALUES (?1, ?2, ?3, ?4, json_patch('{}', ?5), ?6)
         ON CONFLICT (runtime, native_id) DO UPDATE SET
           transcript = COALESCE(excluded.transcript, transcript), resumable = excluded.resumable,
           settings = json_patch(settings, ?5), reported_at = excluded.reported_at",
        params![
            runtime.as_str(),
            report.native_id,
            report.transcript,
            report.resumable,
            serde_json::to_string(&report.settings)?,
            now,
        ],
    )?;
    let transport = (!process.transport.is_empty())
        .then(|| serde_json::to_string(&process.transport))
        .transpose()?;
    tx.execute(
        "INSERT INTO occupant (block_lineage, runtime, native_id, instance_id, pid, pid_name,
           agent_pid, own_program, transport, start_position, reported_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (block_lineage) DO UPDATE SET
           start_position = CASE
             WHEN (runtime, native_id, pid) = (excluded.runtime, excluded.native_id, excluded.pid)
               AND instance_id IS excluded.instance_id THEN start_position
             ELSE excluded.start_position END,
           left_fg_changes = CASE
             WHEN (runtime, native_id, pid) = (excluded.runtime, excluded.native_id, excluded.pid)
               AND instance_id IS excluded.instance_id THEN left_fg_changes END,
           previous_pid = CASE
             WHEN (runtime, native_id) != (excluded.runtime, excluded.native_id) THEN NULL
             WHEN instance_id IS excluded.instance_id THEN previous_pid
             WHEN instance_id = (SELECT instance_id FROM block WHERE lineage = ?1) THEN pid END,
           runtime = excluded.runtime, native_id = excluded.native_id,
           instance_id = excluded.instance_id, pid = excluded.pid, pid_name = excluded.pid_name,
           agent_pid = excluded.agent_pid, own_program = excluded.own_program,
           transport = excluded.transport, reported_at = excluded.reported_at",
        params![
            lineage,
            runtime.as_str(),
            report.native_id,
            process.instance,
            process.pid,
            process.name,
            process.agent_pid,
            process.own_program,
            transport,
            i64::try_from(process.start_position)?,
            now,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
