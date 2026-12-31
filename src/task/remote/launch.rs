use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::channel::{Channel, endpoint, read, send};
use super::{Binding, Plan, Request, Route, Server};
use crate::rex::{items, str_at};
use crate::store::{Store, ensure_lineage, now_ms};
use crate::task::caller::Caller;
use crate::task::{Launch, Remote, caller, register, start as local};

pub(in crate::task) fn start(
    dir: &Path,
    id: &str,
    spec: &Launch<'_>,
    remote: &Remote,
) -> Result<Value> {
    check(spec, remote)?;
    let mut store = Store::open(dir)?;
    let mut owner = caller(&store)?;
    local::check_key(&store, &owner, spec.key)?;
    let session = owner.local_session()?;
    let source = Server {
        host: owner
            .host
            .clone()
            .filter(|s| !s.is_empty())
            .context("missing layout host identity")?,
        instance: owner.instance.clone(),
    };
    source.check(store.conn()).context("on this machine")?;
    let local = crate::rex::Cli::from_env()?;
    let (host_id, _, target) = endpoint(&local, &remote.host)?;
    ensure!(
        source.host != target.host && source.instance != target.instance,
        "refusing local fallback"
    );
    let plan = Plan {
        source,
        target,
        task: id.to_owned(),
        operation: id.to_owned(),
        cwd: spec.cwd.to_owned(),
        revision: remote.revision.clone(),
        program: spec.command[0].clone(),
        result_file: spec.result_file.map(Path::to_owned),
    };
    local::reserve(&mut store, &owner, id, spec)?;
    let refused = |reason: String| anyhow!("on `{}`: {reason}", remote.host);
    let mut progress = Progress::Reserved;
    let mut launch = || -> Result<Value> {
        let channel = Channel::open(
            &local,
            &remote.host,
            &remote.session,
            &plan.target,
            &Request::Prepare(plan.clone()),
        )?;
        read::<Result<(), String>>(&channel.io)?.map_err(refused)?;
        progress = Progress::Creating;
        let (block, window) = local::create(
            &mut owner,
            &session,
            id,
            spec,
            json!(["rexume", "remote-worker", plan.operation]),
            Some(&host_id),
        )?;
        progress = Progress::Created(block.clone());
        let ready: Result<Binding, String> =
            read(&channel.io).context("the pane's launcher did not answer")?;
        let binding = ready.map_err(refused)?;
        ensure!(
            binding.plan == plan && !binding.block.is_empty() && !binding.grant_id.is_empty(),
            "wrong remote worker"
        );
        ensure!(owner.local_session()? == session, "owner changed sessions");
        let list = owner
            .rex
            .call("session.list_blocks", &json!({"session_id":session}))?;
        let process = owner.rex.block_method(&session, &block, "process")?;
        let observed = verify_proxy(&list, &process, &block, &binding)?;
        let route = Route {
            host: remote.host.clone(),
            session: remote.session.clone(),
            binding,
        };
        register_proxy(
            &mut store,
            &owner,
            spec,
            &block,
            &route,
            &session,
            (window.as_deref(), observed),
        )?;
        progress = Progress::Registered;
        let grant = send(&channel.io, &(&route.binding, spec.command))
            .and_then(|()| read::<String>(&channel.io));
        ensure!(
            grant.context("remote acceptance unknown")? == plan.operation,
            "wrong receipt"
        );
        Ok(json!({"version":1,"id":id,"worker":block,"remote":super::describe(store.conn(),id)?}))
    };
    let result = launch();
    result.or_else(|error| {
        let scope: Option<String> = store
            .conn()
            .query_row(
                "SELECT scope_id FROM scope_member WHERE task_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        Err(error.context(progress.outcome(id, scope.as_deref())))
    })
}

fn check(spec: &Launch<'_>, remote: &Remote) -> Result<()> {
    ensure!(
        spec.cwd.is_absolute() && spec.cwd.to_str().is_some(),
        "pass an absolute executor directory"
    );
    ensure!(
        matches!(remote.revision.len(), 40 | 64)
            && remote.revision.bytes().all(|b| b.is_ascii_hexdigit()),
        "pass the full Git commit ID as --revision"
    );
    if spec.result_file.is_none() {
        ensure!(
            spec.keep_pane,
            "interactive remote workers require --keep-pane"
        );
        super::executor::check_interactive(spec.command)?;
    }
    Ok(())
}

/// How far a launch got, which decides what its caller may do after a failure. The executor's
/// launcher runs the worker's command only once it has the grant, sent after registration.
#[derive(Debug)]
pub(super) enum Progress {
    Reserved,
    Creating,
    Created(String),
    Registered,
}

impl Progress {
    /// `scope`: the scope that holds the reservation, which stays unfinished until its dismissal.
    pub(super) fn outcome(&self, id: &str, scope: Option<&str>) -> String {
        let retry = match scope {
            Some(scope) => {
                format!("run `rexume task scope dismiss {scope} {id}` and retry with a new --key")
            }
            None => "retry with a new --key".into(),
        };
        match self {
            Self::Reserved => format!("no worker was started; once this is fixed, {retry}"),
            Self::Creating => format!(
                "no worker was started, but a pane for task {id} may be open; close it, then {retry}"
            ),
            Self::Created(block) => format!(
                "no worker was started; close its pane {block} and, once this is fixed, {retry}"
            ),
            Self::Registered => format!(
                "the worker of task {id} may have started; inspect the task and its pane before \
                 starting another"
            ),
        }
    }
}

pub(super) fn verify_proxy<'a>(
    list: &'a Value,
    process: &Value,
    block: &str,
    binding: &Binding,
) -> Result<Option<&'a str>> {
    let proxy = items(list, "/blocks")
        .iter()
        .find(|item| str_at(item, "/block_id") == Some(block))
        .context("remote pane left its session")?;
    ensure!(
        str_at(proxy, "/host_id") == Some(binding.plan.target.host.as_str()),
        "wrong proxy host"
    );
    ensure!(
        binding.pid > 0 && process["foreground"]["pid"].as_i64() == Some(binding.pid),
        "remote launch process no longer in the foreground"
    );
    Ok(str_at(proxy, "/window_id"))
}

