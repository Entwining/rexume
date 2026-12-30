use std::path::Path;

use anyhow::Result;

use super::file::{physical, remove_empty_dir};
use super::{Dirs, Outcome, refresh_file, remove_file, remove_file_and_dir, skill, write};
use crate::skill::STUB;

const MANIFEST: &str = r#"{"name":"rexume","description":"Written by rexume install"}
"#;
const HOOKS: &str = r#"{
  "Written by rexume install": {
    "PreInvocation": [{"type": "command", "command": "rexume report agy", "timeout": 5}],
    "Stop": [{"type": "command", "command": "rexume report agy", "timeout": 5}]
  }
}
"#;
const PLUGIN: &str = ".gemini/config/plugins/rexume";

const SKILL: &str = "skills/rexume/SKILL.md";

pub(super) fn installed(dirs: &Dirs) -> Result<bool> {
    let dir = dirs.home.join(PLUGIN);
    Ok(
        std::fs::read(dir.join("plugin.json"))? == MANIFEST.as_bytes()
            && std::fs::read(dir.join("hooks.json"))? == HOOKS.as_bytes(),
    )
}

fn compatible(path: &Path, ours: impl Fn(&str) -> bool) -> Result<bool> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(ours(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn ours(text: &str) -> bool {
    text.contains("\"Written by rexume install\"")
}

fn conflict(dir: &Path) -> Result<Option<Outcome>> {
    let safe = compatible(&dir.join("plugin.json"), ours)?
        && compatible(&dir.join("hooks.json"), ours)?
        && compatible(&dir.join(SKILL), skill::is_ours)?;
    Ok((!safe).then(|| {
        (
            "kept",
            Some("another agy plugin uses the name rexume".into()),
        )
    }))
}

pub(super) fn install(dirs: &Dirs) -> Result<Outcome> {
    if !dirs.agy.usable().is_ok_and(Path::is_dir) {
        return Ok((
            "skipped",
            Some("`~/.gemini/antigravity-cli` does not exist".into()),
        ));
    }
    let dir = dirs.home.join(PLUGIN);
    if let Some(kept) = conflict(&dir)? {
        return Ok(kept);
    }
    // An upgrade may still have just the plugin copy if the shared skill was removed.
    let skill = refresh_file(&dir.join(SKILL), STUB.as_bytes(), skill::is_ours)?;
    let hooks = write(&dir.join("hooks.json"), HOOKS.as_bytes())?;
    let manifest = write(&dir.join("plugin.json"), MANIFEST.as_bytes())?;
    let result = if manifest == "created" {
        "created"
    } else if manifest == "unchanged" && hooks == "unchanged" && skill != "updated" {
        "unchanged"
    } else {
        "updated"
    };
    Ok((result, None))
}

/// Leaves a plugin that is missing unless `create`.
pub(super) fn refresh(dirs: &Dirs, create: bool) -> Result<&'static str> {
    if !create && !dirs.home.join(PLUGIN).join("plugin.json").exists() {
        return Ok("absent");
    }
    Ok(install(dirs)?.0)
}

pub(super) fn remove_duplicate(dirs: &Dirs) -> Result<()> {
    let dir = dirs.home.join(PLUGIN);
    if dir.join(SKILL).is_file() && dir.join("plugin.json").is_file() && conflict(&dir)?.is_none() {
        remove_stub(dirs, &dir)?;
    }
    Ok(())
}

fn remove_stub(dirs: &Dirs, dir: &Path) -> Result<Outcome> {
    let path = dir.join(SKILL);
    // Only the shared skill's uninstaller knows which other agents still read this file.
    if path.is_file() && physical(&path)? == physical(&dirs.home.join(".agents").join(SKILL))? {
        return Ok(("kept", Some("shared skill".into())));
    }
    let stub = remove_file_and_dir(&path, skill::is_ours)?;
    if stub.0 == "removed" {
        remove_empty_dir(&dir.join("skills"))?;
    }
    Ok(stub)
}

pub(super) fn uninstall(dirs: &Dirs) -> Result<Outcome> {
    let dir = dirs.home.join(PLUGIN);
    if let Some(kept) = conflict(&dir)? {
        return Ok(kept);
    }
    let stub = remove_stub(dirs, &dir)?;
    let hooks = remove_file(&dir.join("hooks.json"), ours)?;
    let manifest = remove_file_and_dir(&dir.join("plugin.json"), ours)?;
    Ok([manifest, hooks, stub]
        .into_iter()
        .find(|o| o.0 != "absent")
        .unwrap_or(("absent", None)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_keeps_user_hooks_and_foreign_files() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dirs = Dirs::new(home.path());
        assert_eq!(install(&dirs)?.0, "skipped");
        std::fs::create_dir_all(home.path().join(".gemini/antigravity-cli"))?;
        let dir = home.path().join(PLUGIN);
        std::fs::create_dir_all(&dir)?;
        let user = home.path().join(".gemini/config/hooks.json");
        std::fs::write(&user, "{}")?;
        assert_eq!(install(&dirs)?.0, "created");
        assert_eq!(install(&dirs)?.0, "unchanged");
        assert!(!dir.join(SKILL).exists());
        std::fs::write(dir.join("hooks.json"), HOOKS.replace("timeout", "old"))?;
        assert_eq!(install(&dirs)?.0, "updated");
        std::fs::write(dir.join("hooks.json"), "{}")?;
        assert_eq!(uninstall(&dirs)?.0, "kept");
        assert!(dir.join("plugin.json").exists());
        std::fs::write(dir.join("hooks.json"), HOOKS)?;
        assert_eq!(uninstall(&dirs)?.0, "removed");
        assert!(!dir.exists());
        assert_eq!(std::fs::read_to_string(&user)?, "{}");
        std::fs::create_dir_all(&dir)?;
        let other = dir.join("plugin.json");
        std::fs::write(&other, "{}")?;
        assert_eq!(install(&dirs)?.0, "kept");
        assert_eq!(uninstall(&dirs)?.0, "kept");
        assert_eq!(std::fs::read_to_string(other)?, "{}");
        Ok(())
    }
}
