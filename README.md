# Agentbox

Agentbox runs Claude Code or Codex in a local Linux VM. Give it a prompt,
start it in the background and collect the results on your machine.

Try a dependency upgrade on a private copy of a project, reproduce a
failing test, or leave a build running overnight.

Agentbox has four design goals.

- Give the agent freedom to install tools and run commands inside the VM.
- Keep the rest of your host out of reach. You choose which folders to share.
- Let unattended work survive usage limits and restarts.
- Keep the results on your machine, ready to review.

By default, the agent can change your output folder but not your original
project. Host credentials and sockets stay private unless you share
sensitive files yourself. **The VM holds its own subscription sign-in.**
Code there can read it and send it or your files to any public HTTP or
HTTPS host.

After [setup](docs/USAGE.md#set-up), try an empty workspace.

```sh
mkdir hello
cat > hello/run.toml <<'EOF_TASK'
agent = "codex"
[gondolin]
sdk = "~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
image = "~/agentbox-guest"
EOF_TASK
echo 'Write hello to $AGENTBOX_OUT/message, then create $AGENTBOX_OUT/DONE.' > hello/PROMPT.md
agentbox login hello
agentbox start hello
agentbox logs --follow hello
```

Look for `hello/out/message`. The [usage guide](docs/USAGE.md) covers
sharing a project, watching progress and signing out. The
[architecture overview](docs/ARCHITECTURE.md) explains how it works.

[MIT license](LICENSE)
