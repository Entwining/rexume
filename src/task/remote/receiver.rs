//! Only the execution account can open this socket. Rex forwards it through an
//! authenticated connection. A pending grant expires with its original connection.
use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension};

use super::channel::{deadline, read, send};
use super::{Binding, Plan, READY, Receipt, Request, Server, VERSION, executor};
use crate::event::Queue;
use crate::store::Store;

pub(super) type Gates = Mutex<HashMap<String, mpsc::SyncSender<UnixStream>>>;

pub(crate) fn listen(dir: &Path) -> Result<()> {
    let metadata = dir.metadata()?;
    ensure!(
        metadata.uid() == nix::unistd::geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "remote receiver requires a private state directory"
    );
    let path = dir.join("remote.sock");
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_socket())
    {
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let dir = dir.to_owned();
    let gates = Arc::new(Gates::default());
    std::thread::Builder::new()
        .name("remote".into())
        .spawn(move || {
            for io in listener.incoming() {
                let Ok(io) = io else { break };
                // One connection holds one thread and one SQLite handle.
                if Arc::strong_count(&gates) > 128 {
                    log::warn!("too many executor connections");
                    continue;
                }
                let dir = dir.clone();
                let gates = Arc::clone(&gates);
                if let Err(error) = std::thread::Builder::new().spawn(move || {
                    if let Err(error) = serve(&io, &dir, &gates) {
                        log::warn!("remote channel: {error:#}");
                    }
                }) {
                    log::warn!("remote connection refused: {error}");
                }
            }
        })?;
    Ok(())
}

fn serve(io: &UnixStream, dir: &Path, gates: &Gates) -> Result<()> {
    deadline(io)?;
    let mut store = Store::open(dir)?;
    let server = store.conn().query_row(
        "SELECT host_id, instance_id FROM epoch WHERE id = (SELECT MAX(id) FROM epoch)
         AND ended_at IS NULL",
        [],
        |row| {
            Ok(Server {
                host: row.get(0)?,
                instance: row.get(1)?,
            })
        },
    )?;
    send(io, &(VERSION, &server))?;
    match read(io)? {
        Request::Prepare(plan) => {
            ensure!(
                plan.target == server && plan.source.host != server.host,
                "wrong executor"
            );
            prepare(io, &plan, gates, &store)
        }
        Request::Gate(id) => {
            let sender = gates
                .lock()
                .map_err(|_| anyhow!("launch lock failed"))?
                .remove(&id)
                .context("no pending grant")?;
            sender
                .send(io.try_clone()?)
                .map_err(|_| anyhow!("grant expired"))
        }
        Request::Follow { binding, after } => {
            // An instance change bars controls, but the same executor can still
            // return receipts for the immutable binding stored before the change.
            ensure!(binding.plan.target.host == server.host, "different host");
            check(store.conn(), &binding, &binding.plan.target)?;
            follow(io, &mut store, &binding.plan.operation, after)
        }
        Request::Control {
            binding,
            native_id,
            action,
            timeout,
        } => {
            check(store.conn(), &binding, &server)?;
            let state = executor::control(&store, &binding, &native_id, action, timeout)?;
            send(io, &state)
        }
    }
}

pub(super) fn check(conn: &Connection, binding: &Binding, server: &Server) -> Result<()> {
    ensure!(&binding.plan.target == server, "executor changed");
    let stored: String = conn.query_row(
        "SELECT binding FROM remote_execution WHERE operation = ?1",
        [&binding.plan.operation],
        |row| row.get(0),
    )?;
    ensure!(
        serde_json::from_str::<Binding>(&stored)? == *binding,
        "different execution"
    );
    Ok(())
}

pub(super) fn check_result(conn: &Connection, plan: &Plan) -> Result<()> {
    let file = plan.result_file.as_deref();
    crate::task::register::worker::refuse_shared_result(conn, file)?;
    // Leave lookup errors to the launcher, which may have different filesystem access.
    if let Some(path) = file
        && matches!(executor::canonical_result_parent(path), Ok(false))
    {
        anyhow::bail!(executor::RESULT_FILE_HINT);
    }
    Ok(())
}

pub(super) fn prepare(io: &UnixStream, plan: &Plan, gates: &Gates, store: &Store) -> Result<()> {
    // Avoid a stopped pane. The launcher still checks the path and reserves
    // it against concurrent starts.
    if let Err(error) = check_result(store.conn(), plan) {
        send(io, &Err::<(), _>(error.to_string()))?;
        return Err(error);
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let key = &plan.operation;
    {
        let mut gates = gates.lock().map_err(|_| anyhow!("launch lock failed"))?;
        ensure!(!gates.contains_key(key), "launch in progress");
        gates.insert(key.clone(), sender);
    }
    let ready = send(io, &Ok::<_, String>(())).and_then(|()| Ok(receiver.recv_timeout(READY)?));
    gates
        .lock()
        .map_err(|_| anyhow!("launch lock failed"))?
        .remove(key);
    let gate = ready?;
    send(&gate, plan)?;
    let hello: Result<Binding, String> = read(&gate)?;
    if let Ok(binding) = &hello {
        ensure!(binding.plan == *plan, "different launch");
        ensure!(
            binding.pid > 0 && binding.pid == i64::from(crate::rex::relay::peer_pid(&gate)?),
            "only the local launcher can receive this grant"
        );
        check(store.conn(), binding, &plan.target)?;
    }
    send(io, &hello)?;
    let binding = hello.map_err(anyhow::Error::msg)?;
    let grant: (Binding, Vec<String>) = read(io)?;
    ensure!(grant.0 == binding, "wrong launch grant");
    send(&gate, &grant)?;
    let accepted: String = read(&gate)?;
    send(io, &accepted)
}

pub(super) fn follow(
    io: &UnixStream,
    store: &mut Store,
    operation: &str,
    mut after: i64,
) -> Result<()> {
    let queue = &mut Queue::new()?;
    queue.read(io.as_fd(), 1)?;
    ensure!(
        queue.file(&store.dir().join("state.db-wal"), 2)?,
        "no executor log"
    );
    store.settle()?;
    loop {
        let mut statement = store.conn().prepare_cached(
            "SELECT sequence, event FROM remote_receipt WHERE operation = ?1 AND sequence > ?2
             ORDER BY sequence LIMIT 1",
        )?;
        let row = statement
            .query_row((operation, after), |row| {
                Ok((row.get(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        drop(statement);
        if let Some((sequence, event)) = row {
            let receipt = Receipt {
                operation: operation.to_owned(),
                sequence,
                event: serde_json::from_str(&event)?,
            };
            send(io, &receipt)?;
            after = receipt.sequence;
            if receipt.event.terminal() {
                return Ok(());
            }
            continue;
        }
        if queue.wait(None)?.iter().any(|f| f.token == 1 || f.gone) {
            return Ok(());
        }
        store.settle()?;
    }
}
