use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Map;

use crate::event::Queue;
use crate::report::{self, Process, Report, Role};
use crate::restore::{self, Plan, Start};
use crate::runtime::Runtime;
use crate::store::{Store, bind_live, now_ms};

#[cfg(target_os = "macos")]
const FALLBACK_SHELL: &str = "/bin/zsh";
#[cfg(target_os = "linux")]
const FALLBACK_SHELL: &str = "/bin/sh";

pub fn run(state_dir: &Path, id: &str) -> u8 {
    let (started, plan) = match claim_here(state_dir, id) {
        Ok(claimed) => claimed,
        Err(e) => {
            eprintln!("rexume: {e:#}");
            return 1;
        }
    };
    if !started.runs_conversation() {
        eprintln!("rexume: the conversation was opened in another pane; it stays there");
        return 0;
    }
    if started == Start::Continue {
        eprintln!(
            "rexume: {}; reopening the conversation with one prompt to continue",
            plan.reason
        );
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| FALLBACK_SHELL.to_owned());
    let error = agent(&shell, &plan, started);
    eprintln!("rexume: failed to start `{shell}`: {error}");
    1
}

fn agent(shell: &str, plan: &Plan, started: Start) -> std::io::Error {
    let prompt = plan
        .prompt
        .as_deref()
        .filter(|_| started == Start::Continue);
    let command = match command_line(plan, prompt) {
        Ok(command) => command,
        Err(e) => return std::io::Error::other(e.to_string()),
    };
    Command::new(shell).args(["-i", "-c", &command]).exec()
}

/// Assignments before the command rather than `env`, which would skip the user's alias or
/// function of the program's name.
fn command_line(plan: &Plan, prompt: Option<&str>) -> Result<String, shlex::QuoteError> {
    let mut line = String::new();
    for (name, value) in &plan.env {
        line += &format!("{name}={} ", shlex::try_quote(value)?);
    }
    line += &shlex::try_join(plan.argv.iter().map(String::as_str).chain(prompt))?;
    Ok(line)
}

fn claim_here(state_dir: &Path, id: &str) -> Result<(Start, Plan)> {
    let block = std::env::var("REX_BLOCK").context("REX_BLOCK is not set")?;
    let mut store = Store::open(state_dir)?;
    claim(&mut store, id, &block, std::process::id())
}

fn claim(store: &mut Store, id: &str, block: &str, pid: u32) -> Result<(Start, Plan)> {
    if let Some(claimed) = try_claim(store, id, block, pid)? {
        return Ok(claimed);
    }
    // Rex can hide the pane between typing the line and the shell running it.
    // Keep this gate until Undo or closure. The write lock in try_claim settles
    // the WAL after installing the watch and after every wake.
    let mut queue = Queue::new()?;
    ensure!(
        queue.file(&store.dir().join("state.db-wal"), 1)?,
        "no restore log"
    );
    loop {
        if let Some(claimed) = try_claim(store, id, block, pid)? {
            return Ok(claimed);
        }
        ensure!(
            !queue.wait(None)?.iter().any(|f| f.gone),
            "restore log removed"
        );
    }
}

