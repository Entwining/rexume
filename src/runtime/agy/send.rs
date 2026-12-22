use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use nix::fcntl::OFlag;
use serde::Deserialize;

use crate::runtime::{Sent, Target};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Endpoint {
    pid: i64,
    http_port: u16,
    csrf_token: String,
}

// The file and even a parse error can contain the token. Neither belongs in a delivery note.
fn endpoint(dir: &Path, pid: i64) -> Result<Endpoint> {
    let mut found = None;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(port) = name
            .to_str()
            .and_then(|s| s.strip_prefix("cli_"))
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.parse::<u16>().ok())
        else {
            continue;
        };
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(entry.path())
        else {
            continue;
        };
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.mode() & 0o077 != 0
            || meta.uid() != nix::unistd::geteuid().as_raw()
        {
            continue;
        }
        if let Ok(endpoint) = serde_json::from_reader::<_, Endpoint>(file)
            && endpoint.pid == pid
            && endpoint.http_port == port
            && !endpoint.csrf_token.is_empty()
        {
            ensure!(found.is_none(), "multiple local endpoints for agy");
            found = Some(endpoint);
        }
    }
    found.context("no local endpoint for the pane's agy process")
}

pub fn send(target: &Target, text: &str) -> Result<Sent> {
    let pid = target.pid.context("missing agy process")?;
    let home = std::env::home_dir().context("HOME is not set")?;
    let endpoint = endpoint(&home.join(".gemini/antigravity-cli/daemon"), pid)?;
    ensure!(crate::proc::alive(pid), "agy has exited");
    let mut child = Command::new("agy")
        .args(["agentapi", "send-message", target.native_id, text])
        .env(
            "ANTIGRAVITY_LS_ADDRESS",
            format!("127.0.0.1:{}", endpoint.http_port),
        )
        .env("ANTIGRAVITY_CSRF_TOKEN", endpoint.csrf_token)
        .env("ANTIGRAVITY_CONVERSATION_ID", target.native_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start agy agentapi")?;
    Ok(match child.wait() {
        Ok(status) if status.success() => Sent::Handed,
        _ => Sent::Unknown("agy agentapi ran without confirming the send".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn delivery_needs_one_private_endpoint_of_the_right_process() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let write = |name: &str, pid: i64, port: u16, mode: u32| {
            let path = dir.path().join(name);
            fs::write(
                &path,
                serde_json::json!({
                    "pid": pid, "httpPort": port, "csrfToken": "fixture"
                })
                .to_string(),
            )?;
            fs::set_permissions(path, Permissions::from_mode(mode))
        };
        write("cli_1001.json", 2, 1001, 0o600)?;
        write("cli_1002.json", 1, 1002, 0o644)?;
        write("cli_1003.json", 1, 1004, 0o600)?;
        symlink("cli_1003.json", dir.path().join("cli_1004.json"))?;
        assert!(endpoint(dir.path(), 1).is_err());
        write("cli_1005.json", 1, 1005, 0o600)?;
        assert_eq!(endpoint(dir.path(), 1)?.http_port, 1005);
        write("cli_1006.json", 1, 1006, 0o600)?;
        assert!(endpoint(dir.path(), 1).is_err());
        Ok(())
    }
}
