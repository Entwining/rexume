use std::path::Path;

use anyhow::Result;
use clap::Subcommand;
use serde_json::Value;

use crate::task::scope::{self, Session};

#[derive(Subcommand)]
pub(in crate::cli) enum Command {
    /// Name the coordinator and the goal to finish together
    Create {
        /// Current coordinator's name
        #[arg(long)]
        name: String,
        /// Outcome that the coordinator is responsible for
        #[arg(long)]
        goal: String,
    },
    /// List scopes you coordinate or have been offered
    List,
    /// Show commitments, direct and nested assignments, outstanding work and panes
    Show {
        /// Scope ID from task scope create or list
        scope: String,
    },
    /// Group existing ungrouped tasks you own
    Include {
        /// Scope ID from task scope create or list
        scope: String,
        /// IDs of the tasks to include
        #[arg(required = true)]
        tasks: Vec<String>,
    },
    /// Record or revise a commitment. Waiting records a trigger, without scheduling it
    Record {
        /// Scope ID from task scope create or list
        scope: String,
        /// Stable name of a commitment within this scope
        item: String,
        /// Current state of this commitment
        #[arg(value_enum)]
        state: scope::State,
        /// Next action, actual trigger or outcome
        detail: String,
        /// Source, revision or evidence reference (required for a resolution)
        #[arg(long)]
        evidence: Option<String>,
    },
    /// Retire an inspected launch reservation that never registered a worker
    Dismiss {
        /// Scope ID from task scope create or list
        scope: String,
        /// Task ID reserved by the failed launch
        task: String,
    },
    /// Freeze dispatch and offer the entire scope to another local conversation
    Prepare {
        /// Scope ID from task scope create or list
        scope: String,
        /// Successor's visible pane on this server
        #[arg(long, value_name = "BLOCK")]
        to: String,
        /// Successor's name
        #[arg(long)]
        name: String,
        /// Constraints, outstanding decisions and where to find the evidence
        #[arg(long)]
        context: String,
    },
    /// Accept from the designated conversation after verifying the evidence and pending work
    Accept {
        /// Transfer ID from task scope prepare
        transfer: String,
    },
    /// Withdraw or decline an unaccepted offer
    Abort {
        /// Transfer ID from task scope prepare
        transfer: String,
    },
    /// Recover an offer or its final receipt, including after losing ownership
    Status {
        /// Transfer ID from task scope prepare
        transfer: String,
    },
    /// Seal the scope if every commitment and delegation is settled. Exits 3 otherwise
    Finish {
        /// Scope ID from task scope create or list
        scope: String,
        /// Release this acknowledged direct task if safe (repeatable)
        #[arg(long, value_name = "TASK")]
        release: Vec<String>,
    },
}

pub(super) fn run(dir: &Path, command: Command) -> Result<(Value, u8)> {
    let mut session = Session::open(dir)?;
    let value = match command {
        Command::Create { name, goal } => session.create(&name, &goal),
        Command::List => session.list(),
        Command::Show { scope } => session.show(&scope),
        Command::Include { scope, tasks } => session.include(&scope, &tasks),
        Command::Record {
            scope,
            item,
            state,
            detail,
            evidence,
        } => session.record(&scope, &item, state, &detail, evidence.as_deref()),
        Command::Dismiss { scope, task } => session.dismiss(&scope, &task),
        Command::Prepare {
            scope,
            to,
            name,
            context,
        } => session.prepare(&scope, &to, &name, &context),
        Command::Accept { transfer } => session.decide(&transfer, true),
        Command::Abort { transfer } => session.decide(&transfer, false),
        Command::Status { transfer } => session.status(&transfer),
        Command::Finish { scope, release } => {
            let view = session.finish(&scope, &release)?;
            let code = if view["finished_at"].is_null() {
                super::BLOCKED
            } else {
                0
            };
            return Ok((view, code));
        }
    }?;
    Ok((value, 0))
}
