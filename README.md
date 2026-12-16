# agentbox

Agentbox runs Claude Code and Codex in local Docker containers. Keep
instructions and results together in a run directory. The agent edits
a persistent copy of your project, leaving the original untouched.

- **Isolation** — Offline inspection shells, read-only references, and
  CPU, memory, and process limits. Agents can reach their providers.
- **Recovery** — Stop a sandbox and restart it to continue unfinished work.
  Retry failed turns, continue agent sessions, and wait for quota resets.
- **Monitoring** — View sandbox state, container details, and agent
  activity in a local dashboard. Use `health` to diagnose stalls,
  resource pressure, and reported blockers.
- **Review** — Inspect the original, try changes in a temporary copy,
  or open the agent's saved workspace.

[Usage guide](USAGE.md) · [Contributing](AGENTS.md) · [MIT License](LICENSE)
