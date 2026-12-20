# Agentbox

Agentbox runs Claude Code or Codex in a local VM, without permission prompts.
Give it a task and a workspace, and it works in the background. You can stop
it, resume it, and review the results when it's done.

## Goal

Let agents run long tasks unattended, such as following a build plan, fixing
and testing code, or auditing a codebase, without putting the host at risk.
Inside the VM the agent can install and run anything. Outside it:

- Your credentials and sockets never enter the VM, so the agent can't use your
  accounts.
- It sees only the workspace and the read-only references you share.
- It writes only to the task's output folder, plus the checkout in host mode.
- Network is limited to HTTP and HTTPS, and host services are blocked.
- Memory, CPU, and disk stay within the limits you set.

## Get started

[Usage](docs/USAGE.md) covers setup, the guest image, and running a task. Copy
the [example task](docs/example/) to begin your own.

## License

[MIT](LICENSE)
