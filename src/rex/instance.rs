use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::relay::peer_pid;
use super::{Cli, require_str, str_at};

const FILE: &str = "server.json";

#[derive(Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub host: Option<String>,
}

/// What tells one server process from the next without a request: a server creates its socket's
/// file when it starts, and a connection names the process that listens on it.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Listener {
    device: u64,
    inode: u64,
    changed: (i64, i64),
    pid: i32,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    listener: Listener,
    instance: Instance,
}

impl Cli {
    /// An answer is kept only when the server's own `pid` is the listener's, so a server whose
    /// socket another process listens on is asked every time.
    pub fn instance(&self, state_dir: &Path) -> Result<Instance> {
        let listener = self.listener();
        if let Some(listener) = &listener
            && let Some(answer) = kept(state_dir)
            && answer.listener == *listener
        {
            return Ok(answer.instance);
        }
        let status = self.call("server.status", &json!({}))?;
        let instance = Instance {
            id: require_str(&status, "/instance_id")?,
            host: str_at(&status, "/host_id").map(str::to_owned),
        };
        let Some(listener) = listener.filter(|listener| {
            status.get("pid").and_then(Value::as_i64) == Some(i64::from(listener.pid))
        }) else {
            return Ok(instance);
        };
        let answer = Answer { listener, instance };
        if let Err(e) = keep(state_dir, &answer) {
            log::warn!("failed to write `{FILE}` in the state directory: {e:#}");
        }
        Ok(answer.instance)
    }

    fn listener(&self) -> Option<Listener> {
        let socket = self.socket_path()?;
        let file = std::fs::metadata(&socket).ok()?;
        let pid = peer_pid(&UnixStream::connect(&socket).ok()?).ok()?;
        Some(Listener {
            device: file.dev(),
            inode: file.ino(),
            changed: (file.ctime(), file.ctime_nsec()),
            pid,
        })
    }
}

fn kept(state_dir: &Path) -> Option<Answer> {
    serde_json::from_slice(&std::fs::read(state_dir.join(FILE)).ok()?).ok()
}

/// Whole through a rename, since commands in other panes read it meanwhile.
fn keep(state_dir: &Path, answer: &Answer) -> Result<()> {
    let mut partial = tempfile::NamedTempFile::new_in(state_dir)?;
    serde_json::to_writer(&mut partial, answer)?;
    partial.persist(state_dir.join(FILE))?;
    Ok(())
}
