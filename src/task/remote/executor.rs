use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, params};

use super::channel::{deadline, read, send};
use super::{Action, Binding, End, Event, Plan, Request, Server, VERSION, observe};
use crate::rex::Cli;
use crate::runtime::control::{Control, Operation, State};
use crate::store::{Store, default_dir, ensure_lineage, now_ms};
use crate::task::{evidence, register};
use crate::{git, install, proc};

pub(crate) fn worker(operation: &str) -> Result<()> {
    let dir = default_dir()?;
    let io = UnixStream::connect(dir.join("remote.sock"))?;
    deadline(&io)?;
    let (version, server): (String, Server) = read(&io)?;
    ensure!(version == VERSION, "incompatible executor daemon");
    send(&io, &Request::Gate(operation.into()))?;
    let plan: Plan = read(&io)?;
    ensure!(
        plan.operation == operation && plan.target == server,
        "wrong launch operation"
    );
    let mut store = Store::open(&dir)?;
    let ready = preflight(&store, plan).map_err(|e| format!("{e:#}"));
    send(&io, &ready)?;
    let binding = ready.map_err(anyhow::Error::msg)?;
    let (grant, command): (Binding, Vec<String>) = read(&io)?;
    ensure!(
        binding == grant && command.first() == Some(&binding.plan.program),
        "wrong command"
    );
    check_directory(&binding.plan)?;
    check_process(&binding)?;
    if binding.plan.result_file.is_none() {
        install::check_followed(&dir, &command)?;
        check_interactive(&command)?;
    }
    let tx = store.write()?;
    claim(&tx, &binding)?;
    tx.commit()?;
    // Losing the acknowledgement cannot withdraw a committed launch.
    let _ = send(&io, &operation);
    drop(io);
    let mut program = Command::new(&command[0]);
    program.args(&command[1..]);
    if let Some(path) = &binding.plan.result_file {
        let result = match program.status() {
            Ok(status) if status.success() => {
                match evidence::read_result(path.to_str().context("invalid result path")?) {
                    Ok(text) => End::Completed {
                        reference: path.display().to_string(),
                        text,
                    },
                    Err(note) => End::Failed(note),
                }
            }
            Ok(status) => End::Failed(format!("remote worker {status}")),
            Err(error) => End::Failed(format!("remote exec failed: {error}")),
        };
        return record(&mut store, operation, &Event::Finished(result));
    }
    let error = program.exec();
    record(
        &mut store,
        operation,
        &Event::Finished(End::Failed(format!("remote exec failed: {error}"))),
    )?;
    Err(error.into())
}

pub(super) fn check_interactive(argv: &[String]) -> Result<()> {
    let mut flags = argv
        .iter()
        .skip(1)
        .take_while(|arg| arg.as_str() != "--")
        .map(|arg| arg.split_once('=').map_or(arg.as_str(), |(key, _)| key));
    let supported = match argv.first().map(String::as_str) {
        Some("agy") => {
            crate::runtime::agy::launch_flags(argv).is_some()
                && !flags.any(|arg| {
                    arg.starts_with('-')
                        && matches!(
                            arg.trim_start_matches('-'),
                            "r" | "resume" | "c" | "continue" | "conversation"
                        )
                })
        }
        Some("pi" | "omp") => !flags.any(|arg| {
            matches!(
                arg,
                "-ne"
                    | "--no-extensions"
                    | "-p"
                    | "--print"
                    | "--mode"
                    | "--profile"
                    | "--no-session"
                    | "--session"
                    | "-r"
                    | "--resume"
                    | "-c"
                    | "--continue"
            )
        }),
        _ => false,
    };
    ensure!(
        supported,
        "use a new interactive pi, omp or agy directly with its integration, or use --result-file"
    );
    Ok(())
}

fn preflight(store: &Store, plan: Plan) -> Result<Binding> {
    plan.target.check(store.conn())?;
    check_directory(&plan)?;
    which::which(&plan.program).context("worker program not installed on executor")?;
    if plan.result_file.is_none() {
        install::check_followed(store.dir(), std::slice::from_ref(&plan.program))?;
        install::check_remote(&plan.program)?;
    }
    let pid = i64::from(std::process::id());
    let binding = Binding {
        grant_id: crate::store::new_id(),
        plan,
        block: std::env::var("REX_BLOCK")?,
        pid,
        start_key: proc::start_key(pid).context("cannot verify launcher start time")?,
    };
    check_process(&binding)?;
    Ok(binding)
}

