//! Shared guest input validation and provider environment policy.

use std::io;
use std::path::{Path, PathBuf};

/// Clear image-provided credentials before starting a provider.
pub const SUBSCRIPTION_ENV: &str = r"unset OPENAI_API_KEY CODEX_API_KEY CODEX_ACCESS_TOKEN OPENAI_BASE_URL
unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL CLAUDE_CODE_OAUTH_TOKEN
unset CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 ENABLE_CLAUDEAI_MCP_SERVERS=false
";

/// A task input cannot be shared safely.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("cannot resolve {path}: {source}")]
    Resolve { path: PathBuf, source: io::Error },
    #[error("cannot inspect sandbox input: {0}")]
    Inspect(#[from] io::Error),
    #[error("sandbox input contains a special file: {0}")]
    SpecialFile(PathBuf),
}

/// Reject special files such as host sockets before sharing a directory.
/// Walk directories without following symlinks.
///
/// # Errors
///
/// Returns an error if an entry cannot be read or is a special file.
pub fn check_tree(directory: &Path) -> Result<(), SandboxError> {
    let entries = std::fs::read_dir(directory).map_err(|source| SandboxError::Resolve {
        path: directory.into(),
        source,
    })?;
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            check_tree(&entry.path())?;
        } else if !kind.is_file() && !kind.is_symlink() {
            return Err(SandboxError::SpecialFile(entry.path()));
        }
    }
    Ok(())
}
