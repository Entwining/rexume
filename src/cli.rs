use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::Value;

use crate::runtime::{Runtime, claude};
use crate::{acp, daemon, export, gate, install, report, rex, skill, status, store};

#[derive(Parser)]
#[command(version, about, long_about = None, after_help = EXAMPLES)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

const EXAMPLES: &str = "\
Examples:
  rexume install
  rexume status
  rexume task add --worker \"$WORKER_BLOCK\" --title 'review the parser'
  rexume task show 0192f3a0-7c1e-7a2b-9c3d-1e2f3a4b5c6d";

#[derive(clap::Args)]
struct StateDir {
    /// The directory holding the state database
    ///
    /// Defaults to `$HOME/.local/state/rexume`.
    #[arg(long, value_name = "DIR", global = true)]
    state_dir: Option<PathBuf>,
}

impl StateDir {
    /// Absolute, because commands hand paths in it to processes that run in another directory: Git
    /// in a task's working tree, and the gate in a restored shell.
    fn resolve(self) -> Result<PathBuf> {
        let dir = self.state_dir.map_or_else(store::default_dir, Ok)?;
        Ok(std::path::absolute(dir)?)
    }
}

#[derive(clap::Args)]
struct Server {
    /// The rex executable
    ///
    /// Defaults to the first `rex` on PATH.
    #[arg(long, value_name = "PATH")]
    rex: Option<PathBuf>,
    /// The server address
    ///
    /// Defaults to REX_SERVER, then to the socket of the server the Rex app starts on macOS, or
    /// `$XDG_RUNTIME_DIR/rex/server.sock` on Linux.
    #[arg(long, value_name = "ADDRESS")]
    server: Option<String>,
    /// Ignored, accepted because a job that an earlier install wrote still passes it
    #[arg(long, hide = true, value_name = "COLOR")]
    theme_foreground: Option<String>,
    /// Ignored, as `--theme-foreground`
    #[arg(long, hide = true, value_name = "COLOR")]
    theme_background: Option<String>,
}

