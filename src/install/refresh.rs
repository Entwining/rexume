use std::path::Path;

use anyhow::Result;

use super::extension::EXTENSIONS;
use super::{Agent, Dirs, Record, agy, claude_plugin, hook, skill};

/// What a starting daemon does to the integrations, each with what it is called in the log. An
/// upgrade reaches each agent here, since a daemon starts after every one.
///
/// An agent the record has not seen is set up as install would, once, where the daemon can write
/// the whole integration: an extension, or a plugin with its skill. After that only a file install
/// wrote is replaced, so one the user removed stays removed, and a disabled agent is left alone.
/// Hooks in the user's own settings and the Claude Code plugin's registration stay with install.
pub fn refresh_integrations(
    dirs: &Dirs,
    state_dir: &Path,
) -> Vec<(&'static str, Result<&'static str>)> {
    let (record, recorded) = match Record::load(state_dir) {
        Ok(Some(record)) => (record, true),
        Ok(None) => (Record::before_record(), false),
        Err(e) => return vec![("integrations", Err(e))],
    };
    let mut out = Vec::new();
    let mut new = Vec::new();
    let mut whole = |agent: Agent, name, run: &dyn Fn(bool) -> Result<&'static str>| {
        if record.is_disabled(agent) {
            return;
        }
        let create = !record.is_seen(agent);
        let outcome = run(create);
        if create && outcome.as_ref().is_ok_and(|outcome| *outcome != "skipped") {
            new.push(agent);
        }
        out.push((name, outcome));
    };
    for extension in &EXTENSIONS {
        whole(extension.agent, extension.name, &|create| {
            extension.refresh(dirs, create)
        });
    }
    whole(Agent::Agy, "agy plugin", &|create| {
        agy::refresh(dirs, create)
    });
    if !record.is_disabled(Agent::Claude) {
        out.push(("Claude Code plugin", claude_plugin::refresh(dirs)));
        out.push(("Claude Code turn hooks", hook::refresh_claude_hooks(dirs)));
    }
    match skill::refresh(dirs, &|agent| !record.is_disabled(agent), &new) {
        Ok([(_, agents), (_, claude)]) => {
            out.push(("skill stub in `~/.agents/skills`", Ok(agents)));
            out.push(("skill stub in Claude Code's skills", Ok(claude)));
        }
        Err(e) => out.push(("skill stubs", Err(e))),
    }
    if !recorded || !new.is_empty() {
        out.push(("record of integrations", see(state_dir, &new)));
    }
    out
}

