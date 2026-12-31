use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Subcommand;
use clap::builder::NonEmptyStringValueParser;
use serde_json::Value;

use crate::task;

const BLOCKED: u8 = 3;
/// The status coreutils `timeout` exits with when its time runs out.
const TIMED_OUT: u8 = 124;

pub(super) const EXAMPLES: &str = "\
Examples:
  rexume task start --key parser-1 --title review --interactive -- claude 'Review the parser'
  rexume task add --worker \"$WORKER_BLOCK\" --title 'review the parser'
  rexume task add --worker \"$WORKER_BLOCK\" --title 'run the suite' --result-file /tmp/suite.md
  rexume task wait ID --timeout 300
  rexume task wait ID1 ID2 --any --results
  rexume task show ID --round 2
  rexume task send ID --message-file /tmp/next-step.md
  rexume task next ID
  rexume task release ID1 ID2";

#[derive(clap::Args)]
pub(super) struct TaskId {
    /// The task ID that `task start` or `task add` printed
    #[arg(value_name = "ID")]
    id: String,
}

#[derive(clap::Args)]
pub(super) struct Round {
    /// The round, as a notice or `task send` names it, instead of the open or latest one
    #[arg(long, value_name = "N")]
    round: Option<i64>,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Group local delegations and transfer their coordination
    #[command(subcommand)]
    Scope(scope::Command),
    /// Register a worker before running it in a detached pane or a background tab
    Start {
        /// Unique request key for this owner, retained even after a failed launch
        #[arg(long)]
        key: String,
        /// Group this delegation with the work in SCOPE
        #[arg(long)]
        scope: Option<String>,
        /// Task title and worker pane label
        #[arg(long, value_parser = NonEmptyStringValueParser::new())]
        title: String,
        /// Worker directory (defaults to this process's working directory)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Paired Rex host label for a single remote round
        #[arg(long, requires_all = ["cwd", "revision", "channel_session"])]
        host: Option<String>,
        /// Full Git HEAD expected in the executor's working tree
        #[arg(long, requires = "host")]
        revision: Option<String>,
        /// Existing executor session ID for the socket forward only
        #[arg(long, requires = "host")]
        channel_session: Option<String>,
        /// Open a background tab with this name instead of a detached pane
        #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
        tab: Option<String>,
        /// Release a detached run on success without acknowledging its result
        #[arg(long, requires = "result_file", conflicts_with_all = ["tab", "keep_pane"])]
        once: bool,
        /// Collect the first turn of an interactive agent
        #[arg(
            long,
            required_unless_present = "result_file",
            conflicts_with = "result_file"
        )]
        interactive: bool,
        /// Collect an unused absolute file path after exit zero
        #[arg(long, value_name = "PATH", value_parser = absolute_path)]
        result_file: Option<PathBuf>,
        /// Leave the worker's pane open after release
        #[arg(long)]
        keep_pane: bool,
        /// Program and arguments, passed directly after --
        #[arg(last = true, required = true, num_args=1.., value_name="COMMAND")]
        command: Vec<String>,
    },
    /// Find the task ID reserved by this conversation, even if registration failed
    Lookup {
        /// Request key passed to task start
        #[arg(long)]
        key: String,
    },
    /// Protect a worker's pane from automatic disposal without ending the task
    Keep(TaskId),
    /// Transfer this task to the recorded conversation in another pane
    Handoff {
        #[command(flatten)]
        task: TaskId,
        /// The recipient's Rex block ID
        #[arg(long, value_name = "BLOCK")]
        to: String,
    },
    /// Register a worker pane working on a task for this conversation
    ///
    /// Without --result-file the worker is an interactive conversation, and the first turn it
    /// finishes is the result; with it, the worker is a non-interactive run, and the file is the
    /// result once the run exits 0. Register a worker right after starting it, and prompt it again
    /// only through `task send`. Fails while another task that is not released has the pane.
    Add {
        /// The Rex block ID of the worker's pane, as REX_BLOCK gives it there
        #[arg(long, value_name = "BLOCK", value_parser = NonEmptyStringValueParser::new())]
        worker: String,
        /// Group this delegation with the work in SCOPE
        #[arg(long)]
        scope: Option<String>,
        /// A short name for the task, shown in notices and in `task list`
        #[arg(long, value_name = "TEXT")]
        title: String,
        /// Read the result from this file when the worker exits (an absolute path)
        #[arg(long, value_name = "PATH", value_parser = absolute_path)]
        result_file: Option<PathBuf>,
        /// Keep the worker's pane after the task is released
        #[arg(long)]
        keep_pane: bool,
    },
    /// Start the next round with the earliest finished turn no round has taken
    ///
    /// For a worker that ends turns on its own, such as interim reports while it waits for CI;
    /// a turn that finished before this command counts. Acknowledges every earlier round.
    Next(TaskId),
    /// Start the next round with a new request to the interactive worker
    ///
    /// Rexume delivers the message to the worker's conversation once it is idle, without typing
    /// into its pane; the round's result is the turn that takes it in. Acknowledges every earlier
    /// round; while a round is still running or blocked, the new one is queued behind it instead,
    /// acknowledging nothing, and starts once it finishes.
    Send {
        #[command(flatten)]
        task: TaskId,
        #[command(flatten)]
        message: Message,
    },
    /// List this conversation's tasks with their open or latest round
    List {
        /// Limit tasks and notices to this task ID
        #[arg(value_name = "ID")]
        id: Option<String>,
    },
    /// Resume remote result delivery from the last receipt without restarting the worker
    Reconnect {
        #[command(flatten)]
        task: TaskId,
        /// Replace the transport session on the same executor
        #[arg(long)]
        channel_session: Option<String>,
    },
    /// Show one task with a round's result
    Show {
        #[command(flatten)]
        task: TaskId,
        #[command(flatten)]
        round: Round,
    },
    /// Wait until the task's open or latest round finishes or its worker blocks, then show it
    ///
    /// Exits 3 on a block not listed with --seen, or 124 on timeout. With --any or --all, prints a summary
    /// of all selected rounds, and with --results each finished round's task too. Otherwise prints one
    /// task with its result and timed_out.
    Wait {
        /// One task ID, or several distinct IDs with --any or --all
        #[arg(required=true, value_name="ID", num_args=1..)]
        ids: Vec<String>,
        /// Return a summary when any selected round finishes
        #[arg(long, conflicts_with = "all")]
        any: bool,
        /// Return a summary when all selected rounds finish
        #[arg(long)]
        all: bool,
        /// With --any or --all, add each finished round's task, as `task show` prints it
        #[arg(long)]
        results: bool,
        /// Also exit 4 for a new optional question from a working Codex worker
        #[arg(long, conflicts_with_all = ["any", "all"])]
        questions: bool,
        /// Skip a blocked_episode_id already handled. Repeat for several workers
        #[arg(long, value_name = "EPISODE", value_parser = NonEmptyStringValueParser::new())]
        seen: Vec<String>,
        /// How long to wait before giving up
        #[arg(long, value_name = "SECONDS", default_value_t = 600)]
        timeout: u64,
    },
    /// Acknowledge a finished round's result
    ///
    /// Fails while the round is still queued, running, or blocked. A notice not yet sent for it is
    /// dropped, since its owner has the result.
    Ack {
        #[command(flatten)]
        task: TaskId,
        #[command(flatten)]
        round: Round,
    },
    /// Stop waiting for a round, the open one by default, which ends as `abandoned`
    ///
    /// Acknowledges the round and leaves the worker as it is: a turn it finishes later is unread
    /// and `task next` takes it, and the task takes further rounds. Abandoning the open round
    /// starts the next queued one; an abandoned queued round ends as `dropped`, never sent. A
    /// request that already left is not withdrawn. Fails once the round has finished.
    Abandon {
        #[command(flatten)]
        task: TaskId,
        #[command(flatten)]
        round: Round,
    },
    /// Answer the request the interactive worker is blocked on, without typing into its pane
    ///
    /// Read the request with `task show` first: it gives the request's ID, what the tool will do, and
    /// the options. Of the owner, the user, and the agent, the first to answer or withdraw the
    /// request wins, and this prints which. Exits 0 when the answer was taken, or is under way or
    /// waiting to be taken up, 5 when the request was over, 6 when the worker cannot be answered this
    /// way, and 7 when the outcome is unknown.
    Answer(control::Answer),
    /// Cancel the interactive worker's running turn, without typing into its pane
    ///
    /// Asks the integration that runs the worker's conversation to stop the turn, once per turn, and
    /// prints how far that went. Exits 0 when the turn was cancelled, or its cancel is under way or
    /// waiting to be taken up, 5 when there was no such turn left to cancel, 6 when the worker
    /// cannot be cancelled this way, and 7 when the outcome is unknown.
    Cancel(control::Cancel),
    /// Release workers and acknowledge all their rounds
    ///
    /// Collect results first. A batch refuses pending finished notices.
    /// If any task has unfinished rounds or unread turns, none are
    /// released. The daemon closes unused disposable panes. A released task starts no more rounds.
    Release {
        /// One task ID for a full reply, or several distinct IDs for a list of released IDs
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
    },
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
pub(super) struct Message {
    /// The message to send
    #[arg(long, value_name = "TEXT")]
    message: Option<String>,
    /// Send the contents of this file
    #[arg(long, value_name = "PATH")]
    message_file: Option<PathBuf>,
}