fn register_proxy(
    store: &mut Store,
    owner: &Caller,
    spec: &Launch<'_>,
    block: &str,
    route: &Route,
    session: &str,
    windows: (Option<&str>, Option<&str>),
) -> Result<()> {
    let plan = &route.binding.plan;
    let tx = store.write()?;
    plan.source.check(&tx)?;
    register::refuse_stopped(&tx, &owner.instance, owner.asked_at)?;
    let current: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_host
          WHERE block_lineage=?1 AND runtime=?2 AND caller_id=?3)",
        params![owner.lineage, owner.runtime.as_str(), owner.native_id],
        |r| r.get(0),
    )?;
    ensure!(current, "owner changed conversations");
    let worker = ensure_lineage(&tx, &owner.instance, block)?;
    ensure!(worker != owner.lineage, "worker cannot be its owner");
    register::worker::refuse_taken(&tx, &worker, block)?;
    let now = now_ms();
    register::worker::insert(
        &tx,
        owner,
        &plan.task,
        now,
        &spec.task(block),
        register::worker::Pane {
            lineage: &worker,
            session,
            windows,
            foreground: None,
            child: None,
            worktree: None,
            worktree_note: Some("remote working tree".into()),
        },
    )?;
    register::insert_round(&tx, &plan.task, 1, now)?;
    tx.execute(
        "INSERT INTO remote_task(task_id,route) VALUES (?1,?2)",
        params![plan.task, serde_json::to_string(route)?],
    )?;
    Ok(tx.commit()?)
}