impl Server {
    fn warn_ignored(&self) {
        if self.theme_foreground.is_some() || self.theme_background.is_some() {
            log::warn!(
                "--theme-foreground and --theme-background are ignored: Rexume no longer creates \
                 terminals; run `rexume install` again to drop them from the job"
            );
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Install the hooks, the Claude Code plugin, the Pi and omp extensions, the skill, and the
    /// daemon's job
    ///
    /// Writes Claude Code's SessionStart, UserPromptSubmit, Stop, and StopFailure hooks into
    /// `~/.claude/settings.json`, a SessionStart hook into `~/.codex/hooks.json`, the Pi
    /// extension into `~/.pi/agent/extensions/rexume.ts`, the omp extension into
    /// `~/.omp/agent/extensions/rexume.ts`, the skill's stub into `~/.agents/skills/rexume` and
    /// `~/.claude/skills/rexume`, and the job: the LaunchAgent `io.github.entwining.rexume` on
    /// macOS, the systemd user service `rexume.service` on Linux. Then writes the Claude Code
    /// plugin to `~/.local/share/rexume/claude-plugin` and registers it through the `claude` on
    /// `PATH`. Prints what changed as JSON. A runtime whose directory does not exist is skipped.
    /// Running it again changes only what is missing or different.
    ///
    /// `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, and `PI_CODING_AGENT_DIR`, when absolute, replace
    /// `~/.claude`, `~/.codex`, and `~/.pi/agent`, and the job passes them on to the daemon.
    Install(Server),
    /// Remove what install wrote, keeping the state directory and this executable
    ///
    /// Removes the hooks, each extension and skill stub install wrote, and the job, which stops the
    /// daemon, then the Claude Code plugin, through the `claude` on `PATH`. `~/.local/state/rexume`
    /// keeps the recorded panes, conversations, and task results; delete it to remove them too.
    Uninstall,
    /// Follow the Rex server and reopen the conversations of the panes it restores
    ///
    /// The job install writes runs this. It runs until stopped, logs to stderr, and exits at once
    /// when another daemon holds the same state directory. A call through its adapter that took
    /// a second or longer is logged as a warning; set `RUST_LOG=rexume=debug` to log every call.
    Daemon {
        #[command(flatten)]
        server: Server,
        #[command(flatten)]
        state: StateDir,
    },
    /// Show unfinished restores, unconfirmed notices still needed, and missing Claude Code hooks
    ///
    /// Reads the state database and the Claude Code settings without changing them.
    Status(StateDir),
    /// Print every task, restore, and epoch as JSON Lines, those the daemon archived included
    ///
    /// Reads the state database without changing it. The first line is a header and the last an
    /// `end` record with the count of entity lines, so a reader can tell a cut-off export.
    Export(StateDir),
    /// Run an agent that speaks the Agent Client Protocol in this pane
    ///
    /// Shows the conversation as a transcript, and sends each line typed below it. The agent
    /// exchanges messages on its standard input and output, as `codex-acp` and `qwen --acp` do;
    /// a command for a terminal does not work here. Exits 0 when closed with Ctrl-C or Ctrl-D, and
    /// 1 when the agent exits.
    Acp {
        /// The first prompt
        #[arg(value_name = "PROMPT")]
        prompt: Option<String>,
        /// Reopen this conversation of `rexume acp`, with the command and in the directory it had
        #[arg(long, value_name = "ID", conflicts_with = "command")]
        resume: Option<String>,
        /// Go on with the turn the server's end cut off, with this prompt; a restore passes it
        #[arg(
            long = "continue",
            value_name = "PROMPT",
            requires = "resume",
            conflicts_with = "prompt"
        )]
        continuation: Option<String>,
        /// The agent's command
        #[arg(last = true, required_unless_present = "resume", num_args = 1.., value_name = "COMMAND")]
        command: Vec<String>,
        #[command(flatten)]
        state: StateDir,
    },
    /// Record the conversation starting in this pane, or a Claude Code turn; the hooks run this
    ///
    /// Reads the hook's JSON on stdin. Outside a Rex pane it does nothing. A failure is printed on
    /// stderr with exit status 0, so a hook never holds up or fails the session it reports.
    Report {
        /// The runtime whose hook is running
        #[arg(value_name = "RUNTIME")]
        runtime: Runtime,
        #[command(flatten)]
        state: StateDir,
    },
    /// Hand work to a worker pane and get its result back
    ///
    /// Run these from the orchestrator's own Rex pane: they find the orchestrator through
    /// REX_BLOCK and the conversation last recorded there, and refuse a task another conversation
    /// owns.
    #[command(after_help = task::EXAMPLES)]
    Task {
        #[command(subcommand)]
        command: task::Command,
        #[command(flatten)]
        state: StateDir,
    },
    /// Print the guide that Rexume's skill gives agents
    ///
    /// The skill install writes runs this, so an agent reads the guide of the installed version;
    /// an agent without the skill can run it to read the same guide. The guide names the topic to
    /// read before each action it covers.
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Run in the shell of a restored pane: claim its restore, then start its conversation
    #[command(hide = true)]
    Gate {
        /// The restore
        #[arg(value_name = "ID")]
        id: String,
        #[command(flatten)]
        state: StateDir,
    },
    /// Show a Claude Code permission request to the owner of the conversation's task
    #[command(hide = true)]
    ClaudePermission(StateDir),
    /// Wait for task registration before executing a worker
    #[command(hide = true)]
    Worker {
        /// The socket of the process registering the worker
        socket: PathBuf,
    },
    /// Become the agent that `rexume acp` runs, in a session of its own
    #[command(hide = true)]
    AcpAgent {
        /// The agent's command
        #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Carry the daemon's connection for the script `rex do` runs
    #[command(hide = true)]
    Relay {
        /// The daemon's socket
        #[arg(value_name = "SOCKET")]
        socket: PathBuf,
        /// The token that only daemons up to 0.1.25 pass; its value is never used
        #[arg(value_name = "TOKEN", hide = true)]
        legacy_token: Option<String>,
    },
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Print the guide, or one topic of it, as Markdown
    Show {
        /// The topic to print instead of the main guide
        #[arg(value_name = "TOPIC")]
        topic: Option<skill::Topic>,
    },
}

pub fn main() -> ExitCode {
    let args = Args::parse();
    let level = if matches!(args.command, Command::Daemon { .. }) {
        "info"
    } else {
        "warn"
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level)).init();
    let result = match args.command {
        Command::Report { runtime, state } => {
            if let Err(e) = state
                .resolve()
                .and_then(|dir| report::run(runtime, &dir))
                .with_context(|| format!("report {runtime}"))
            {
                eprintln!("rexume: {e:#}");
            }
            return ExitCode::SUCCESS;
        }
        Command::Gate { id, state } => match state.resolve() {
            Ok(dir) => return ExitCode::from(gate::run(&dir, &id)),
            Err(e) => Err(e),
        },
        Command::Acp {
            prompt,
            resume,
            continuation,
            command,
            state,
        } => match state.resolve().and_then(|dir| match resume {
            Some(id) => acp::resume(&dir, &id, continuation, prompt),
            None => acp::run(&dir, prompt, command),
        }) {
            Ok(status) => return ExitCode::from(status),
            Err(e) => Err(e),
        },
        Command::Skill {
            command: SkillCommand::Show { topic },
        } => skill::text(topic).and_then(|text| {
            write!(std::io::stdout().lock(), "{text}").context("failed to write to stdout")?;
            Ok(None)
        }),
        command => run(command),
    };
    let printed = result.and_then(|printed| {
        let Some((value, status)) = printed else {
            return Ok(ExitCode::SUCCESS);
        };
        writeln!(std::io::stdout().lock(), "{value:#}").context("failed to write to stdout")?;
        Ok(ExitCode::from(status))
    });
    printed.unwrap_or_else(|e| {
        eprintln!("rexume: {e:#}");
        ExitCode::FAILURE
    })
}

