use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::signal::{SigSet, Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;

use super::terminal::Terminal;
use super::{SIGNALS, WAIT, protocol};
use crate::event::{Queue, Token};
use crate::proc;

const CHUNK: usize = 64 << 10;
const ERRORS_LIMIT: usize = 4 << 10;
/// How long an agent whose input ended has to exit, before the host stops or says that it waits.
const EXIT_TIME: Duration = Duration::from_secs(1);
/// The most a recorded start is later than the process's own, in milliseconds.
const START_MARGIN: i64 = 10_000;

pub struct Tokens {
    pub output: Token,
    pub errors: Token,
    pub writable: Token,
    pub exit: Token,
}

/// The agent's process and its pipes. None of them blocks the host: a message the agent does not
/// read yet waits in `outgoing`, and a pipe that ended is dropped, which takes it off the queue.
pub struct Agent {
    child: Child,
    tokens: Tokens,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    outgoing: Vec<u8>,
    incoming: Vec<u8>,
    /// How much of `incoming` is known to hold no line's end.
    searched: usize,
    errors: Vec<u8>,
    exit_by: Option<Instant>,
}

impl Agent {
    /// Starts the agent through `exec`. The caller blocks its signals only after this, since a
    /// child inherits the mask.
    pub fn spawn(argv: &[String], tokens: Tokens) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["acp-agent", "--"])
            .args(argv)
            // It would let the agent tell Rex how to resume this pane.
            .env_remove("OSC7577_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to start `{}`", argv[0]))?;
        let agent = Self {
            tokens,
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
            outgoing: Vec::new(),
            incoming: Vec::new(),
            searched: 0,
            errors: Vec::new(),
            exit_by: None,
        };
        nonblocking(agent.stdin.as_ref())?;
        nonblocking(agent.stdout.as_ref())?;
        nonblocking(agent.stderr.as_ref())?;
        Ok(agent)
    }

    /// Returns false when the agent has exited already.
    pub fn watch(&self, queue: &mut Queue) -> Result<bool> {
        if let Some(stdout) = &self.stdout {
            queue.read(stdout.as_fd(), self.tokens.output)?;
        }
        if let Some(stderr) = &self.stderr {
            queue.read(stderr.as_fd(), self.tokens.errors)?;
        }
        queue.exit(i64::from(self.pid()), self.tokens.exit)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn listens(&self) -> bool {
        self.stdin.is_some()
    }

    pub fn send(&mut self, message: &Value, queue: &Queue) -> Result<()> {
        self.outgoing
            .extend_from_slice(format!("{message}\n").as_bytes());
        self.flush(queue)
    }

    pub fn flush(&mut self, queue: &Queue) -> Result<()> {
        while let Some(stdin) = &mut self.stdin
            && !self.outgoing.is_empty()
        {
            match stdin.write(&self.outgoing) {
                Ok(n) => {
                    self.outgoing.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    return queue.writable(stdin.as_fd(), self.tokens.writable);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => self.stop_sending(),
            }
        }
        Ok(())
    }

    /// Whether every message went into the agent's input.
    pub fn told(&self) -> bool {
        self.stdin.is_some() && self.outgoing.is_empty()
    }

    /// Ends the agent's input, at which an agent stops its turn and exits.
    pub fn stop_sending(&mut self) {
        self.stdin = None;
        self.outgoing.clear();
        self.exit_by
            .get_or_insert_with(|| Instant::now() + EXIT_TIME);
    }

    /// `None` while the agent may go on: without either pipe it can answer no prompt.
    pub fn time_to_exit(&self) -> Option<Duration> {
        self.exit_by
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// Reads once, so that a long message leaves the host's other work its turns, and returns
    /// whether anything was there.
    pub fn read(&mut self, messages: &mut Vec<Value>) -> bool {
        let read = read(&mut self.stdout, &mut self.incoming);
        while let Some(end) = self.incoming[self.searched..]
            .iter()
            .position(|&byte| byte == b'\n')
        {
            let line: Vec<u8> = self.incoming.drain(..=self.searched + end).collect();
            self.searched = 0;
            match serde_json::from_slice(&line) {
                Ok(message) => messages.push(message),
                // Not a message, so perhaps an error the agent printed in the wrong place.
                Err(_) => self.keep_error(&line),
            }
        }
        self.searched = self.incoming.len();
        if self.stdout.is_none() {
            self.stop_sending();
        }
        read
    }

    pub fn read_errors(&mut self) -> bool {
        let mut printed = Vec::new();
        let read = read(&mut self.stderr, &mut printed);
        self.keep_error(&printed);
        read
    }

    fn keep_error(&mut self, printed: &[u8]) {
        self.errors.extend_from_slice(printed);
        let excess = self.errors.len().saturating_sub(ERRORS_LIMIT);
        self.errors.drain(..excess);
    }

    /// The last of what the agent printed besides its messages.
    pub fn errors(&self) -> String {
        String::from_utf8_lossy(&self.errors).trim().to_owned()
    }

    pub fn wait(&mut self) -> Result<ExitStatus> {
        Ok(self.child.wait()?)
    }

    /// Ends the agent's input and waits for its exit. One that goes on running is killed after `WAIT`,
    /// or at once on one of `SIGNALS`, which the caller has blocked: the pane may be closing.
    pub fn stop(mut self, terminal: Terminal) -> Result<()> {
        const EXITED: Token = 0;
        const SIGNALLED: Token = 1;
        self.stop_sending();
        (self.stdout, self.stderr) = (None, None);
        let pid = i64::from(self.pid());
        let queue = &mut Queue::new()?;
        for signal in SIGNALS {
            queue.signal(signal, SIGNALLED)?;
        }
        if !queue.exit(pid, EXITED)? {
            return Ok(());
        }
        let mut fired = queue.wait(self.time_to_exit())?;
        // Ctrl-C is a signal only from here on, when the person can know what it does.
        drop(terminal);
        if fired.is_empty() {
            say("Waiting for the agent to exit. Ctrl-C kills it.");
            fired = queue.wait(Some(WAIT))?;
        }
        if fired.iter().any(|fired| fired.token == EXITED) {
            return Ok(());
        }
        kill(pid, queue)
    }
}

/// Becomes the agent in a session of its own, without a terminal: a tool that asks for a password on
/// `/dev/tty` gets an error there, where the pane's terminal would stop it and the agent for good.
/// Returns only when the agent did not start, which it tells the host in a message.
pub fn exec(argv: &[String]) -> Result<()> {
    let error = match rustix::process::setsid() {
        Ok(_) => Command::new(&argv[0]).args(&argv[1..]).exec(),
        Err(e) => e.into(),
    };
    println!("{}", protocol::not_started(&error.to_string()));
    Err(error.into())
}

/// Waits for the last host's agent, whose input ended with that host, so that two agents never write
/// one session. One that goes on running is killed with its process group, which it leads. Ctrl-C,
/// which the terminal still turns into a signal then, ends the wait and the host.
pub fn wait_for_last(pid: i64, recorded: i64) -> Result<()> {
    const INTERRUPT: Token = 1;
    let queue = &mut Queue::new()?;
    // Watched first, so that the process whose start is read is the one that is waited for.
    let runs = queue.exit(pid, 0)?
        && proc::started(pid)
            .is_some_and(|started| (0..=START_MARGIN).contains(&(recorded - started)));
    if !runs {
        return Ok(());
    }
    let interrupt = SigSet::from(Signal::SIGINT);
    interrupt.thread_block()?;
    queue.signal(Signal::SIGINT, INTERRUPT)?;
    println!("Waiting for the conversation's last agent (process {pid}) to stop.");
    let fired = queue.wait(Some(WAIT))?;
    ensure!(
        fired.iter().all(|fired| fired.token != INTERRUPT),
        "the conversation was closed in its pane before its agent started"
    );
    // The new agent and its tools would inherit it blocked.
    interrupt.thread_unblock()?;
    if !fired.is_empty() {
        return Ok(());
    }
    kill(pid, queue)
}

/// Kills an agent, whose exit `queue` watches, with the process group it leads.
fn kill(pid: i64, queue: &mut Queue) -> Result<()> {
    say("It goes on running without its input, so Rexume kills it.");
    match killpg(Pid::from_raw(i32::try_from(pid)?), Signal::SIGKILL) {
        Ok(()) => queue.wait(None).map(drop),
        Err(Errno::ESRCH) => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to kill process {pid}")),
    }
}

/// The terminal may be gone, which must not keep an agent from being killed.
fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn nonblocking(pipe: Option<&impl AsFd>) -> Result<()> {
    let pipe = pipe.context("the agent has no pipe")?;
    let flags = OFlag::from_bits_retain(fcntl(pipe, FcntlArg::F_GETFL)?);
    fcntl(pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// Whether anything was there; the pipe is dropped at its end.
fn read(pipe: &mut Option<impl Read>, into: &mut Vec<u8>) -> bool {
    let Some(open) = pipe else {
        return false;
    };
    let mut chunk = [0; CHUNK];
    match open.read(&mut chunk) {
        Ok(n) if n > 0 => {
            into.extend_from_slice(&chunk[..n]);
            true
        }
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => false,
        _ => {
            *pipe = None;
            false
        }
    }
}
