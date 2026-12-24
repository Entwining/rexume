use std::path::{Path, PathBuf};

use anyhow::Result;

use super::dirs::Dir;
use super::{Agent, Dirs, Outcome, refresh_file, remove_file, remove_file_and_dir, write};
use crate::runtime::{omp, opencode, pi};

/// Every version of each extension starts with this, whatever follows it on the first line.
const WRITTEN_BY: &str = "// Written by `rexume install`";

pub(super) struct Extension {
    pub(super) name: &'static str,
    pub(super) agent: Agent,
    dir: fn(&Dirs) -> &Dir,
    text: &'static str,
    /// The extension's path in the agent's directory.
    file: &'static str,
    /// Whether the file's directory is install's own, which the runtime reads as one plugin.
    own_dir: bool,
}

pub(super) const PI_EXTENSION: Extension = Extension {
    name: "Pi extension",
    agent: Agent::Pi,
    dir: |dirs| &dirs.pi,
    text: pi::EXTENSION,
    file: "extensions/rexume.ts",
    own_dir: false,
};
pub(super) const OMP_EXTENSION: Extension = Extension {
    name: "omp extension",
    agent: Agent::Omp,
    dir: |dirs| &dirs.omp,
    text: omp::EXTENSION,
    file: "extensions/rexume.ts",
    own_dir: false,
};
pub(super) const OPENCODE_PLUGIN: Extension = Extension {
    name: "OpenCode plugin",
    agent: Agent::Opencode,
    dir: |dirs| &dirs.opencode,
    text: opencode::PLUGIN,
    file: "plugins/rexume/tui.ts",
    own_dir: true,
};

impl Extension {
    pub(super) fn installed(&self, dirs: &Dirs) -> Result<bool> {
        let dir = (self.dir)(dirs).usable().map_err(anyhow::Error::msg)?;
        Ok(std::fs::read(self.path(dir))? == self.text.as_bytes())
    }

    fn path(&self, agent: &Path) -> PathBuf {
        agent.join(self.file)
    }

    pub(super) fn install(&self, dirs: &Dirs) -> Result<Outcome> {
        let agent = match (self.dir)(dirs).usable() {
            Ok(agent) => agent,
            Err(note) => return Ok(("skipped", Some(note))),
        };
        if !agent.is_dir() {
            return Ok((
                "skipped",
                Some(format!("`{}` does not exist", dirs.show(agent))),
            ));
        }
        Ok((write(&self.path(agent), self.text.as_bytes())?, None))
    }

    /// Removes an extension an earlier install wrote, also from a directory install now leaves
    /// alone.
    pub(super) fn uninstall(&self, dirs: &Dirs) -> Result<Outcome> {
        let agent = match (self.dir)(dirs).known() {
            Ok(agent) => agent,
            Err(note) => return Ok(("skipped", Some(note))),
        };
        let path = self.path(agent);
        let ours = |text: &str| text.starts_with(WRITTEN_BY);
        if self.own_dir {
            remove_file_and_dir(&path, ours)
        } else {
            remove_file(&path, ours)
        }
    }

    /// Leaves a file install did not write, which `install` replaces, and one that is missing
    /// unless `create`.
    pub(super) fn refresh(&self, dirs: &Dirs, create: bool) -> Result<&'static str> {
        let Ok(agent) = (self.dir)(dirs).usable() else {
            return Ok("skipped");
        };
        let refreshed = refresh_file(&self.path(agent), self.text.as_bytes(), |text| {
            text.starts_with(WRITTEN_BY)
        })?;
        if refreshed != "absent" || !create {
            return Ok(refreshed);
        }
        Ok(self.install(dirs)?.0)
    }
}

pub(super) const EXTENSIONS: [Extension; 3] = [PI_EXTENSION, OMP_EXTENSION, OPENCODE_PLUGIN];

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn the_daemon_writes_a_missing_extension_only_when_asked_and_never_over_the_users() -> Result<()>
    {
        let home = tempfile::tempdir()?;
        let dirs = Dirs::new(home.path());
        let refresh = || -> Result<Vec<&'static str>> {
            EXTENSIONS.iter().map(|e| e.refresh(&dirs, true)).collect()
        };
        let path = |extension: &Extension| extension.path((extension.dir)(&dirs).known().unwrap());
        let pi_path = path(&PI_EXTENSION);
        let omp_path = path(&OMP_EXTENSION);
        assert_eq!(refresh()?, ["skipped", "skipped", "skipped"]);
        assert!(
            !pi_path.exists() && !omp_path.exists(),
            "an agent that is not set up gets no extension"
        );

        std::fs::create_dir_all(home.path().join(".pi/agent"))?;
        assert_eq!(refresh()?, ["created", "skipped", "skipped"]);
        std::fs::write(&pi_path, format!("{}, by an older version\n", WRITTEN_BY))?;
        assert_eq!(refresh()?, ["updated", "skipped", "skipped"]);
        assert_eq!(std::fs::read_to_string(&pi_path)?, pi::EXTENSION);
        assert!(!omp_path.exists());

        std::fs::create_dir_all(omp_path.parent().unwrap())?;
        std::fs::write(&omp_path, format!("{}, by an older version\n", WRITTEN_BY))?;
        let inode = std::fs::metadata(&pi_path)?.ino();
        assert_eq!(refresh()?, ["unchanged", "updated", "skipped"]);
        assert_eq!(std::fs::read_to_string(&omp_path)?, omp::EXTENSION);
        assert_eq!(
            std::fs::metadata(&pi_path)?.ino(),
            inode,
            "a current file is not replaced"
        );

        std::fs::remove_file(&pi_path)?;
        assert_eq!(
            PI_EXTENSION.refresh(&dirs, false)?,
            "absent",
            "a removed extension is not written back"
        );
        assert!(!pi_path.exists());
        assert_eq!(PI_EXTENSION.refresh(&dirs, true)?, "created");

        std::fs::write(&omp_path, "// the user's own extension\n")?;
        assert_eq!(refresh()?, ["unchanged", "kept", "skipped"]);
        assert_eq!(
            std::fs::read_to_string(&omp_path)?,
            "// the user's own extension\n"
        );
        Ok(())
    }

    #[test]
    fn uninstall_removes_the_opencode_plugins_directory_once_empty() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dirs = Dirs::new(home.path());
        std::fs::create_dir_all(home.path().join(".config/opencode"))?;
        let path = OPENCODE_PLUGIN.path(dirs.opencode.known().unwrap());
        let dir = path.parent().unwrap();

        OPENCODE_PLUGIN.install(&dirs)?;
        let other = dir.join("notes.md");
        std::fs::write(&other, "the user's\n")?;
        assert_eq!(OPENCODE_PLUGIN.uninstall(&dirs)?.0, "removed");
        assert!(!path.exists() && other.exists());

        std::fs::remove_file(&other)?;
        OPENCODE_PLUGIN.install(&dirs)?;
        assert_eq!(OPENCODE_PLUGIN.uninstall(&dirs)?.0, "removed");
        assert!(
            !dir.exists(),
            "OpenCode would load the directory as a plugin"
        );
        Ok(())
    }
}
