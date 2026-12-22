use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Value, json};

pub mod claude;
mod server;

pub use server::{SHELL, Server, rex_bin};

pub const REXUME: &str = env!("CARGO_BIN_EXE_rexume");

pub fn rexume(args: &[&str], vars: &[(&str, &str)], stdin: &str) -> Output {
    let mut child = Command::new(REXUME)
        .args(args)
        .env_clear()
        .envs(vars.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

pub struct Running(pub Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn poll<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn wait_until<T>(what: &str, timeout: Duration, check: impl FnMut() -> Option<T>) -> T {
    poll(timeout, check).unwrap_or_else(|| panic!("timed out waiting for {what}"))
}

pub struct Daemon {
    child: Option<Child>,
    pub log: PathBuf,
}

impl Daemon {
    pub fn start(server: &Server, state: &Path) -> Self {
        Self::start_with(server, state, &[("RUST_LOG", "info")])
    }

    pub fn start_with(server: &Server, state: &Path, vars: &[(&str, &str)]) -> Self {
        Self::spawn(
            &server.dir,
            Path::new(REXUME),
            state,
            &rex_bin(),
            &server.endpoint(),
            vars,
        )
    }

    fn spawn(
        dir: &Path,
        exe: &Path,
        state: &Path,
        rex: &Path,
        endpoint: &str,
        vars: &[(&str, &str)],
    ) -> Self {
        use std::os::unix::process::CommandExt;
        let log = state.with_extension("log");
        let child = Command::new(exe)
            .args(["daemon", "--state-dir"])
            .arg(state)
            .arg("--rex")
            .arg(rex)
            .args(["--server", endpoint])
            .env_clear()
            .env("HOME", dir.join("home"))
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .envs(vars.iter().copied())
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .unwrap(),
            )
            .spawn()
            .unwrap();
        Self {
            child: Some(child),
            log,
        }
    }

    pub fn waiting(dir: &Path, exe: &Path, server: &Path, script: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let rex = dir.join("fake-rex");
        std::fs::write(&rex, format!("#!/bin/sh\ncat >/dev/null\n{script}")).unwrap();
        std::fs::set_permissions(&rex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = dir.join("state");
        let mut daemon = Self::spawn(
            dir,
            exe,
            &state,
            &rex,
            &format!("unix://{}", server.display()),
            &[],
        );
        // Binding precedes the watches. Closing an unexpected connection requires the event loop.
        let wait = Duration::from_secs(5);
        let mut stream = wait_until("the daemon socket", wait, || {
            UnixStream::connect(state.join("daemon.sock")).ok()
        });
        // On macOS, setting a read timeout can fail if the daemon already closed its end.
        stream.set_nonblocking(true).unwrap();
        let bytes = wait_until("the daemon to close the connection", wait, || match stream
            .read(&mut [0])
        {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
            result => Some(result.unwrap()),
        });
        assert_eq!(bytes, 0);
        assert!(daemon.try_wait().is_none(), "{}", daemon.log());
        daemon
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().expect("a running daemon").id()
    }

    pub fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.as_mut()?.try_wait().unwrap()
    }

    pub fn adapter(&self) -> Option<u32> {
        self.log().lines().rev().find_map(|line| {
            line.split("started rex do as pid ")
                .nth(1)?
                .trim()
                .parse()
                .ok()
        })
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .stderr(Stdio::null())
                .status();
            let _ = child.wait();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
        if std::thread::panicking() {
            eprintln!("daemon log:\n{}", self.log());
        }
    }
}

pub fn children(pid: u32) -> Vec<(u32, String)> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ppid=,ucomm="])
        .output()
        .unwrap();
    assert!(output.status.success(), "ps: {}", output.status);
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let child: u32 = fields.next()?.parse().ok()?;
            let parent: u32 = fields.next()?.parse().ok()?;
            (parent == pid).then(|| (child, fields.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

pub fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn db(state: &Path) -> Connection {
    let conn = Connection::open(state.join("state.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn
}

pub fn query<T: rusqlite::types::FromSql>(state: &Path, sql: &str) -> Option<T> {
    use rusqlite::OptionalExtension;
    if !state.join("state.db").exists() {
        return None;
    }
    let conn = db(state);
    // The daemon creates the file before it applies the schema.
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    if version == 0 {
        return None;
    }
    conn.query_row(sql, [], |row| row.get(0))
        .optional()
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

pub fn shell_pids(server: &Server, state: &Path, session: &str, blocks: &[&str]) -> Vec<i64> {
    wait_until("the shells to be recorded", Duration::from_secs(20), || {
        blocks
            .iter()
            .map(|block| {
                let process = server
                    .try_call(
                        "block.method",
                        &json!({ "session_id": session, "block_id": block, "method": "process" }),
                    )
                    .ok()?;
                let foreground = &process["foreground"];
                // A login shell runs its profile's commands in the foreground first.
                let pid = foreground["pid"]
                    .as_i64()
                    .filter(|_| foreground["name"] == SHELL)?;
                query::<i64>(
                    state,
                    &format!(
                        "SELECT fg_pid FROM block WHERE lineage = '{block}' AND fg_pid IS NOT NULL"
                    ),
                )
                .filter(|recorded| *recorded == pid)
            })
            .collect()
    })
}

pub fn shell_block(label: &str, cwd: &Path) -> Value {
    json!({ "block": { "flavor": "com.superlogical.terminal.shell", "label": label,
                       "options": { "cwd": cwd } } })
}

/// macOS withholds a process's start environment, which Rexume reads, for its own binaries such as
/// `/usr/bin/perl`, but not for a copy signed by anyone else, as Claude Code is.
#[cfg(target_os = "macos")]
pub fn readable(dir: &Path, program: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    // Only the bytes: `codesign` intermittently failed with `Attribute not found` on a copy that
    // `fs::copy` made with the original's extended attributes.
    let copy = dir.join(Path::new(program).file_name().unwrap());
    std::fs::write(&copy, std::fs::read(program).unwrap()).unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let signed = Command::new("codesign")
        .args(["--sign", "-", "--force"])
        .arg(&copy)
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    copy
}

#[cfg(target_os = "linux")]
pub fn readable(_: &Path, program: &str) -> PathBuf {
    PathBuf::from(program)
}

// Keep the login shell itself in the foreground. An external sleep would make the pane busy.
pub fn slow_startup(dir: &Path) {
    if SHELL == "zsh" {
        std::fs::write(
            dir.join("home/.zlogin"),
            "zmodload zsh/datetime\nlocal t=$EPOCHREALTIME\nwhile (( EPOCHREALTIME - t < 3 )); do :; done\n",
        )
        .unwrap();
    } else {
        std::fs::write(
            dir.join("home/.bash_profile"),
            ". ~/.profile\nend=$((SECONDS + 3))\nwhile (( SECONDS < end )); do :; done\n",
        )
        .unwrap();
    }
}
