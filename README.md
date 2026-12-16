# agentbox

Agentbox runs Claude Code and Codex in local Docker containers. Keep
instructions and results together in a task directory. For scanning, use
an isolated copy of the project. For project builds, use a dedicated
host checkout so edits and commits are visible locally.

- **Isolation** — Read-only references and CPU, memory, and process
  limits. Agents can reach their providers.
- **Recovery** — Stop a sandbox and restart it to continue unfinished work.
  Retry failed turns, continue agent sessions, and wait for quota resets.
- **Monitoring** — View sandbox state, container details, and agent
  activity in a local dashboard. Use `health` to diagnose stalls,
  resource pressure, and reported blockers. Use `logs` to view output
  captured from the Agentbox sandbox.
- **Review** — Read scan artifacts in the task directory or open the
  build checkout directly on the host.

[Usage guide](USAGE.md) · [Contributing](AGENTS.md) · [MIT License](LICENSE)
