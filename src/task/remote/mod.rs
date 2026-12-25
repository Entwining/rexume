//! The layout host owns the task and its notices. Only the executor reads the worker's
//! record, result file or control directory. The two Rex block IDs need not agree.
mod channel;
mod collect;
mod control;
mod executor;
mod launch;
mod observe;
mod receipt;
mod receiver;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::rex::{Cli, require_str};
use crate::runtime::{InputRequest, Resolution};
use crate::store::Store;

pub(super) use collect::Streams;
pub(super) use control::{answer, cancel};
pub(crate) use executor::worker;
pub(super) use launch::start;
pub(super) use observe::Observers;
pub(crate) use receiver::listen;

const READY: Duration = Duration::from_secs(30);
const VERSION: &str = concat!("remote-2/", env!("CARGO_PKG_VERSION"));
pub(super) const ACTIVE: &str = "ended_at IS NULL";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Server {
    host: String,
    instance: String,
}

impl Server {
    fn read(cli: &Cli) -> Result<Self> {
        let status = cli.call("server.status", &json!({}))?;
        let host = require_str(&status, "/host_id")?;
        let instance = require_str(&status, "/instance_id")?;
        ensure!(
            !host.is_empty() && !instance.is_empty(),
            "missing Rex identity"
        );
        Ok(Self { host, instance })
    }

    fn check(&self, conn: &Connection) -> Result<()> {
        let current: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM epoch WHERE id = (SELECT MAX(id) FROM epoch)
             AND host_id = ?1 AND instance_id = ?2 AND ended_at IS NULL AND daemon_version = ?3)",
            (&self.host, &self.instance, env!("CARGO_PKG_VERSION")),
            |row| row.get(0),
        )?;
        ensure!(
            current,
            "no Rexume {} daemon follows the Rex server; `rexume install` starts it",
            env!("CARGO_PKG_VERSION")
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Plan {
    task: String,
    operation: String,
    source: Server,
    target: Server,
    cwd: PathBuf,
    revision: String,
    program: String,
    result_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Binding {
    // Minted on the executor, never in the terminal command or task output.
    grant_id: String,
    plan: Plan,
    block: String,
    pid: i64,
    start_key: i64,
}

#[derive(Serialize, Deserialize)]
struct Route {
    host: String,
    session: String,
    binding: Binding,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Prepare(Plan),
    Gate(String),
    Follow {
        binding: Binding,
        after: i64,
    },
    Control {
        binding: Binding,
        native_id: String,
        action: Action,
        timeout: Duration,
    },
}

#[derive(Serialize, Deserialize)]
struct Action {
    command: Command,
    lookup: bool,
}

#[derive(Serialize, Deserialize)]
enum Command {
    Cancel(String),
    Answer(String, String),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
enum Event {
    Accepted,
    Refused(String),
    Native(Box<Observation>),
    Finished(End),
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
struct Observation {
    /// `None` while the agent has not reported its conversation, as at a dialog it starts with.
    native_id: Option<String>,
    turn: Option<String>,
    request: Option<InputRequest>,
    blocked: Option<Blocked>,
    resolutions: Vec<Resolution>,
    end: Option<End>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Blocked {
    kind: Option<String>,
    message: Option<String>,
    at: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
enum End {
    Completed { reference: String, text: String },
    Failed(String),
    Cancelled,
}

impl Event {
    fn first(&self) -> bool {
        matches!(self, Self::Accepted | Self::Refused(_))
    }

    fn terminal(&self) -> bool {
        match self {
            Self::Accepted => false,
            Self::Native(worker) => worker.end.is_some(),
            Self::Refused(_) | Self::Finished(_) => true,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    operation: String,
    sequence: i64,
    event: Event,
}

fn route(conn: &Connection, id: &str) -> Result<Option<Route>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT route FROM remote_task WHERE task_id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
}

pub(super) fn describe(conn: &Connection, id: &str) -> Result<Option<Value>> {
    let mut query = conn.prepare_cached(
        "SELECT route, cursor, note, native_id, turn FROM remote_task WHERE task_id = ?1",
    )?;
    let mut rows = query.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let route: Route = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
    let binding = route.binding;
    let cursor: i64 = row.get(1)?;
    let note: Option<String> = row.get(2)?;
    let native_id: Option<String> = row.get(3)?;
    let turn: Option<String> = row.get(4)?;
    Ok(Some(json!({
        "host":route.host,"host_id":binding.plan.target.host,"instance_id":binding.plan.target.instance,
        "block":binding.block,"pid":binding.pid,"start_key":binding.start_key,"cwd":binding.plan.cwd,
        "channel_session":route.session,
        "revision":binding.plan.revision,"program":binding.plan.program,"result_file":binding.plan.result_file,
        "operation":binding.plan.operation,"cursor":cursor,"note":note,"native_id":native_id,"turn":turn,
        "single_round":true
    })))
}

pub(crate) fn resume(
    dir: &std::path::Path,
    id: &str,
    channel_session: Option<&str>,
) -> Result<Value> {
    let mut store = Store::open(dir)?;
    super::owned(store.conn(), id, &super::caller(&store)?)?;
    let tx = store.write()?;
    let mut route = route(&tx, id)?.context("task is local")?;
    if let Some(session) = channel_session {
        channel::check_session(session)?;
        route.session = session.to_owned();
    }
    let changed = tx.execute(
        &format!(
            "UPDATE remote_task SET note=NULL,route=?2 WHERE task_id=?1 AND note IS NOT NULL
          AND EXISTS (SELECT 1 FROM task_round r WHERE r.task_id=?1 AND {})",
            super::OPEN
        ),
        (id, serde_json::to_string(&route)?),
    )?;
    ensure!(changed == 1, "task has no disconnected open remote round");
    tx.commit()?;
    Ok(json!({"version":1,"id":id,"remote":describe(store.conn(),id)?}))
}

pub(super) fn local_only(conn: &Connection, id: &str) -> Result<()> {
    ensure!(
        route(conn, id)?.is_none(),
        "remote tasks collect one result and do not transfer control"
    );
    Ok(())
}
