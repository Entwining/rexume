use std::path::PathBuf;

use anyhow::{Context, Result};

#[derive(clap::Args)]
pub struct Server {
    /// The rex executable
    ///
    /// Defaults to the first `rex` on PATH.
    #[arg(long, value_name = "PATH")]
    pub rex: Option<PathBuf>,
    /// The server address
    ///
    /// Defaults to REX_SERVER, then to the socket of the server the Rex app starts on macOS, or
    /// `$XDG_RUNTIME_DIR/rex/server.sock` on Linux.
    #[arg(long, value_name = "ADDRESS")]
    pub server: Option<String>,
    /// Ignored, accepted because a job that an earlier install wrote still passes it
    #[arg(long, hide = true, value_name = "COLOR")]
    theme_foreground: Option<String>,
    /// Ignored, as `--theme-foreground`
    #[arg(long, hide = true, value_name = "COLOR")]
    theme_background: Option<String>,
}

impl Server {
    pub fn warn_ignored(&self) {
        if self.theme_foreground.is_some() || self.theme_background.is_some() {
            log::warn!(
                "--theme-foreground and --theme-background are ignored: Rexume no longer creates \
                 terminals; run `rexume install` again to drop them from the job"
            );
        }
    }
}

pub fn rex_path(given: Option<PathBuf>) -> Result<PathBuf> {
    match given {
        Some(path) => Ok(path),
        None => which::which("rex").context("no `rex` on PATH; pass --rex"),
    }
}

pub fn server_address(given: Option<String>) -> Result<String> {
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
    Ok(super::home()?.join("Library/Application Support/rex/server.sock"))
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
