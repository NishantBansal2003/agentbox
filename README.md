# agentbox

Agentbox checks a job directory for a coding agent. It does not start
the agent or modify the workspace.

## Check a job

Create a directory containing `PROMPT.md` and `job.toml`. Put the task
instructions in `PROMPT.md`. For example, if the project is in a sibling
directory named `myproject`, use this `job.toml`.

```toml
agent = "claude"

[workspace]
path = "../myproject"
```

Run the check from the agentbox repository with Rust 2024 support.

```sh
cargo run -- check ./my-job
```

Both settings are required. Unknown keys are rejected. The agent must
be `claude` or `codex`. The workspace must be an existing directory.
Relative paths start at the job directory. Absolute paths and paths
starting with `~/` also work.

The check verifies that `PROMPT.md` is a file. It does not evaluate the
instructions or check whether the agent is installed.

See [AGENTS.md](AGENTS.md) for contribution guidelines.
