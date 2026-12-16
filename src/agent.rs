//! Define supported agent CLIs and their command arguments.

use std::fmt;
use std::process::Command;
use uuid::Uuid;

/// An agent CLI supported by Agentbox.
#[derive(Clone, Copy)]
pub enum Agent {
    /// Anthropic Claude Code.
    Claude,
    /// Codex CLI.
    Codex,
}

impl Agent {
    const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    /// Resolve a provider name from a manifest or container argument.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.name() == name)
    }

    /// List the accepted provider names for validation errors.
    pub fn choices() -> String {
        Self::ALL.map(|agent| format!("'{agent}'")).join(" or ")
    }

    /// The executable name also identifies the provider in manifests, Docker
    /// metadata and checkpoints.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Arguments for interactive authentication.
    pub fn login_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "login"],
            Self::Codex => &["login", "--device-auth"],
        }
    }

    /// Arguments for a new turn with a prompt on stdin and structured output.
    pub fn start_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["-p", "--output-format", "stream-json", "--verbose"],
            Self::Codex => &["exec", "--json", "-"],
        }
    }

    /// Add the arguments to continue a validated provider session.
    ///
    /// Claude resumes with a flag on the original command. Codex has a separate
    /// `exec resume` subcommand with its own argument layout.
    pub fn resume(self, command: &mut Command, args: &[String], session: Uuid) {
        let id = session.to_string();
        match self {
            Self::Claude => command.args(args).arg("--resume").arg(id),
            Self::Codex => command.args(["exec", "resume", "--json", &id, "-"]),
        };
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}
