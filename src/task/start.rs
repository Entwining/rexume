use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::caller::Caller;
use super::{NewTask, caller, register};
use crate::event::Queue;
use crate::rex::{Rex, items, require_str};
use crate::store::Store;

pub struct Remote {
    pub host: String,
    pub session: String,
    pub revision: String,
}

pub struct Launch<'a> {
    pub scope: Option<&'a str>,
    pub remote: Option<Remote>,
    pub key: &'a str,
    pub title: &'a str,
    pub cwd: &'a Path,
    pub tab: Option<&'a str>,
    pub once: bool,
    pub result_file: Option<&'a Path>,
    pub keep_pane: bool,
    pub meta: &'a str,
    pub command: &'a [String],
}

impl Launch<'_> {
    pub(super) fn task<'a>(&'a self, block: &'a str) -> NewTask<'a> {
        NewTask {
            worker: block,
            scope: self.scope,
            title: self.title,
            result_file: self.result_file,
            keep_pane: self.keep_pane,
            meta: self.meta,
        }
    }
}

fn reservation(store: &Store, owner: &Caller, key: &str) -> Result<Option<String>> {
    Ok(store
        .conn()
        .query_row(
            "SELECT task_id FROM task_start
         WHERE owner_runtime = ?1 AND owner_native_id = ?2 AND request_key = ?3",
            params![owner.runtime.as_str(), owner.native_id, key],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn lookup(dir: &Path, key: &str) -> Result<Value> {
    let store = Store::open(dir)?;
    let owner = caller(&store)?;
    let id = reservation(&store, &owner, key)?;
    Ok(json!({"version":1,"id":id}))
}

pub(super) fn check_key(store: &Store, owner: &Caller, key: &str) -> Result<()> {
    if let Some(id) = reservation(store, owner, key)? {
        bail!("start key already reserved for task {id}; inspect it before starting more work");
    }
    Ok(())
}

fn mute(rex: &mut Rex, session: &str, window: &str) -> Result<()> {
    let list = rex.call("session.list_clients", &json!({"session_id":session}))?;
    for client in items(&list, "/clients") {
        if client["info"]["kind"] != "app" || client["connection_state"] == "lost" {
            continue;
        }
        let id = require_str(client, "/client_id")?;
        if let Err(e) = rex.call(
            "client.perform",
            &json!({
                "client_id":id, "session_id":session, "action":"client.tab.mute",
                "args":{"window_id":window,"muted":true}
            }),
        ) {
            eprintln!("rexume: could not mute {window} on {id}: {e}");
        }
    }
    Ok(())
}

pub(super) fn create(
    owner: &mut Caller,
    session: &str,
    id: &str,
    spec: &Launch<'_>,
    command: Value,
    host: Option<&str>,
) -> Result<(String, Option<String>)> {
    let mut block = json!({
        "flavor":"com.superlogical.terminal.shell", "label":spec.title,
        "options":{"cwd":spec.cwd,"command":command,
                   "exit":{"on_completion":false}}
    });
    if let Some(host) = host {
        block["host"] = json!(host);
    }
    if let Some(tab) = spec.tab {
        let reply = owner.rex.call(
            "session.new_window",
            &json!({
                "session_id":session, "idempotency_key":id, "window_label":tab,
                "focus":false, "layout":{"block":block}
            }),
        )?;
        let window = require_str(&reply, "/window_id")?;
        if let Err(e) = mute(&mut owner.rex, session, &window) {
            eprintln!("rexume: could not mute {window}: {e}");
        }
        Ok((require_str(&reply, "/block_ids/0")?, Some(window)))
    } else {
        block["session_id"] = json!(session);
        block["idempotency_key"] = json!(id);
        let reply = owner.rex.call("session.new_block", &block)?;
        Ok((require_str(&reply, "/block_id")?, None))
    }
}

fn worker_socket() -> Result<(tempfile::TempDir, PathBuf, UnixListener)> {
    let temp = tempfile::Builder::new()
        .prefix("start-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .context("failed to create a temporary directory for the worker socket")?;
    let socket = temp.path().join("s");
    ensure!(socket.to_str().is_some(), "worker socket path is not UTF-8");
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("failed to bind worker socket at `{}`", socket.display()))?;
    Ok((temp, socket, listener))
}

const READY: Duration = Duration::from_secs(30);

pub(super) fn reserve(
    store: &mut Store,
    owner: &Caller,
    id: &str,
    spec: &Launch<'_>,
) -> Result<()> {
    let tx = store.write()?;
    let reserved = tx.execute(
        "INSERT INTO task_start (owner_runtime, owner_native_id, request_key, task_id, release_on_result)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
        params![owner.runtime.as_str(), owner.native_id, spec.key, id, spec.once],
    )?;
    if reserved == 1 {
        super::scope::attach(&tx, owner, spec.scope, id)?;
    }
    tx.commit()?;
    if reserved == 0 {
        check_key(store, owner, spec.key)?;
        bail!("cannot reserve task {id}");
    }
    Ok(())
}

pub fn start(dir: &Path, id: &str, spec: &Launch<'_>) -> Result<Value> {
    ensure!(
        !spec.key.trim().is_empty() && spec.key.len() <= 128,
        "start key must be 1 to 128 bytes"
    );
    ensure!(!spec.command[0].is_empty(), "empty program name");
    if let Some(remote) = &spec.remote {
        return super::remote::start(dir, id, spec, remote);
    }
    ensure!(
        spec.cwd.is_dir() && spec.cwd.to_str().is_some(),
        "invalid working directory"
    );
    if spec.result_file.is_none() {
        crate::install::check_followed(dir, spec.command)?;
    }
    let mut store = Store::open(dir)?;
    let mut owner = caller(&store)?;
    check_key(&store, &owner, spec.key)?;
    if let Some(path) = spec.result_file {
        ensure!(
            matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "choose an unused result file"
        );
        ensure!(
            path.parent().is_some_and(Path::is_dir),
            "result directory does not exist"
        );
    }
    let session = owner.local_session()?;
    let (_temp, socket, listener) = worker_socket()?;
    let queue = &mut Queue::new()?;
    queue.read(listener.as_fd(), 0)?;
    reserve(&mut store, &owner, id, spec)?;
    let (block, window) = create(
        &mut owner,
        &session,
        id,
        spec,
        json!([std::env::current_exe()?, "worker", socket]),
        None,
    )
    .with_context(|| format!("creating worker for task {id}"))?;
    let mut launch = || -> Result<()> {
        ensure!(
            !queue.wait(Some(READY))?.is_empty(),
            "worker did not connect"
        );
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(READY))?;
        stream.set_write_timeout(Some(READY))?;
        let mut hello = String::new();
        BufReader::new((&stream).take(1024)).read_line(&mut hello)?;
        let (pane, pid): (String, i64) = serde_json::from_str(&hello)?;
        ensure!(pane == block, "wrong worker pane");
        register::register(
            &mut store,
            &mut owner,
            &spec.task(&block),
            id,
            Some((pid, &session, window.as_deref())),
        )?;
        // Only the bound launcher gets argv. EOF before a complete frame cancels the launch.
        let mut frame = serde_json::to_vec(&(spec.cwd, spec.command))?;
        frame.push(b'\n');
        stream.write_all(&frame)?;
        // A successful exec closes the socket. A rejected executable reports its error first.
        let mut error = String::new();
        stream.read_to_string(&mut error)?;
        if !error.is_empty() {
            let note = format!("worker exec failed: {error}");
            let tx = store.write()?;
            super::outcome::evaluate(
                &tx,
                id,
                1,
                super::evidence::Evidence::Turn(Err(note.clone())),
            )?;
            tx.commit()?;
            bail!("{note}");
        }
        Ok(())
    };
    launch().with_context(|| format!("task {id}, pane {block}; inspect before retrying"))?;
    Ok(json!({"version":1,"id":id,"worker":block}))
}

pub fn worker(socket: &Path) -> Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    writeln!(
        stream,
        "{}",
        json!([std::env::var("REX_BLOCK")?, std::process::id()])
    )?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    ensure!(line.ends_with('\n'), "task start ended before registration");
    let (cwd, argv): (String, Vec<String>) = serde_json::from_str(&line)?;
    let (program, args) = argv.split_first().context("empty command")?;
    let error = Command::new(program).args(args).current_dir(cwd).exec();
    write!(stream, "{error}")?;
    Err(error).context("worker exec failed")
}

#[test]
fn the_worker_socket_lives_in_a_private_temporary_directory() -> Result<()> {
    let (temp, _, _) = worker_socket()?;
    assert_eq!(
        temp.path().parent(),
        Some(std::path::absolute(std::env::temp_dir())?.as_path())
    );
    assert_eq!(temp.path().metadata()?.permissions().mode() & 0o777, 0o700);
    Ok(())
}
