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

mod parse;
pub use parse::{Report, Role, parse};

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

/// How a message or a control reaches the process that reports: Claude Code's socket, whether its
/// plugin can put a line there into the running turn, and the controls its integration handles. One
/// loaded before an upgrade may name neither.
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
    let prior: Option<(bool, bool, bool, bool)> = tx
        .query_row(
            "SELECT reported_at > ?2,
               (instance_id IS NULL OR instance_id = ?3) AND pid = ?4
                 AND (pid_start IS NULL OR ?5 IS NULL OR pid_start = ?5)
                 AND agent_pid IS ?6 AND (agent_start IS NULL OR ?7 IS NULL OR agent_start = ?7),
               pid_name IS NULL OR pid_name IS ?8,
               instance_id IS ?3 AND runtime = ?9 AND native_id = ?10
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
                runtime.as_str(),
                report.native_id
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let mut same = false;
    if let Some((stale, execution, name, conversation)) = prior {
        if report.role == Role::Unmarked && execution && name {
            return Ok(());
        }
        same = execution && conversation;
        if !same {
            crate::task::occupant_changed(tx, lineage, &process.instance, now)?;
        }
        if stale {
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
    }
    save(tx, lineage, runtime, report, process, same)
}

fn save(
    tx: &Transaction,
    lineage: &str,
    runtime: Runtime,
    report: &Report,
    process: &Process,
    same: bool,
) -> Result<()> {
    let now = process.observed_at;
    // A new server can accept reports before the daemon notices the old one's end.
    tx.execute(
        "UPDATE block SET reopened_elsewhere = 1
         WHERE instance_id != ?1 AND reopened_elsewhere = 0 AND lineage IN (
             SELECT block_lineage FROM occupant WHERE runtime = ?2 AND native_id = ?3
               AND block_lineage != ?4 AND reported_at <= ?5)",
        params![
            process.instance,
            runtime.as_str(),
            report.native_id,
            lineage,
            now
        ],
    )?;
    // The update patches with the report's own settings: `excluded.settings` is the inserted
    // value, which no longer holds the `null`s that remove a key.
    tx.execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, settings, reported_at)
           VALUES (?1, ?2, ?3, ?4, json_patch('{}', ?5), ?6)
         ON CONFLICT (runtime, native_id) DO UPDATE SET
           transcript = COALESCE(excluded.transcript, transcript), resumable = excluded.resumable,
           settings = json_patch(settings, ?5), reported_at = excluded.reported_at
         WHERE reported_at <= excluded.reported_at",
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
           agent_pid, own_program, transport, start_position, reported_at, pid_start, agent_start,
           binding_id, bound_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?11)
         ON CONFLICT (block_lineage) DO UPDATE SET
           start_position = CASE WHEN ?15 THEN start_position ELSE excluded.start_position END,
           left_fg_changes = CASE WHEN ?15 THEN left_fg_changes END,
           binding_id = CASE WHEN ?15 AND pid_start IS excluded.pid_start
             AND agent_start IS excluded.agent_start THEN COALESCE(binding_id, excluded.binding_id)
             ELSE excluded.binding_id END,
           bound_at = CASE WHEN ?15 THEN COALESCE(bound_at, reported_at) ELSE excluded.bound_at END,
           pid_start = excluded.pid_start, agent_start = excluded.agent_start,
           previous_pid = CASE
             WHEN (runtime, native_id) != (excluded.runtime, excluded.native_id) THEN NULL
             WHEN ?15 THEN previous_pid
             WHEN instance_id != excluded.instance_id AND EXISTS (
               SELECT 1 FROM block WHERE lineage = ?1 AND block.instance_id = occupant.instance_id
                 AND (fg_start IS NULL OR pid_start IS NULL OR fg_start = pid_start)) THEN pid END,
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
            process.pid_start,
            process.agent_start,
            new_id(),
            same,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
