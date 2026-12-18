# Agentbox

Agentbox runs Claude Code and Codex in local Gondolin VMs. Keep
instructions and results in a task directory. Use a private workspace
for isolated edits or a dedicated host checkout for live edits and commits.

- **Isolation** — Read-only references, explicit writable shares, VM
  resource settings, and private subscription credentials.
- **Recovery** — Stop and resume a task on its retained disk. Reuse
  provider sessions and recover from failed turns and quota limits.
- **Monitoring** — Use the local dashboard, health report and retained logs.
- **Review** — Read results in the task directory or open the build
  checkout on the host.

[Usage guide](docs/USAGE.md) · [Example task](docs/example/) · [Contributing](AGENTS.md) · [MIT License](LICENSE)

The Rust CLI validates input and manages the task lifecycle. A small
Node.js bridge calls the Gondolin SDK and runs the supervisor inside
the guest. Tests cover CLI lifecycle, provider recovery and the guest
boundary with disposable fixtures.
