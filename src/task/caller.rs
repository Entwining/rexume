use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::rex::{Cli, Instance, Rex, items, str_at};
use crate::runtime::Runtime;
use crate::store::{Store, lineage_of};

pub(super) struct Caller {
    pub(super) rex: Rex,
    pub(super) instance: String,
    pub(super) asked_at: i64,
    pub(super) host: Option<String>,
    pub(super) block: String,
    pub(super) lineage: String,
    pub(super) runtime: Runtime,
    pub(super) native_id: String,
}

/// A sandbox can hide the process tree. Match the agent's IDs against the pane's reports.
pub(super) fn caller(store: &Store) -> Result<Caller> {
    let block = std::env::var_os("REX_BLOCK")
        .context("REX_BLOCK is not set; run this from the orchestrator's own Rex pane")?
        .to_string_lossy()
        .into_owned();
    let rex = Cli::from_env()?;
    let asked_at = crate::store::now_ms();
    let Instance { id: instance, host } = rex.instance(store.dir())?;
    let conn = store.conn();
    let unrecorded = || format!("no conversation recorded for pane {block}");
    let lineage = lineage_of(conn, &instance, &block)?.with_context(unrecorded)?;
    let opencode = std::env::var("OPENCODE_SESSION_ID").ok();
    let (runtime, mut native_id) =
        conversation(conn, &lineage, opencode)?.with_context(unrecorded)?;
    if runtime == Runtime::Codex {
        native_id = std::env::var("CODEX_THREAD_ID")
            .context("run task commands from Codex with CODEX_THREAD_ID set")?;
        // Older clients set only the thread. A subagent can share its parent's session.
        if std::env::var_os("CODEX_SESSION_ID").is_some_and(|id| id != native_id.as_str()) {
            bail!("CODEX_THREAD_ID and CODEX_SESSION_ID name different conversations");
        }
        codex_thread(conn, &instance, &lineage, &native_id, || {
            let process = rex.block_method(&block, "process")?;
            Ok(process.pointer("/foreground/pid").and_then(Value::as_i64))
        })?;
    }
    Ok(Caller {
        rex: Rex::Cli(rex),
        instance,
        asked_at,
        host,
        block,
        lineage,
        runtime,
        native_id,
    })
}

/// The conversation that `rexume acp` runs is the caller whichever agent runs the command: that
/// agent's own session was never reported.
fn conversation(
    conn: &Connection,
    lineage: &str,
    opencode: Option<String>,
) -> Result<Option<(Runtime, String)>> {
    let occupant: Option<(Runtime, String)> = conn
        .query_row(
            "SELECT runtime, native_id FROM occupant WHERE block_lineage = ?1",
            params![lineage],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match opencode {
        Some(session) if !matches!(occupant, Some((Runtime::Acp, _))) => {
            Ok(Some((Runtime::OpenCode, recorded_session(conn, session)?)))
        }
        _ => Ok(occupant),
    }
}

fn codex_thread(
    conn: &Connection,
    instance: &str,
    lineage: &str,
    thread: &str,
    foreground: impl FnOnce() -> Result<Option<i64>>,
) -> Result<()> {
    let missing = "no current report for this Codex thread in this pane";
    let (pid, current): (i64, bool) = conn
        .query_row(
            "SELECT h.pid, b.lineage IS NULL OR b.fg_pid IS h.pid
             FROM task_host h LEFT JOIN block b ON b.lineage = h.block_lineage
               AND b.instance_id = h.instance_id
             WHERE h.runtime = 'codex' AND h.caller_id = ?1 AND h.instance_id = ?2
               AND h.block_lineage = ?3 AND b.missing_since IS NULL
               AND (b.fg_pid IS NOT h.pid OR b.fg_start IS NULL OR h.pid_start IS NULL
                 OR b.fg_start = h.pid_start)",
            params![thread, instance, lineage],
            |row| row.try_into(),
        )
        .optional()?
        .context(missing)?;
    // The hook can see Codex before the daemon sees it replace the shell.
    ensure!(current || foreground()? == Some(pid), missing);
    Ok(())
}

impl Caller {
    pub(super) fn local_pane(&mut self, block: &str) -> Result<(Value, Option<String>)> {
        if let Rex::Cli(cli) = &self.rex
            && block.starts_with("block:")
        {
            let list = cli.call_in(Some(block), "session.list_blocks", &json!({}))?;
            let window = on_host(&list, block, self.host.as_deref())?;
            return Ok((cli.block_method(block, "process")?, window));
        }
        let (session, window) = self.placement(Some(block))?;
        Ok((self.rex.block_method(&session, block, "process")?, window))
    }

    pub(super) fn local_session(&mut self) -> Result<String> {
        self.placement(None).map(|(session, _)| session)
    }

    fn placement(&mut self, block: Option<&str>) -> Result<(String, Option<String>)> {
        let block = block.unwrap_or(&self.block);
        let session = self
            .rex
            .block_session(block)?
            .with_context(|| format!("pane {block} is not on the server"))?;
        let list = self
            .rex
            .call("session.list_blocks", &json!({ "session_id": session }))?;
        Ok((session, on_host(&list, block, self.host.as_deref())?))
    }
}

fn on_host(list: &Value, worker: &str, host: Option<&str>) -> Result<Option<String>> {
    let block = items(list, "/blocks")
        .iter()
        .find(|b| str_at(b, "/block_id") == Some(worker))
        .with_context(|| format!("pane {worker} is not on the server"))?;
    if str_at(block, "/host_id") != host {
        bail!(
            "pane {worker} runs on another machine than this Rex server, and a task follows only a worker on this machine"
        );
    }
    Ok(str_at(block, "/window_id").map(str::to_owned))
}

pub(super) fn owned(conn: &Connection, id: &str, caller: &Caller) -> Result<()> {
    let (runtime, native_id, frozen): (Runtime, String, bool) = conn
        .query_row(
            "SELECT owner_runtime, owner_native_id, EXISTS (SELECT 1 FROM frozen_task WHERE task_id = ?1)
             FROM task WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .with_context(|| format!("no task {id}"))?;
    if runtime != caller.runtime || native_id != caller.native_id {
        bail!("task {id} belongs to another conversation");
    }
    if frozen {
        bail!("task {id} is frozen for scope handoff");
    }
    Ok(())
}

/// OpenCode's service goes on running every session a TUI showed, after the TUI moved on or
/// exited, so the session that runs a command, which OpenCode's shell tool names in
/// `OPENCODE_SESSION_ID`, may not be the pane's conversation. Only a recorded session can own a
/// task; a subagent's never is.
fn recorded_session(conn: &Connection, session: String) -> Result<String> {
    let recorded = conn
        .query_row(
            "SELECT 1 FROM conversation WHERE runtime = 'opencode' AND native_id = ?1",
            params![session],
            |_| Ok(()),
        )
        .optional()?;
    if recorded.is_none() {
        bail!(
            "no conversation recorded for OpenCode session {session}; run task commands from a session a Rex pane shows"
        );
    }
    Ok(session)
}

#[cfg(test)]
mod tests;