fn run(command: Command) -> Result<Option<(Value, u8)>> {
    match command {
        Command::Worker { socket } => crate::task::worker(&socket).map(|()| None),
        Command::AcpAgent { command } => acp::exec(&command).map(|()| None),
        Command::Install(server) => {
            server.warn_ignored();
            let dirs = install::Dirs::from_env(&home()?);
            let options = install::Install {
                exe: exe()?,
                rex: rex_path(server.rex)?,
                server: server_address(server.server)?,
                path: std::env::var("PATH").context("PATH is not set")?,
                env: dirs.vars(),
            };
            install::install(&dirs, &options).map(|value| Some((value, 0)))
        }
        Command::Uninstall => {
            let path = std::env::var("PATH").context("PATH is not set")?;
            let dirs = install::Dirs::from_env(&home()?);
            install::uninstall(&dirs, &path).map(|value| Some((value, 0)))
        }
        Command::Daemon { server, state } => {
            server.warn_ignored();
            let options = daemon::Options {
                state_dir: state.resolve()?,
                cli: rex::Cli {
                    bin: rex_path(server.rex)?,
                    endpoint: server_address(server.server)?,
                },
                exe: exe()?,
                dirs: install::Dirs::from_env(&home()?),
            };
            daemon::run(&options).map(|()| None)
        }
        Command::Status(state) => {
            let dirs = install::Dirs::from_env(&home()?);
            status::run(&state.resolve()?, &dirs).map(|value| Some((value, 0)))
        }
        Command::Export(state) => {
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            export::run(&state.resolve()?, &mut out).map(|()| None)
        }
        Command::Task { command, state } => task::run(command, &state.resolve()?).map(Some),
        Command::ClaudePermission(state) => {
            claude::permission::run(&state.resolve()?).map(|()| None)
        }
        Command::Relay {
            socket,
            legacy_token: None,
        } => rex::relay::run(&socket).map(|()| None),
        Command::Relay {
            socket,
            legacy_token: Some(_),
        } => rex::relay::hand_over(&socket).map(|()| None),
        Command::Acp { .. }
        | Command::Report { .. }
        | Command::Gate { .. }
        | Command::Skill { .. } => unreachable!("handled in main"),
    }
}

fn home() -> Result<PathBuf> {
    std::env::home_dir().context("HOME is not set")
}

/// The path this was started by, not the file behind it, so that commands written into the job
/// and restored panes keep working after a package manager replaces that file.
fn exe() -> Result<PathBuf> {
    let argv0 = PathBuf::from(std::env::args_os().next().unwrap_or_default());
    if argv0.is_absolute() {
        return Ok(argv0);
    }
    if argv0.components().count() == 1
        && let Ok(found) = which::which(&argv0)
    {
        return Ok(found);
    }
    std::env::current_exe().context("failed to find this executable")
}

fn rex_path(given: Option<PathBuf>) -> Result<PathBuf> {
    match given {
        Some(path) => Ok(path),
        None => which::which("rex").context("no `rex` on PATH; pass --rex"),
    }
}

fn server_address(given: Option<String>) -> Result<String> {
    if let Some(address) = given.or_else(|| std::env::var("REX_SERVER").ok()) {
        return Ok(address);
    }
    let socket = default_socket()?;
    let path = socket.to_string_lossy();
    Ok(format!(
        "unix://{}",
        percent_encoding::utf8_percent_encode(&path, &PATH_ESCAPES)
    ))
}

#[cfg(target_os = "macos")]
fn default_socket() -> Result<PathBuf> {
    Ok(home()?.join("Library/Application Support/rex/server.sock"))
}

/// Without a runtime directory Rex puts the socket in a place that has changed between Rex
/// releases, so it is not guessed.
#[cfg(target_os = "linux")]
fn default_socket() -> Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("rex/server.sock"))
        .context("XDG_RUNTIME_DIR is not set to an absolute path; pass --server or set REX_SERVER")
}

const PATH_ESCAPES: percent_encoding::AsciiSet = percent_encoding::CONTROLS
    .add(b' ')
    .add(b'%')
    .add(b'?')
    .add(b'#');

mod task;
#[cfg(test)]
mod tests;
