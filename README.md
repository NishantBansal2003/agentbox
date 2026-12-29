# Agentbox

Agentbox lets [Claude Code](https://github.com/anthropics/claude-code) or
[Codex](https://github.com/openai/codex) work on its own inside a Linux VM on
your machine. You describe a job, start it in the background and come back
later to the results. It suits work that takes hours or needs a lot of
freedom, such as building a feature from a spec and fuzzing it overnight.

## Features

- Lets the agent install tools, start Docker and run anything without asking
- Shares only the folders you choose, and by default gives the agent a
  [private copy](docs/USAGE.md#build-a-feature-from-a-spec) of your project
- Waits out usage limits, and lets you
  [resume](docs/USAGE.md#pause-and-resume) a run that was interrupted
- Shows progress, blockers and VM activity in a
  [local dashboard](docs/USAGE.md#watch-the-run)
- Runs each task in its own [QEMU](https://www.qemu.org) VM through
  [Gondolin](https://github.com/earendil-works/gondolin)

## Example

Say you want to add SHRINCS, the post-quantum signature scheme drafted in
[BIP 363](https://github.com/bitcoin/bips/pull/2407), to your Rust library.
Here's what you might ask the agent to do overnight.

```text
Read /refs/bips/bip-0363.md and add SHRINCS signature verification to this
Rust library. Make test signatures with the BIP's Python code. Accept every
valid one and reject it after changing any single bit. Save the test output
in $AGENTBOX_OUT/tests.txt and a patch with all your changes in
$AGENTBOX_OUT/shrincs.patch. Create $AGENTBOX_OUT/DONE only after the tests
pass and both files are saved.
```

`/refs/bips` is your checkout of the BIPs, shared read-only so the agent
can't change the spec it works from. For a different kind of job, see the
[sample audit of a Lightning node](docs/example/PROMPT.md).

## Get started

You need an x86-64 Linux machine with KVM and a Claude or ChatGPT
subscription.

1. [Install Agentbox](docs/USAGE.md#set-up).
2. [Build the guest image](docs/USAGE.md#build-or-update-the-guest-image).
3. [Create the task folder](docs/USAGE.md#build-a-feature-from-a-spec),
   `build-shrincs`, with your settings and prompt.
4. Sign in for this task, start it and follow along if you like.

```sh
agentbox login build-shrincs
agentbox start build-shrincs
agentbox logs --follow build-shrincs
```

The patch and test results appear in `build-shrincs/out/`. Once you've
[reviewed them](docs/USAGE.md#review-and-apply-the-patch), you can
[clean up](docs/USAGE.md#clean-up).

## Security

The VM protects your machine, not what you put into it. **The agent can read
its own subscription sign-in and every folder you share, and it can reach any
public website.** Only give it code you trust, and keep secrets out of shared
folders. The architecture overview lists
[what the VM can and can't reach](docs/ARCHITECTURE.md#the-vm-boundary).

## Documentation

| If you want to | Read |
| --- | --- |
| Follow the example step by step | [Usage guide](docs/USAGE.md) |
| Get better results from the agent | [Write a useful prompt](docs/USAGE.md#write-a-useful-prompt) |
| Share more folders or change CPU, memory and disk | [Settings](docs/USAGE.md#settings) |
| Try a command in the VM | [Open a shell](docs/USAGE.md#open-a-shell) |
| Fix a problem | [When something goes wrong](docs/USAGE.md#when-something-goes-wrong) |
| Understand how it works | [Architecture](docs/ARCHITECTURE.md) |
| Run or add tests | [Testing](docs/TESTING.md) |

## License

[MIT](LICENSE)

## AI Use Disclaimer

This codebase has been built with the support of coding agents.