fn check_process(binding: &Binding) -> Result<()> {
    let cli = Cli::from_env()?;
    ensure!(
        Server::read(&cli)? == binding.plan.target,
        "wrong executor instance"
    );
    let process = cli.block_method(&binding.block, "process")?;
    ensure!(
        process["foreground"]["pid"].as_i64() == Some(binding.pid),
        "wrong worker process"
    );
    Ok(())
}

fn check_directory(plan: &Plan) -> Result<()> {
    let cwd = std::env::current_dir()?;
    ensure!(
        cwd == plan.cwd && git::worktree(&cwd)? == cwd,
        "expected the requested Git worktree root"
    );
    ensure!(
        git::revision(&cwd)? == plan.revision,
        "wrong Git revision on executor"
    );
    if let Some(path) = &plan.result_file {
        let parent = path.parent().context("invalid result path")?;
        ensure!(
            path.is_absolute()
                && parent.canonicalize()? == parent
                && matches!(path.symlink_metadata(),Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "use an unused absolute result file in an existing executor directory"
        );
    }
    Ok(())
}

pub(super) fn claim(tx: &Transaction, binding: &Binding) -> Result<()> {
    let plan = &binding.plan;
    plan.target.check(tx)?;
    let lineage = ensure_lineage(tx, &plan.target.instance, &binding.block)?;
    register::worker::refuse_taken(tx, &lineage, &binding.block)?;
    register::worker::refuse_shared_result(tx, plan.result_file.as_deref())?;
    tx.execute(
        "INSERT INTO remote_execution(operation,task_id,lineage,binding,file)
        VALUES(?1,?2,?3,?4,?5)",
        params![
            plan.operation,
            plan.task,
            lineage,
            serde_json::to_string(binding)?,
            plan.result_file.as_ref().map(|p| p.to_string_lossy())
        ],
    )?;
    append(tx, &plan.operation, &Event::Accepted)
}

pub(super) fn record(store: &mut Store, operation: &str, event: &Event) -> Result<()> {
    let tx = store.write()?;
    append(&tx, operation, event)?;
    Ok(tx.commit()?)
}

fn append(tx: &Transaction, operation: &str, event: &Event) -> Result<()> {
    let changed = tx.execute(
        "INSERT INTO remote_receipt(operation,sequence,event)
        SELECT ?1, COALESCE((SELECT MAX(sequence) FROM remote_receipt WHERE operation=?1),0)+1, ?2
        FROM remote_execution WHERE operation=?1 AND ended_at IS NULL",
        params![operation, serde_json::to_string(event)?],
    )?;
    if changed == 0 {
        return Ok(());
    }
    if event.terminal() {
        tx.execute(
            "UPDATE remote_execution SET ended_at=?2 WHERE operation=?1",
            params![operation, now_ms()],
        )?;
    }
    Ok(())
}

pub(super) fn control(
    store: &Store,
    binding: &Binding,
    native_id: &str,
    action: Action,
    timeout: Duration,
) -> Result<State> {
    let control = match &action.command {
        super::Command::Cancel(turn) => Control::Cancel { turn },
        super::Command::Answer(request, option) => Control::Answer { request, option },
    };
    ensure!(
        super::control::reported(store, &binding.plan.operation, native_id, control)?,
        "no such control in this worker's receipts"
    );
    let op = Operation::new(
        binding.plan.program.parse()?,
        store.dir(),
        native_id,
        &control,
    )
    .context("invalid remote control reference")?;
    let until = Instant::now() + timeout.min(super::READY / 2);
    if op.look()?.is_some() {
        return crate::task::control::settle(&op, until);
    }
    if action.lookup {
        return Ok(State::Unknown);
    }
    let Some(worker) = observe::native(store, binding)?.filter(|w| w.present) else {
        return Ok(State::closed("not_running"));
    };
    ensure!(
        native_id == worker.native_id,
        "executor conversation changed"
    );
    if !worker.controls.iter().any(|c| c == control.name()) {
        return Ok(State::Unsupported {
            reason: "control not declared by the executor integration".into(),
        });
    }
    let mut tracker = worker.tracker();
    tracker.update()?;
    ensure!(
        !tracker.replaced() && tracker.chosen().is_none(),
        "executor turn ended"
    );
    ensure!(
        super::control::matches(
            control,
            tracker.open_turn().as_deref(),
            tracker.pending_request()
        ),
        "request or turn not available"
    );
    binding.plan.target.check(store.conn())?;
    ensure!(observe::same_process(binding), "executor process changed");
    ensure!(
        observe::native(store, binding)?.is_some_and(|w| w.present && w.native_id == native_id),
        "worker left its pane"
    );
    op.intend(Some(&binding.block))?;
    crate::task::control::settle(&op, until)
}
