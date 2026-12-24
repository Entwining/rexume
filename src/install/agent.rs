/// An agent install sets up, as `--agent` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Agent {
    Claude,
    Codex,
    Pi,
    Omp,
    Opencode,
    Agy,
}

impl Agent {
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::Codex,
        Self::Pi,
        Self::Omp,
        Self::Opencode,
        Self::Agy,
    ];

    /// The agents Rexume set up before it kept a record. In an installation without one, the
    /// daemon takes each as set up, so that an extension the user removed stays removed.
    pub(super) const BEFORE_RECORD: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Pi,
        Self::Omp,
        Self::Opencode,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::Opencode => "opencode",
            Self::Agy => "agy",
        }
    }
}
