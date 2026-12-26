# Agentbox

Agentbox runs Claude Code or Codex in a local VM, without permission prompts.
Give it a task and a workspace, and it works in the background. You can stop
it, resume it, and review the results when it's done.

## Goal

Let agents run long-running tasks unattended, from following a build plan and fixing and testing code to auditing an entire codebase, without putting the host at risk.

Agentbox uses your Claude or ChatGPT subscription, automatically waits for usage limits to reset, retries failed turns, and resumes the same conversation after interruptions so agents can keep working without manual intervention.

Inside the VM the agent can install and run anything. Outside it:

- Agentbox doesn't share host credentials or sockets. `agentbox login` stores
  your subscription sign-in on the task's VM disk, where the agent can read it.
- It sees only the workspace and the read-only references you share.
- It writes only to the task's output folder, plus the checkout in host mode.
- Host services are blocked, but the VM can reach any public host over HTTP
  or HTTPS. Untrusted code could send your subscription sign-in or anything
  you share to an outside server.
- Memory, CPU, and disk stay within the limits you set.

## Get started

Agentbox needs Linux with KVM. [Usage](docs/USAGE.md) covers setup, the guest
image, and running a task. Copy the [example task](docs/example/) to begin your
own.

## License

[MIT](LICENSE)
