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
use std::time::Duration;

use anyhow::{Result, ensure};
use nix::sys::signal::{SigSet, Signal};
use serde_json::Value;

use crate::event::{Queue, Token};
use crate::runtime::control::Claimed;
use crate::store::now_ms;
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

/// How long the last host, its agent, or this host's agent may take to stop. Agents took up to two
/// seconds once their input ended.
const WAIT: Duration = Duration::from_secs(5);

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
    /// With what the agent replays of the conversation, which is history and no turn's answer.
    OpenSession(Answer),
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
pub fn run(state_dir: &Path, prompt: Option<String>, argv: Vec<String>) -> Result<u8> {
    ensure_terminal()?;
    let session = Session::create(state_dir, argv)?;
    host(session, prompt)
}

/// Reopens the conversation `id`, whose last turn goes on with the prompt `continuation` when it was
/// cut off, and otherwise ends here.
pub fn resume(
    state_dir: &Path,
    id: &str,
    continuation: Option<String>,
    prompt: Option<String>,
) -> Result<u8> {
    ensure_terminal()?;
    let session = Session::reopen(state_dir, id, continuation.is_some())?;
    host(session, continuation.or(prompt))
}

fn ensure_terminal() -> Result<()> {
    ensure!(
        std::io::stdin().is_terminal(),
        "standard input is not a terminal; run this as a pane's program"
    );
    Ok(())
}

fn host(mut session: Session, prompt: Option<String>) -> Result<u8> {
    let tokens = Tokens {
        output: OUTPUT,
        errors: ERRORS,
        writable: WRITABLE,
        exit: EXIT,
    };
    let agent = match session
        .enter()
        .and_then(|()| Agent::spawn(&session.argv, tokens))
    {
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
    let leaves_agent = matches!(stop, Stop::Signal(_) | Stop::AgentExited);
    let ended = host.end(stop);
    if leaves_agent {
        return ended;
    }
    let stopped = host.agent.stop(host.terminal);
    let status = ended?;
    stopped?;
    Ok(status)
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
        let starting = match &self.session.id {
            None => format!("Starting {}", self.session.argv.join(" ")),
            // Its arguments, which nobody typed here, may hold what should not be shown.
            Some(_) => format!("Reopening the conversation with {}", self.session.argv[0]),
        };
        self.terminal.row(Style::Dim, &starting);
        if self.session.continues() {
            // A server that ends before the continuation goes out has still cut the turn off.
            self.terminal.status("working");
        }
        self.request(Request::Initialize, "initialize", &protocol::initialize())?;
        if !self.agent.watch(&mut self.queue)? {
            return self.drain();
        }
        // Those that came before the directory was watched.
        self.take_controls()?;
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
