use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::process::{Child, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{READY, Request, Server, VERSION};
use crate::event::Queue;
use crate::rex::Cli;

const LIMIT: usize = 8 << 20;

pub(super) fn send(io: &UnixStream, value: &impl Serialize) -> Result<()> {
    let mut writer = io;
    let body = serde_json::to_vec(value)?;
    ensure!(body.len() <= LIMIT, "remote frame too large");
    writer.write_all(&u32::try_from(body.len())?.to_be_bytes())?;
    writer.write_all(&body)?;
    Ok(())
}

pub(super) fn read<T: DeserializeOwned>(io: &UnixStream) -> Result<T> {
    let mut reader = io;
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let size = usize::try_from(u32::from_be_bytes(header))?;
    ensure!(size <= LIMIT, "remote frame too large");
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

pub(super) fn deadline(io: &UnixStream) -> Result<()> {
    io.set_write_timeout(Some(READY))?;
    io.set_read_timeout(Some(READY))?;
    Ok(())
}

struct Forward(Child);

impl Drop for Forward {
    fn drop(&mut self) {
        // Rex removes its tunnel block on interrupt. Bound cleanup even on a lost link.
        if let Ok(id) = i32::try_from(self.0.id()) {
            let _ = kill(Pid::from_raw(id), Signal::SIGINT);
        }
        let ended = || -> Result<bool> {
            let queue = &mut Queue::new()?;
            Ok(!queue.exit(i64::from(self.0.id()), 1)?
                || !queue
                    .wait(Some(std::time::Duration::from_secs(2)))?
                    .is_empty())
        };
        if !ended().unwrap_or(false) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub(super) struct Channel {
    pub io: UnixStream,
    _forward: Forward,
    _temp: tempfile::TempDir,
}

// A Rex host record ID places a pane. Only the server behind that record
// knows its own host and instance IDs.
pub(super) fn endpoint(local: &Cli, label: &str) -> Result<(String, Cli, Server)> {
    use crate::rex::{items, require_str, str_at};
    let list = local.call("hosts.list", &serde_json::json!({}))?;
    let mut matches = items(&list, "/hosts")
        .iter()
        .filter(|h| str_at(h, "/label") == Some(label));
    let host = matches.next().with_context(|| {
        format!("no paired Rex host is labelled `{label}`; `rex hosts` lists them")
    })?;
    ensure!(
        !label.trim().is_empty() && matches.next().is_none(),
        "ambiguous Rex host label"
    );
    let id = require_str(host, "/id")?;
    let endpoint = require_str(host, "/endpoints/0")?;
    ensure!(
        !endpoint.is_empty() && !endpoint.starts_with("ssh:") && !endpoint.contains('@'),
        "use a direct paired Rex host"
    );
    let remote = Cli {
        bin: local.bin.clone(),
        endpoint,
    };
    let server = Server::read(&remote)?;
    if let Some(expected) = str_at(host, "/host_id") {
        ensure!(server.host == expected, "paired Rex host changed");
    }
    Ok((id, remote, server))
}

pub(super) fn check_session(session: &str) -> Result<()> {
    ensure!(
        session
            .strip_prefix("session:")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "an explicit executor session ID is required for the Rex socket forward"
    );
    Ok(())
}

fn executor_socket(cli: &Cli, host: &str, session: &str) -> Result<String> {
    let result = cli
        .command()
        .args([
            "do",
            "-s",
            session,
            "--json",
            "-e",
            r#"return assert(rex.exec.session({"/usr/bin/printenv","HOME"},{timeout=5}))"#,
        ])
        .stdin(Stdio::null())
        .output()?;
    ensure!(
        result.status.success(),
        "cannot run a command in {session} on `{host}`; pass one of its open sessions, which \
         `rex -S '{host}' ls` lists, as --channel-session"
    );
    let response: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    let home = response["output"]
        .as_str()
        .context("no executor home")?
        .trim_end_matches(['\r', '\n']);
    ensure!(
        response["ok"] == true && home.starts_with('/') && !home.contains([':', '\r', '\n']),
        "invalid executor home"
    );
    Ok(format!("{home}/.local/state/rexume/remote.sock"))
}

/// Checks what the executor's daemon says of itself before it is sent anything. Rex opens the
/// forward whether or not anything listens at its other end, so a daemon that is not running, or
/// that no Rexume of this version runs, shows only as a connection that ends.
pub(super) fn greeted(
    greeting: Result<(String, Server)>,
    host: &str,
    current: &Server,
) -> Result<()> {
    let here = env!("CARGO_PKG_VERSION");
    let (version, server) = greeting.with_context(|| {
        format!(
            "Rexume on `{host}` did not answer; `rexume --version` there must print {here}, as \
             here, and `rexume install` there starts its daemon"
        )
    })?;
    ensure!(
        version == VERSION,
        "`{host}` runs Rexume {} and this machine {here}; both need the same version",
        version.rsplit('/').next().unwrap_or(&version)
    );
    ensure!(
        server == *current,
        "Rexume on `{host}` follows another Rex server than the one paired here"
    );
    Ok(())
}

impl Channel {
    pub fn open(
        local: &Cli,
        host: &str,
        session: &str,
        expected: &Server,
        request: &Request,
    ) -> Result<Self> {
        let (_, cli, current) = endpoint(local, host)?;
        ensure!(
            current == *expected
                || (matches!(request, Request::Follow { .. }) && current.host == expected.host),
            "Rex executor changed"
        );
        check_session(session)?;
        let socket = executor_socket(&cli, host, session)?;
        let temp = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let path = temp.path().join("s");
        ensure!(
            !path.as_os_str().as_encoded_bytes().contains(&b':'),
            "invalid socket directory"
        );
        let queue = &mut Queue::new()?;
        ensure!(queue.file(temp.path(), 1)?, "cannot watch socket directory");
        let mut command = cli.command();
        command
            .args(["forward", "new", "-s", session, "-L"])
            .arg(format!("{}:{socket}", path.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let forward = Forward(command.spawn()?);
        ensure!(
            queue.exit(i64::from(forward.0.id()), 2)?,
            "Rex forward exited"
        );
        let until = Instant::now() + READY;
        while !path.exists() {
            let left = until.saturating_duration_since(Instant::now());
            ensure!(
                !left.is_zero() && !queue.wait(Some(left))?.iter().any(|event| event.token == 2),
                "Rex could not establish the remote socket forward"
            );
        }
        // The socket name appears at bind(), before listen(). No request
        // has reached the executor until this connection succeeds.
        let io = match UnixStream::connect(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                let pause = until
                    .saturating_duration_since(Instant::now())
                    .min(std::time::Duration::from_millis(20));
                ensure!(
                    !queue
                        .wait(Some(pause))?
                        .iter()
                        .any(|event| event.token == 2),
                    "Rex closed the forward before listening"
                );
                UnixStream::connect(&path)?
            }
            result => result?,
        };
        deadline(&io)?;
        greeted(read(&io), host, &current)?;
        send(&io, request)?;
        Ok(Self {
            io,
            _forward: forward,
            _temp: temp,
        })
    }
}
