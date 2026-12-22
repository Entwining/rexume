use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::fs::{Mode, OFlags};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, tcgetattr};
use serde_json::{Value, json};

use crate::common::{REXUME, Running, wait_until};

pub mod control;
mod host;
pub mod quit;
mod resume;

const WAIT: Duration = Duration::from_secs(20);

pub fn agent(log: &Path) -> [String; 3] {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/it/acp/agent.pl");
    ["/usr/bin/perl", script, log.to_str().unwrap()].map(str::to_owned)
}

/// A prompt the scripted agent acts on.
pub fn script(steps: &Value) -> String {
    json!({ "do": steps }).to_string()
}

pub fn lines(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The messages the agent has read that answer its request `id`.
pub fn replies(log: &Path, id: &str) -> Vec<Value> {
    let mut read = lines(log);
    read.retain(|message| message["id"] == id);
    read
}

/// The texts of the prompts the agent has read.
pub fn prompts(log: &Path) -> Vec<String> {
    lines(log)
        .iter()
        .filter(|message| message["method"] == "session/prompt")
        .map(|message| {
            message["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Publishes a control as `rexume task answer` and `rexume task cancel` do: whole, since a host that
/// reads it half written does not look again.
pub fn publish_intent(path: &Path, option: Option<&str>) {
    let new = path.with_extension("new");
    std::fs::write(&new, json!({ "option": option, "at": 0 }).to_string()).unwrap();
    std::fs::rename(new, path).unwrap();
}

/// Runs its arguments with standard input as the controlling terminal, as a pane's program has it.
/// macOS revokes that terminal at the program's exit, so a test cannot read its settings then.
const IN_TERMINAL: &str = "POSIX::setsid(); ioctl(STDIN, shift, 0) or die $!; exec @ARGV";
const TIOCSCTTY: &str = if cfg!(target_os = "macos") {
    "536900705"
} else {
    "21518"
};

/// `rexume acp` on a terminal of its own, outside Rex.
struct Host {
    process: Running,
    person: File,
    terminal: OwnedFd,
    settings: String,
    shown: Arc<Mutex<Vec<u8>>>,
    state: PathBuf,
    log: PathBuf,
    dir: Rc<tempfile::TempDir>,
}

impl Host {
    fn start(prompt: Option<&str>) -> Self {
        Self::run(prompt, |log| agent(log).into())
    }

    fn start_with_controlling_terminal() -> Self {
        let mut program = Command::new("/usr/bin/perl");
        program.args(["-MPOSIX", "-e", IN_TERMINAL, TIOCSCTTY, REXUME]);
        Self::spawn(program, None, |log| agent(log).into())
    }

    /// Starts the host with the command that `agent` gives for the agent's log.
    fn run(prompt: Option<&str>, agent: impl Fn(&Path) -> Vec<String>) -> Self {
        Self::spawn(Command::new(REXUME), prompt, agent)
    }

    fn spawn(program: Command, prompt: Option<&str>, agent: impl Fn(&Path) -> Vec<String>) -> Self {
        let dir = Rc::new(tempfile::tempdir().unwrap());
        let mut args: Vec<String> = prompt.map(str::to_owned).into_iter().collect();
        args.push("--".to_owned());
        args.extend(agent(&dir.path().join("log")));
        Self::open(program, dir, &args)
    }

    fn open(mut program: Command, dir: Rc<tempfile::TempDir>, args: &[String]) -> Self {
        let (state, log) = (dir.path().join("state"), dir.path().join("log"));
        let person = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&person).unwrap();
        unlockpt(&person).unwrap();
        let name = ptsname(&person, Vec::new()).unwrap();
        let terminal =
            rustix::fs::open(&name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).unwrap();
        let settings = settings(&terminal);
        let process = program
            .args(["acp", "--state-dir"])
            .arg(&state)
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal.try_clone().unwrap())
            .spawn()
            .unwrap();
        let person = File::from(person);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut screen, all) = (person.try_clone().unwrap(), Arc::clone(&shown));
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n @ 1..) = screen.read(&mut bytes) {
                all.lock().unwrap().extend_from_slice(&bytes[..n]);
            }
        });
        Self {
            process: Running(process),
            person,
            terminal,
            settings,
            shown,
            state,
            log,
            dir,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn type_in(&mut self, keys: &str) {
        self.person.write_all(keys.as_bytes()).unwrap();
    }

    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().unwrap()).into_owned()
    }

    fn wait_shown(&self, text: &str) {
        wait_until(text, WAIT, || self.shown().contains(text).then_some(()));
    }

    fn wait_prompts(&self, count: usize) -> Vec<String> {
        wait_until("the agent to read its prompts", WAIT, || {
            Some(prompts(&self.log)).filter(|prompts| prompts.len() >= count)
        })
    }

    fn record_path(&self) -> Option<PathBuf> {
        std::fs::read_dir(self.state.join("acp"))
            .ok()?
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == "jsonl"))
    }

    fn record(&self) -> Vec<Value> {
        self.record_path().map(|p| lines(&p)).unwrap_or_default()
    }

    fn agent_pid(&self) -> u32 {
        let started = |line: &Value| line["type"] == "session";
        let session = self.record().into_iter().rfind(started).unwrap();
        u32::try_from(session["pid"].as_u64().unwrap()).unwrap()
    }

    fn wait_end(&self, turn: u64) -> Value {
        wait_until("the end of a turn", WAIT, || {
            self.record()
                .into_iter()
                .find(|line| line["type"] == "end" && line["turn"] == turn)
        })
    }

    /// What `rexume task send` leaves in the conversation's inbox.
    fn send(&self, id: &str, text: &str) -> PathBuf {
        let record = wait_until("the record", WAIT, || self.record_path());
        let inbox = self
            .state
            .join("acp/inbox")
            .join(record.file_stem().unwrap());
        wait_until("the inbox", WAIT, || inbox.exists().then_some(()));
        let new = inbox.join(format!(".{id}"));
        std::fs::write(&new, json!({ "text": text }).to_string()).unwrap();
        std::fs::rename(new, inbox.join(format!("{id}.json"))).unwrap();
        inbox.join(format!("{id}.accepted"))
    }

    fn replies(&self, id: &str) -> Vec<Value> {
        replies(&self.log, id)
    }

    fn wait_reply(&self, id: &str) -> Value {
        wait_until("a reply", WAIT, || self.replies(id).pop())
    }

    /// The `permission` line of the request presented as number `count`.
    fn wait_request(&self, count: usize) -> Value {
        wait_until("a permission request", WAIT, || {
            self.record()
                .into_iter()
                .filter(|line| line["type"] == "permission")
                .nth(count - 1)
        })
    }

    fn control(&self, file: &str) -> PathBuf {
        let record = self.record_path().unwrap();
        self.state
            .join("acp/control")
            .join(record.file_stem().unwrap())
            .join(file)
    }

    fn intend(&self, operation: &str, option: Option<&str>) {
        publish_intent(&self.control(&format!("{operation}.intent")), option);
    }

    fn wait_control(&self, file: &str) -> Value {
        wait_until(file, WAIT, || {
            serde_json::from_slice(&std::fs::read(self.control(file)).ok()?).ok()
        })
    }

    fn signal(&self, signal: &str) {
        let pid = self.process.0.id().to_string();
        let sent = Command::new("kill").args(["-s", signal, &pid]).status();
        assert!(sent.unwrap().success());
    }

    fn exit_code(&mut self) -> Option<i32> {
        wait_until("the host to exit", WAIT, || {
            self.process.0.try_wait().unwrap()
        })
        .code()
    }

    /// Whether the terminal has the settings it had before the host started.
    fn reads_lines(&self) -> bool {
        settings(&self.terminal) == self.settings
    }
}

/// All of them as text, since `Termios` cannot be compared, without `PENDIN`: macOS can set that
/// one itself when a terminal returns to reading lines.
fn settings(terminal: &OwnedFd) -> String {
    let mut settings = tcgetattr(terminal).unwrap();
    settings.local_modes.remove(LocalModes::PENDIN);
    format!("{settings:?}")
}
