# Changelog

## 0.1.0-rc.1

This is the first release candidate of Agentbox, which runs Claude Code or
Codex unattended inside a Linux VM on your machine.

This build is for testing. The offline and signed-out VM tests pass, but
long runs with real accounts have had little testing. Please
[report problems](https://github.com/NishantBansal2003/agentbox/issues).

### What it does

- Gives the agent a VM where it can install tools and use Docker freely
- Shares only the folders you choose, with a private copy of your project by
  default
- Waits out usage limits, retries failed turns and resumes stopped runs
- Shows progress and blockers in a local dashboard
- Signs out and deletes a task's VM disks with `agentbox clean`

### Before you use it

This is an early release. Settings and saved tasks may change between 0.x
versions, so finish and clean up your tasks before upgrading.

The agent can read its own sign-in and everything you share, and it can reach
any public website. Only give it code you trust.