fn try_claim(store: &mut Store, id: &str, block: &str, pid: u32) -> Result<Option<(Start, Plan)>> {
    type Row = (String, String, String, String, String, String);
    let (start, runtime, plan, instance, lineage, native_id): Row = store
        .conn()
        .query_row(
            "SELECT start, runtime, plan, instance_id, block_lineage, native_id FROM restore
             WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .with_context(|| format!("failed to read restore {id}"))?
        .with_context(|| format!("no restore {id}"))?;
    let runtime: Runtime = runtime.parse()?;
    let start: Start = start.parse()?;
    let mut plan: Plan = serde_json::from_str(&plan)?;
    let mut started = start;
    let record = runtime.record(store.dir(), &native_id, plan.transcript.as_deref());
    let state_dir = store.dir().to_owned();
    let conversation = native_id.clone();
    let withheld = || {
        plan.continuation_withheld(runtime, &state_dir, &conversation, record.as_deref())
            .is_some()
    };
    let start_position = match &record {
        Some(path) => report::record_length(path)?,
        None => 0,
    };
    let pid_start = crate::proc::start_key(i64::from(pid));
    let tx = store.write()?;
    if restore::opened_elsewhere(&tx, id)? {
        started = Start::Shell;
    }
    let claimed = tx.execute(
        "UPDATE restore SET state = 'claimed', claimed_at = ?1, started = ?2, pid = ?3, note = NULL
         WHERE id = ?4 AND state IN ('typed', 'unknown')
           AND EXISTS (SELECT 1 FROM block WHERE lineage = restore.block_lineage
                       AND missing_since IS NULL)",
        params![now_ms(), started.as_str(), pid, id],
    )?;
    if claimed == 0 {
        let hidden: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM restore r JOIN block b ON b.lineage = r.block_lineage
             WHERE r.id = ?1 AND r.state IN ('typed', 'unknown') AND b.missing_since IS NOT NULL)",
            [id],
            |row| row.get(0),
        )?;
        if hidden {
            return Ok(None);
        }
        drop(tx);
        if started == Start::Continue && withheld() {
            started = Start::Agent;
        }
        return Err(refusal(store.conn(), id, &plan, started)?);
    }
    bind_live(&tx, &instance, block, &lineage)?;
    if started.runs_conversation() {
        occupy(
            &tx,
            &lineage,
            &instance,
            (runtime, native_id),
            &plan,
            (pid, pid_start),
            start_position,
        )?;
    }
    tx.commit()?;
    // After the claim, which can wait for another writer, so that nothing but the conversation's
    // start follows what the files show.
    if started == Start::Continue && withheld() {
        started = Start::Agent;
        // The claim is taken, so the conversation reopens even when this cannot be saved.
        if let Err(e) = record_started(store, id, started) {
            eprintln!("rexume: failed to record that restore {id} sends no prompt: {e:#}");
        }
    }
    if started == Start::Continue {
        plan.argv
            .extend(runtime.continuation_flag().map(str::to_owned));
    }
    Ok(Some((started, plan)))
}

fn record_started(store: &mut Store, id: &str, started: Start) -> Result<()> {
    let tx = store.write()?;
    tx.execute(
        "UPDATE restore SET started = ?1 WHERE id = ?2",
        params![started.as_str(), id],
    )?;
    Ok(tx.commit()?)
}

/// A claim does not show that the conversation's command ran, and Rexume cannot tell one that
/// failed from a conversation quit before it reported, as Codex's is before its first turn: the
/// gate never starts it again, and gives the command without the prompt, which may have reached
/// the conversation already.
fn refusal(conn: &Connection, id: &str, plan: &Plan, started: Start) -> Result<anyhow::Error> {
    let state: String = conn.query_row(
        "SELECT state FROM restore WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    if state != "claimed" {
        return Ok(anyhow!("restore {id} is {state}; its gate starts nothing"));
    }
    if started == Start::Shell {
        return Ok(anyhow!(
            "restore {id} was claimed already, and its conversation reported from another pane; \
             look there before starting it again"
        ));
    }
    let mut message = format!(
        "restore {id} was claimed already, and a restore starts its conversation only once; \
         unless the conversation runs in another pane, reopen it yourself with:\n  {}",
        command_line(plan, None)?
    );
    if started == Start::Continue {
        message += "\nthe conversation's record shows nothing after the turn the server's end cut \
                    off; once it reopens, ask it to continue if that turn did not go on, or for a task's \
                    worker, tell its owner";
    }
    Ok(anyhow!(message))
}

/// Recorded at the claim: Codex runs a resumed conversation's session-start hook only when its
/// first turn starts, and until then requests and notices would wait for input nobody gives.
fn occupy(
    tx: &Transaction,
    lineage: &str,
    instance: &str,
    (runtime, native_id): (Runtime, String),
    plan: &Plan,
    (pid, pid_start): (u32, Option<i64>),
    start_position: u64,
) -> Result<()> {
    let report = Report {
        native_id,
        role: Role::Own,
        transcript: plan.transcript.clone(),
        resumable: true,
        settings: Map::new(),
        record_length: None,
    };
    let process = Process {
        transport: Map::new(),
        instance: instance.to_owned(),
        observed_at: now_ms(),
        pid: i64::from(pid),
        pid_start,
        agent_pid: None,
        agent_start: None,
        name: None,
        own_program: false,
        start_position,
    };
    report::record(tx, lineage, runtime, &report, &process)
}

#[cfg(test)]
mod tests;
