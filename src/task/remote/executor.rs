use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::channel::{deadline, read, send};
use super::{Action, Binding, End, Event, Plan, Request, Server, VERSION, observe, receipt};
use crate::rex::Cli;
use crate::runtime::control::{Control, Operation, State};
use crate::store::{Store, default_dir};
use crate::task::evidence;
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
    let binding = match preflight(&mut store, plan) {
        Ok(binding) => binding,
        Err(error) => {
            send(&io, &Err::<Binding, _>(format!("{error:#}")))?;
            return Err(error);
        }
    };
    let command = authorize(&mut store, &io, &binding)?;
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
        return receipt::record(&mut store, operation, &Event::Finished(result));
    }
    let error = program.exec();
    receipt::record(
        &mut store,
        operation,
        &Event::Finished(End::Failed(format!("remote exec failed: {error}"))),
    )?;
    Err(error.into())
}

pub(super) fn authorize(
    store: &mut Store,
    io: &UnixStream,
    binding: &Binding,
) -> Result<Vec<String>> {
    let mut grant = || -> Result<Vec<String>> {
        send(io, &Ok::<_, String>(binding))?;
        let (grant, command): (Binding, Vec<String>) = read(io)?;
        ensure!(
            *binding == grant && command.first() == Some(&binding.plan.program),
            "wrong command"
        );
        check_directory(&binding.plan)?;
        check_process(binding)?;
        if binding.plan.result_file.is_none() {
            install::check_followed(store.dir(), &command)?;
            check_interactive(&command)?;
        }
        let tx = store.write()?;
        receipt::accept(&tx, binding)?;
        tx.commit()?;
        Ok(command)
    };
    let command = grant();
    if let Err(error) = &command {
        receipt::record(
            store,
            &binding.plan.operation,
            &Event::Refused(format!("remote launch refused: {error:#}")),
        )?;
    }
    command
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

fn preflight(store: &mut Store, plan: Plan) -> Result<Binding> {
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
    let tx = store.write()?;
    receipt::reserve(&tx, &binding)?;
    tx.commit()?;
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

pub(super) const RESULT_FILE_HINT: &str = "for --result-file, run `pwd -P` in an existing \
    directory on the executor and append an unused filename to the physical path";

pub(super) fn canonical_result_parent(path: &Path) -> Result<bool> {
    let parent = path.parent().context("invalid result path")?;
    Ok(path.is_absolute() && parent.canonicalize()? == parent)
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
        ensure!(
            canonical_result_parent(path)?
                && matches!(path.symlink_metadata(),Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            RESULT_FILE_HINT
        );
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
