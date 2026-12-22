use anyhow::{Result, anyhow};
use nix::sys::signal::Signal;
use serde_json::json;

use super::terminal::{Style, printable};
use super::{Host, Request, Stop};
use crate::runtime::acp::UNANSWERED;
use crate::store::now_ms;

impl Host<'_> {
    /// Records how the host stopped, before the agent's exit is waited for: that can take seconds, in
    /// which the host may be killed.
    pub(super) fn end(&mut self, stop: Stop) -> Result<u8> {
        let (reason, status, result) = match stop {
            Stop::Signal(signal) => return self.end_by(signal),
            Stop::Quit => ("quit", "clear", Ok("the agent was closed in its pane")),
            Stop::AgentExited => ("agent_exited", "error", Err(self.agent_exit())),
            Stop::AgentClosed => {
                self.print_errors();
                let closed = anyhow!("the agent closed its input or output and went on running");
                ("agent_exited", "error", Err(closed))
            }
            Stop::Failed(e) => ("quit", "error", Err(e)),
            Stop::Panicked => (
                "panic",
                "error",
                Err(anyhow!("the host failed, which is a bug in Rexume")),
            ),
        };
        let why = match &result {
            Ok(why) => (*why).to_owned(),
            Err(e) => format!("{e:#}"),
        };
        let recorded = match self.awaited.take() {
            Some((_, Request::Prompt(turn))) => self.finish(*turn, UNANSWERED, Some(&why)),
            _ => self.session.fail(&why),
        };
        // An owner's control that the turn's end overtook is told so.
        let recorded = recorded.and_then(|()| self.take_controls());
        let recorded = recorded.and_then(|()| self.session.exit(reason));
        self.terminal.status(status);
        // The caller prints it, and it may quote the agent.
        result.map_err(|_| anyhow!(printable(&why)))?;
        recorded?;
        Ok(0)
    }

    /// Leaves a running turn open: the server that stops with this signal restores the pane. Dropping
    /// the host ends the agent's input, at which agents stop their work and exit; a signal to them
    /// could leave a tool running.
    fn end_by(&mut self, signal: Signal) -> Result<u8> {
        self.session.record.append(&json!({
            "type": "exit", "reason": "signal", "signal": signal.as_str(),
            "pid": std::process::id(), "at": now_ms(),
        }))?;
        Ok(128 + signal as u8)
    }

    fn print_errors(&mut self) {
        let errors = self.agent.errors();
        if !errors.is_empty() {
            self.terminal.print(Style::Plain, &errors);
        }
    }

    fn agent_exit(&mut self) -> anyhow::Error {
        self.print_errors();
        match self.agent.wait() {
            Ok(status) => anyhow!("the agent exited ({status})"),
            Err(e) => anyhow!("the agent exited ({e})"),
        }
    }
}
