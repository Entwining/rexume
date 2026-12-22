use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use clap::builder::NonEmptyStringValueParser;
use serde_json::Value;

use super::TaskId;
use crate::runtime::control::State;
use crate::task;

const CLOSED: u8 = 5;
const UNSUPPORTED: u8 = 6;
const UNKNOWN: u8 = 7;

#[derive(clap::Args)]
pub(in crate::cli) struct Answer {
    #[command(flatten)]
    pub(super) task: TaskId,
    /// The request, as `worker_blocked.input_request.id` gives it
    #[arg(value_name = "REQUEST")]
    request: String,
    /// The `id` of one of the request's options
    #[arg(value_name = "OPTION")]
    option: String,
    #[command(flatten)]
    wait: Wait,
}

#[derive(clap::Args)]
pub(in crate::cli) struct Cancel {
    #[command(flatten)]
    pub(super) task: TaskId,
    /// The turn, as an earlier `task cancel` or `task show` printed it, instead of the one open now
    #[arg(long, value_name = "TURN", value_parser = NonEmptyStringValueParser::new())]
    turn: Option<String>,
    #[command(flatten)]
    wait: Wait,
}

#[derive(clap::Args)]
struct Wait {
    /// How long to wait for the outcome
    #[arg(long, value_name = "SECONDS", default_value_t = 10)]
    timeout: u64,
}

impl Answer {
    pub(super) fn run(self, dir: &Path) -> Result<(Value, u8)> {
        let timeout = Duration::from_secs(self.wait.timeout);
        let (value, state) =
            task::answer(dir, &self.task.id, &self.request, &self.option, timeout)?;
        Ok((value, exit_status(&state)))
    }
}

impl Cancel {
    pub(super) fn run(self, dir: &Path) -> Result<(Value, u8)> {
        let timeout = Duration::from_secs(self.wait.timeout);
        let (value, state) = task::cancel(dir, &self.task.id, self.turn.as_deref(), timeout)?;
        Ok((value, exit_status(&state)))
    }
}

fn exit_status(state: &State) -> u8 {
    match state {
        State::Confirmed { .. } | State::Claimed | State::Pending => 0,
        State::Closed { .. } => CLOSED,
        State::Unsupported { .. } => UNSUPPORTED,
        State::Unknown => UNKNOWN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::control::Outcome;

    #[test]
    fn a_control_exits_by_the_state_it_reached() {
        let outcome = Outcome::Cancelled;
        let reason = "older integration".to_owned();
        for (state, status) in [
            (State::Confirmed { outcome }, 0),
            (State::Claimed, 0),
            (State::Pending, 0),
            (State::closed("not_running"), 5),
            (State::Unsupported { reason }, 6),
            (State::Unknown, 7),
        ] {
            assert_eq!(exit_status(&state), status, "{state:?}");
        }
    }
}
