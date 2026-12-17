# agentbox

Agentbox runs Claude Code and Codex in local Docker containers. Keep
instructions and results together in a task directory. For scanning, use
a private workspace. For project builds, use a dedicated
host checkout so edits and commits are visible locally.

- **Isolation** — Read-only references and CPU, memory, and process
  limits. Agents have direct outbound network access. Host credentials
  stay outside the container, and model requests use subscription sign-in.
- **Recovery** — Stop a sandbox and restart it to continue unfinished work.
  Retry failed turns, continue agent sessions, and wait for quota resets.
- **Monitoring** — View sandbox state, container details, and agent
  activity in a local dashboard. Use `health` to diagnose stalls,
  resource pressure, and reported blockers. Use `logs` to view output
  captured from the Agentbox sandbox.
- **Review** — Read scan artifacts in the task directory or open the
  build checkout directly on the host.

[Usage guide](docs/USAGE.md) · [Example task](docs/example/) · [Contributing](AGENTS.md) · [MIT License](LICENSE)

## Project Structure

```text
src/
  main.rs             # CLI entry point and command dispatch
  commands.rs         # Shared command errors and command modules
  commands/           # CLI arguments and handlers
  config.rs           # Task configuration and workspace validation
  agent.rs            # Login, start, and resume arguments for each agent CLI
  sandbox.rs          # Docker container lifecycle and workspace mounts
  runner.rs           # Supervision, retries, and quota waits
  runner/             # Session checkpoints, provider events, and subprocesses
  dashboard.rs        # Local dashboard for task status and usage
  diagnostics.rs      # Health reports and blocker detection
docs/
  USAGE.md            # Setup and usage guide
  example/            # Commented run.toml and a sample PROMPT.md
images/
  workbench/          # Dockerfile with Claude Code, Codex, and Git
scripts/
  check.sh            # Formatting, lint, build, and test checks
tests/
  cli/                # CLI integration tests with a fake Docker command
  recovery.rs         # Supervisor tests with fake agent commands
.github/workflows/    # Continuous integration
```
