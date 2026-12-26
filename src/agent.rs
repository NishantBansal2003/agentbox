//! Define supported agent CLIs and their command arguments.

use std::fmt;
use std::process::Command;
use uuid::Uuid;

/// Image settings that would select another credential or provider.
pub const REMOVE_ENV: [&str; 11] = [
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "OPENAI_BASE_URL",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];
/// Provider settings used for subscription login and every turn.
pub const SET_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
];

/// Use `ChatGPT` subscription auth for Codex login, start and resume.
const CHATGPT_LOGIN: &str = "forced_login_method=chatgpt";
/// Store Codex login in the guest home for later invocations.
const CODEX_STORE: &str = "cli_auth_credentials_store=file";
/// Resume inserts the subcommand after exec and the ID before stdin.
const CODEX_START: [&str; 10] = [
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
];
/// Facts about the guest that every agent needs, so task prompts can stay
/// free of Agentbox details.
const ENVIRONMENT_NOTE: &str = "You are running inside an Agentbox virtual \
machine. HTTPS connections pass through a proxy whose certificate authority \
this machine trusts in /etc/ssl/certs/ca-certificates.crt. Containers and \
Docker builds do not trust it until you give them that file, for example as \
a read-only volume or by copying it into the image. /tmp is memory-backed and \
cleared when the machine stops. Only $AGENTBOX_OUT is kept after cleanup. \
Save all results there, including patches, crashes and reproducers. Keep \
plans, notes, logs and build output in /workspace/scratch, which survives \
stops and resumes. Keep PROGRESS.md, BLOCKERS.md and DONE in $AGENTBOX_OUT. \
Before creating DONE, review $AGENTBOX_OUT, add missing results, keep every \
file the results refer to and remove leftover working files. Follow any \
file locations specified in the task prompt.";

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

    /// Use the same subscription settings for preflight and provider turns.
    pub fn command(self) -> Command {
        let mut command = Command::new(self.name());
        for name in REMOVE_ENV {
            command.env_remove(name);
        }
        command.envs(SET_ENV);
        command
    }

    /// Sign out through the installed CLI using the same store as login.
    pub fn logout_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "logout"],
            Self::Codex => &["logout", "-c", CODEX_STORE],
        }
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
            Self::Codex => {
                let [exec, ref options @ .., stdin] = CODEX_START;
                command
                    .args([exec, "resume"])
                    .args(options)
                    .arg(id)
                    .arg(stdin)
            }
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
            Self::Codex => &CODEX_START,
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
