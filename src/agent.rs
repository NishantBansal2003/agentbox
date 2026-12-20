//! Define supported agent CLIs and their command arguments.

use std::fmt;
use std::process::Command;
use uuid::Uuid;

/// Use `ChatGPT` subscription auth for Codex login, start and resume.
const CHATGPT_LOGIN: &str = "forced_login_method=chatgpt";
/// Store Codex login in the guest home for later invocations.
const CODEX_STORE: &str = "cli_auth_credentials_store=file";
/// Facts about the guest that every agent needs, so task prompts can stay
/// free of Agentbox details.
const ENVIRONMENT_NOTE: &str = "You are running inside an Agentbox virtual \
machine. HTTPS connections pass through a proxy whose certificate authority \
this machine trusts in /etc/ssl/certs/ca-certificates.crt. Containers and \
Docker builds do not trust it until you give them that file, for example as \
a read-only volume or by copying it into the image. /tmp is memory-backed and \
cleared when the machine stops, so keep lasting work elsewhere.";

/// Provider identity and CLI conventions shared by the manifest and supervisor.
#[derive(Clone, Copy)]
pub enum Agent {
    /// Anthropic Claude Code.
    Claude,
    /// Codex CLI.
    Codex,
}

impl Agent {
    /// Use one list for parsing names and reporting accepted values.
    const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    /// Resolve a provider name from a manifest or supervisor argument.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.name() == name)
    }

    /// List the accepted provider names for validation errors.
    pub fn choices() -> String {
        Self::ALL.map(|agent| format!("'{agent}'")).join(" or ")
    }

    /// Open the provider's first-party subscription sign-in flow.
    pub fn login_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "login", "--claudeai"],
            Self::Codex => &[
                "login",
                "-c",
                CHATGPT_LOGIN,
                "-c",
                CODEX_STORE,
                "--device-auth",
            ],
        }
    }

    /// Continue a validated session using Claude's flag or Codex's subcommand.
    pub fn resume(self, command: &mut Command, session: Uuid) {
        let id = session.to_string();
        match self {
            Self::Claude => command.args(self.start_args()).arg("--resume").arg(id),
            Self::Codex => command.args([
                "exec",
                "resume",
                "-c",
                CHATGPT_LOGIN,
                "-c",
                CODEX_STORE,
                "--ignore-user-config",
                "--skip-git-repo-check",
                "--dangerously-bypass-approvals-and-sandbox",
                "--json",
                &id,
                "-",
            ]),
        };
    }

    /// Configure a fresh turn with a prompt on stdin and JSON events on stdout.
    pub fn start_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "-p",
                "--dangerously-skip-permissions",
                "--setting-sources",
                "",
                "--strict-mcp-config",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            Self::Codex => &[
                "exec",
                "-c",
                CHATGPT_LOGIN,
                "-c",
                CODEX_STORE,
                "--ignore-user-config",
                // An empty copy workspace may start without a Git checkout.
                "--skip-git-repo-check",
                "--dangerously-bypass-approvals-and-sandbox",
                "--json",
                "-",
            ],
        }
    }

    /// Add the guest environment note through the provider's system
    /// instructions. Both CLIs accept these options before their other
    /// arguments, including Codex's `exec` subcommand.
    pub fn apply_environment_note(self, command: &mut Command) {
        match self {
            Self::Claude => command.arg("--append-system-prompt").arg(ENVIRONMENT_NOTE),
            Self::Codex => command.arg("-c").arg(format!(
                "developer_instructions={}",
                serde_json::to_string(ENVIRONMENT_NOTE).expect("a string serializes as JSON")
            )),
        };
    }

    /// Apply a reasoning effort override using the provider's CLI option.
    pub fn apply_effort(self, command: &mut Command, effort: &str) {
        match self {
            Self::Claude => command.arg(format!("--effort={effort}")),
            Self::Codex => command
                .arg("-c")
                .arg(format!("model_reasoning_effort={effort}")),
        };
    }

    /// The executable name also identifies the provider in manifests, run
    /// metadata and checkpoints.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

impl fmt::Display for Agent {
    /// Display the provider name used in configuration.
    ///
    /// # Errors
    ///
    /// Propagates formatter write failures.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}
