//! `rexume acp`: runs an agent that speaks the Agent Client Protocol as a pane's program. The host
//! is the agent's only client, and a terminal for the person in the pane. It records each turn, and
//! takes the daemon's messages from the conversation's inbox and the owner's controls from its
//! control directory, as the extensions Rexume installs in other agents do. Nothing here waits on
//! one source alone: the agent's output and exit, the terminal, both directories, and signals wake
//! one loop, which otherwise sleeps.

mod agent;
pub use agent::exec;
mod answer;
mod control;
mod editor;
mod end;
mod permission;
mod protocol;
mod receive;
mod record;
mod session;
mod terminal;

use std::collections::VecDeque;
use std::io::IsTerminal as _;
use std::os::fd::AsFd as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use anyhow::{Result, ensure};
use nix::sys::signal::{SigSet, Signal};
use serde_json::Value;

use crate::event::{Queue, Token};
use crate::runtime::control::Claimed;
use crate::store::{create_private_dir, now_ms};
use agent::{Agent, Tokens};
use answer::Answer;
use editor::Typed;
use permission::Asked;
use session::Session;
use terminal::{Read, Style, Terminal};

const TERMINAL: Token = 1;
const OUTPUT: Token = 2;
const ERRORS: Token = 3;
const WRITABLE: Token = 4;
const EXIT: Token = 5;
const INBOX: Token = 6;
const CONTROLS: Token = 7;
const SIGNAL: Token = 100;

const SIGNALS: [Signal; 3] = [Signal::SIGHUP, Signal::SIGTERM, Signal::SIGINT];

struct Host<'a> {
    session: Session<'a>,
    queue: Queue,
    terminal: Terminal,
    agent: Agent,
    started: i64,
    /// `agentInfo` and the names of `authMethods`, as `initialize` answered them.
    info: Value,
    sign_ins: Vec<String>,
    requests: u64,
    /// The one request of the host's that the agent has not answered.
    awaited: Option<(u64, Request)>,
    typed: VecDeque<String>,
}

enum Request {
    Initialize,
    NewSession,
    Prompt(Box<Turn>),
}

struct Turn {
    number: u64,
    answer: Answer,
    asked: Asked,
    /// Set once the turn is being cancelled.
    cancel: Option<Claimed>,
}

enum Stop {
    Quit,
    AgentExited,
    /// It ended a pipe and went on running.
    AgentClosed,
    Signal(Signal),
    Failed(anyhow::Error),
    Panicked,
}

/// Runs until the person quits, the agent exits, or a signal comes, and returns the exit status.
pub fn run(state_dir: &Path, prompt: Option<String>, argv: &[String]) -> Result<u8> {
    ensure!(
        std::io::stdin().is_terminal(),
        "standard input is not a terminal; run this as a pane's program"
    );
    let mut session = Session::create(state_dir, argv)?;
    let tokens = Tokens {
        output: OUTPUT,
        errors: ERRORS,
        writable: WRITABLE,
        exit: EXIT,
    };
    let agent = match Agent::spawn(argv, tokens) {
        Ok(agent) => agent,
        Err(e) => {
            session.fail(&format!("{e:#}"))?;
            session.exit("quit")?;
            return Err(e);
        }
    };
    let mut host = Host::start(session, agent, prompt)?;
    let stop = match catch_unwind(AssertUnwindSafe(|| host.run())) {
        Ok(Ok(stop)) => stop,
        Ok(Err(e)) => Stop::Failed(e),
        Err(_) => Stop::Panicked,
    };
    host.end(stop)
}

impl<'a> Host<'a> {
    fn start(session: Session<'a>, agent: Agent, prompt: Option<String>) -> Result<Self> {
        let started = now_ms();
        // To the end, so that none cuts the terminal's settings from being put back.
        SigSet::from_iter(SIGNALS).thread_block()?;
        let mut queue = Queue::new()?;
        for signal in SIGNALS {
            queue.signal(signal, SIGNAL + signal as Token)?;
        }
        let terminal = Terminal::open(
            std::io::stdin().as_fd().try_clone_to_owned()?,
            std::io::stdout().as_fd().try_clone_to_owned()?,
        )?;
        queue.read(terminal.fd(), TERMINAL)?;
        let controls = session.control_dir();
        create_private_dir(&controls)?;
        for (dir, token) in [(&session.inbox, INBOX), (&controls, CONTROLS)] {
            ensure!(queue.file(dir, token)?, "`{}` is gone", dir.display());
        }
        Ok(Self {
            session,
            queue,
            terminal,
            agent,
            started,
            info: Value::Null,
            sign_ins: Vec::new(),
            requests: 0,
            awaited: None,
            typed: prompt
                .into_iter()
                .filter(|text| !text.trim().is_empty())
                .collect(),
        })
    }

    fn run(&mut self) -> Result<Stop> {
        let starting = format!("Starting {}", self.session.argv.join(" "));
        self.terminal.row(Style::Dim, &starting);
        self.request(Request::Initialize, "initialize", &protocol::initialize())?;
        if !self.agent.watch(&mut self.queue)? {
            return self.drain();
        }
        loop {
            let fired = self.queue.wait(self.agent.time_to_exit())?;
            if fired.is_empty() {
                return Ok(Stop::AgentClosed);
            }
            for fired in fired {
                if let Some(stop) = self.handle(fired.token)? {
                    return Ok(stop);
                }
            }
        }
    }

    fn handle(&mut self, token: Token) -> Result<Option<Stop>> {
        match token {
            TERMINAL => match self.terminal.read() {
                Read::Typed(typed) => {
                    for typed in typed {
                        match typed {
                            Typed::Prompt(text) => {
                                self.typed.push_back(text);
                                self.take_prompt()?;
                                if !self.typed.is_empty() {
                                    self.terminal
                                        .print(Style::Dim, "This is sent when the agent is free.");
                                }
                            }
                            Typed::Choice(at) => self.choose(at)?,
                            Typed::Cancel => {
                                if !self.cancel_in_pane()? {
                                    return Ok(Some(Stop::Quit));
                                }
                            }
                            Typed::Quit => return Ok(Some(Stop::Quit)),
                        }
                    }
                }
                Read::HungUp => return Ok(Some(Stop::Signal(Signal::SIGHUP))),
            },
            OUTPUT => {
                self.receive_next()?;
            }
            ERRORS => {
                self.agent.read_errors();
            }
            WRITABLE => {
                self.agent.flush(&self.queue)?;
                self.go_on()?;
            }
            INBOX => self.take_prompt()?,
            CONTROLS => self.take_controls()?,
            EXIT => return self.drain().map(Some),
            token => {
                let signal = i32::try_from(token - SIGNAL)?;
                return Ok(Some(Stop::Signal(Signal::try_from(signal)?)));
            }
        }
        Ok(None)
    }

    /// What the exited agent wrote last may hold its answer.
    fn drain(&mut self) -> Result<Stop> {
        self.agent.stop_sending();
        while self.receive_next()? {}
        while self.agent.read_errors() {}
        Ok(Stop::AgentExited)
    }

    fn receive_next(&mut self) -> Result<bool> {
        let mut messages = Vec::new();
        let read = self.agent.read(&mut messages);
        for message in messages {
            self.receive(&message)?;
        }
        Ok(read)
    }

    fn request(&mut self, request: Request, method: &str, params: &Value) -> Result<()> {
        self.requests += 1;
        self.awaited = Some((self.requests, request));
        let message = protocol::request(self.requests, method, params);
        self.agent.send(&message, &self.queue)
    }
}