impl Message {
    fn read(self) -> Result<String> {
        match (self.message, self.message_file) {
            (Some(text), _) => Ok(text),
            (None, Some(path)) => {
                let mut bytes = Vec::new();
                std::fs::File::open(&path)
                    .and_then(|file| file.take(task::MESSAGE_LIMIT + 1).read_to_end(&mut bytes))
                    .with_context(|| format!("failed to read `{}`", path.display()))?;
                task::refuse_too_large(bytes.len())?;
                String::from_utf8(bytes)
                    .with_context(|| format!("`{}` is not UTF-8 text", path.display()))
            }
            (None, None) => unreachable!("clap requires one of them"),
        }
    }
}

pub(super) fn run(command: Command, dir: &Path) -> Result<(Value, u8)> {
    let _locks = locks::acquire(&command, dir)?;
    let value = match command {
        Command::Scope(command) => return scope::run(dir, command),
        Command::Start {
            scope,
            key,
            title,
            cwd,
            host,
            revision,
            channel_session,
            tab,
            once,
            interactive: _,
            result_file,
            keep_pane,
            command,
        } => {
            let (cwd, remote) = destination(cwd, host, channel_session, revision)?;
            let meta = meta(std::env::var_os("REXUME_TASK_META"))?;
            let (id, _lock) = locks::reserve(dir)?;
            task::start(
                dir,
                &id,
                &task::Launch {
                    remote,
                    key: &key,
                    scope: scope.as_deref(),
                    title: &title,
                    cwd: &cwd,
                    tab: tab.as_deref(),
                    once,
                    result_file: result_file.as_deref(),
                    keep_pane,
                    command: &command,
                    meta: &meta,
                },
            )
        }
        Command::Lookup { key } => task::lookup(dir, &key),
        Command::Keep(task) => task::protect(dir, &task.id),
        Command::Handoff { task, to } => task::handoff(dir, &task.id, &to),
        Command::Add {
            scope,
            worker,
            title,
            result_file,
            keep_pane,
        } => {
            let meta = meta(std::env::var_os("REXUME_TASK_META"))?;
            let (id, _lock) = locks::reserve(dir)?;
            task::add(
                dir,
                &id,
                &task::NewTask {
                    worker: &worker,
                    scope: scope.as_deref(),
                    title: &title,
                    result_file: result_file.as_deref(),
                    keep_pane,
                    meta: &meta,
                },
            )
        }
        Command::List { id } => task::list(dir, id.as_deref()),
        Command::Reconnect {
            task,
            channel_session,
        } => task::remote::resume(dir, &task.id, channel_session.as_deref()),
        Command::Show { task, round } => task::show(dir, &task.id, round.round),
        Command::Wait {
            ids,
            any,
            all,
            results,
            questions,
            seen,
            timeout,
        } => {
            let mode = match (any, all, questions) {
                (true, ..) => task::WaitMode::Any,
                (_, true, _) => task::WaitMode::All,
                (.., true) => task::WaitMode::Questions,
                _ => task::WaitMode::One,
            };
            let timeout = Duration::from_secs(timeout);
            let (value, returned) = task::wait(dir, &ids, mode, results, timeout, seen)?;
            return Ok((value, exit_status(returned)));
        }
        Command::Ack { task, round } => task::ack(dir, &task.id, round.round),
        Command::Next(task) => task::next(dir, &task.id),
        Command::Send { task, message } => task::send(dir, &task.id, &message.read()?),
        Command::Abandon { task, round } => task::abandon(dir, &task.id, round.round),
        Command::Answer(answer) => return answer.run(dir),
        Command::Cancel(cancel) => return cancel.run(dir),
        Command::Release { ids } => task::release(dir, &ids),
    }?;
    Ok((value, 0))
}

fn exit_status(returned: task::Returned) -> u8 {
    match returned {
        task::Returned::Finished => 0,
        task::Returned::Blocked => BLOCKED,
        task::Returned::Question => 4,
        task::Returned::TimedOut => TIMED_OUT,
    }
}

mod input;
use input::{absolute_path, destination, meta};
mod control;
mod locks;
mod scope;
#[cfg(test)]
mod tests;
