use std::path::PathBuf;

/// Carries the identity of the job's definition into its daemon's environment, since neither
/// launchd nor systemd tells install which definition the running job was loaded from, and the
/// daemon can rewrite the file without reloading the job.
pub(super) const DEFINITION_VAR: &str = "REXUME_JOB_DEFINITION";

pub struct Install {
    pub exe: PathBuf,
    pub rex: PathBuf,
    pub server: String,
    /// Install's own `PATH`, so that the daemon starts the same `codex` the user does.
    pub path: String,
    /// The runtimes' variables install read, so that the daemon resolves their directories as
    /// install did and refreshes the files install wrote there.
    pub env: Vec<(String, String)>,
}

impl Install {
    pub(super) fn arguments(&self) -> [String; 6] {
        [
            self.exe.to_string_lossy().into_owned(),
            "daemon".to_owned(),
            "--rex".to_owned(),
            self.rex.to_string_lossy().into_owned(),
            "--server".to_owned(),
            self.server.clone(),
        ]
    }

    /// Takes `PATH` and the runtimes' variables from the environment of a definition install wrote.
    pub(super) fn with_environment(
        mut self,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Self> {
        let mut path = None;
        for (key, value) in env {
            match key.as_str() {
                "PATH" => path = Some(value),
                DEFINITION_VAR => {}
                _ => self.env.push((key, value)),
            }
        }
        self.path = path?;
        Some(self)
    }
}

/// FNV-1a, which gives the same value in every build, unlike std's hashers, so that install agrees
/// with a definition another version wrote.
pub(super) fn definition_id(definition: &[u8]) -> String {
    let hash = definition
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// Whether the job's daemon was started from the definition `id` names.
pub(super) fn runs(pid: Option<i64>, id: &str) -> bool {
    pid.and_then(|pid| u32::try_from(pid).ok())
        .and_then(crate::proc::launch)
        .is_some_and(|launch| launch.var(DEFINITION_VAR) == Some(id))
}