/// Reads the record again, so that what an install or uninstall wrote meanwhile stays.
fn see(state_dir: &Path, new: &[Agent]) -> Result<&'static str> {
    let mut record = Record::load(state_dir)?.unwrap_or_else(Record::before_record);
    for agent in new {
        record.see(*agent);
    }
    record.save(state_dir)?;
    Ok("unchanged")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::{Install, install, left_alone, uninstall};
    use super::*;

    struct Home {
        dir: tempfile::TempDir,
    }

    impl Home {
        fn new(agents: &[&str]) -> Result<Self> {
            let home = Self {
                dir: tempfile::tempdir()?,
            };
            for agent in agents {
                std::fs::create_dir_all(home.dir.path().join(agent))?;
            }
            Ok(home)
        }

        fn dirs(&self) -> Dirs {
            Dirs::new(self.dir.path())
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join(".local/state/rexume")
        }

        fn path(&self, file: &str) -> PathBuf {
            self.dir.path().join(file)
        }

        /// What the daemon did to each integration it names.
        fn refresh(&self) -> Result<Vec<(&'static str, &'static str)>> {
            refresh_integrations(&self.dirs(), &self.state())
                .into_iter()
                .map(|(name, outcome)| Ok((name, outcome?)))
                .filter(|outcome| !matches!(outcome, Ok((_, "skipped" | "absent"))))
                .collect()
        }

        /// Never without `agents`, which would load the job.
        fn install(&self, agents: &[Agent]) -> Result<serde_json::Value> {
            let options = Install {
                exe: PathBuf::new(),
                rex: PathBuf::new(),
                server: String::new(),
                path: String::new(),
                env: Vec::new(),
            };
            install(&self.dirs(), &options, agents, &self.state())
        }
    }

    const PI: &str = ".pi/agent/extensions/rexume.ts";
    const AGY: &str = ".gemini/config/plugins/rexume/plugin.json";
    const STUB: &str = ".agents/skills/rexume/SKILL.md";

    #[test]
    fn an_upgrade_sets_up_a_newly_supported_agent_once() -> Result<()> {
        // An installation from before the record: Pi's extension was removed by the user.
        let home = Home::new(&[".pi/agent", ".gemini/antigravity-cli"])?;
        assert_eq!(
            home.refresh()?,
            [
                ("agy plugin", "created"),
                ("skill stub in `~/.agents/skills`", "created"),
                ("record of integrations", "unchanged")
            ]
        );
        assert!(home.path(AGY).exists());
        assert!(!home.path(PI).exists());
        assert_eq!(
            std::fs::read_to_string(home.path(STUB))?,
            crate::skill::STUB
        );

        std::fs::remove_dir_all(home.path(".gemini/config/plugins/rexume"))?;
        std::fs::remove_file(home.path(STUB))?;
        assert_eq!(home.refresh()?, [], "a removed plugin is not written back");
        assert!(!home.path(AGY).exists() && !home.path(STUB).exists());
        Ok(())
    }

    #[test]
    fn an_agent_set_up_after_install_gets_its_extension_and_stub_once() -> Result<()> {
        let home = Home::new(&[".omp/agent"])?;
        home.install(&[Agent::Omp])?;
        std::fs::create_dir_all(home.path(".pi/agent"))?;
        assert_eq!(
            home.refresh()?,
            [
                ("Pi extension", "created"),
                ("omp extension", "unchanged"),
                ("skill stub in `~/.agents/skills`", "created"),
                ("record of integrations", "unchanged"),
            ]
        );
        std::fs::remove_file(home.path(PI))?;
        std::fs::remove_file(home.path(STUB))?;
        assert_eq!(home.refresh()?, [("omp extension", "unchanged")]);
        assert!(!home.path(PI).exists() && !home.path(STUB).exists());
        Ok(())
    }

    #[test]
    fn agy_keeps_one_current_skill_across_upgrades_and_partial_uninstalls() -> Result<()> {
        let home = Home::new(&[".gemini/antigravity-cli"])?;
        home.install(&[Agent::Agy])?;
        let old = home.path(".gemini/config/plugins/rexume/skills/rexume/SKILL.md");
        std::fs::create_dir_all(old.parent().unwrap())?;
        std::fs::remove_file(home.path(STUB))?;
        std::fs::write(&old, "<!-- Written by `rexume install`, old -->")?;
        home.refresh()?;
        assert!(!home.path(STUB).exists());
        assert_eq!(std::fs::read_to_string(&old)?, crate::skill::STUB);

        std::fs::create_dir_all(home.path(".pi/agent"))?;
        home.refresh()?;
        assert!(!old.exists() && agy::installed(&home.dirs())?);
        uninstall(&home.dirs(), "", &[Agent::Pi], &home.state())?;
        assert_eq!(
            std::fs::read_to_string(home.path(STUB))?,
            crate::skill::STUB
        );
        uninstall(&home.dirs(), "", &[Agent::Agy], &home.state())?;
        home.refresh()?;
        assert!(!home.path(STUB).exists() && !home.path(AGY).exists());
        Ok(())
    }

    #[test]
    fn removing_agy_keeps_a_linked_skill_that_pi_reads() -> Result<()> {
        let home = Home::new(&[".pi/agent", ".gemini/antigravity-cli", ".agents"])?;
        let skills = home.path(".gemini/config/plugins/rexume/skills");
        std::fs::create_dir_all(&skills)?;
        std::os::unix::fs::symlink(&skills, home.path(".agents/skills"))?;
        home.install(&[Agent::Pi, Agent::Agy])?;
        home.refresh()?;
        uninstall(&home.dirs(), "", &[Agent::Agy], &home.state())?;
        assert_eq!(
            std::fs::read_to_string(home.path(STUB))?,
            crate::skill::STUB
        );
        Ok(())
    }

    #[test]
    fn an_agent_removed_alone_stays_out_until_it_is_installed_again() -> Result<()> {
        let home = Home::new(&[".pi/agent", ".config/opencode"])?;
        home.install(&[Agent::Pi, Agent::Opencode])?;
        assert!(home.path(PI).exists() && home.path(STUB).exists());

        let out = uninstall(&home.dirs(), "", &[Agent::Pi], &home.state())?;
        assert_eq!(out["pi_extension"], "removed");
        assert_eq!(out["opencode_plugin_note"], "not selected");
        assert_eq!(
            (&out["agents_skill"], &out["agents_skill_note"]),
            (&"kept".into(), &"`~/.config/opencode` reads it".into())
        );
        assert_eq!(
            home.refresh()?,
            [
                ("OpenCode plugin", "unchanged"),
                ("skill stub in `~/.agents/skills`", "unchanged")
            ]
        );
        let record = Record::load(&home.state())?.unwrap();
        assert_eq!(
            left_alone(&[], &record)[Agent::Pi as usize].as_deref(),
            Some("disabled by `rexume uninstall --agent pi`"),
            "an install of every agent leaves it out"
        );

        let out = uninstall(&home.dirs(), "", &[Agent::Opencode], &home.state())?;
        assert_eq!(
            out["agents_skill"], "removed",
            "no agent that reads it is left"
        );
        assert_eq!(home.refresh()?, []);

        let out = home.install(&[Agent::Pi])?;
        assert_eq!(
            (&out["pi_extension"], &out["agents_skill"]),
            (&"created".into(), &"created".into())
        );
        assert_eq!(out["opencode_plugin_note"], "not selected");
        assert_eq!(
            Record::load(&home.state())?.unwrap().disabled(),
            ["opencode"]
        );
        Ok(())
    }
}
