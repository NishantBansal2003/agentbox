# agentbox

Agentbox validates jobs and opens a Docker shell to inspect their inputs.
It does not run a coding agent yet.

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

## Inspect a job

Use a local Docker daemon. Pull Alpine once, then open a shell from the
agentbox repository.

```sh
docker pull alpine:3.23
cargo run -- shell ./my-job
```

The shell validates the job first and starts in `/workspace`. The project
and `/PROMPT.md` are read-only bind mounts. Nested mounts are excluded.
Docker runs without external networking, drops all capabilities and
removes the container on exit. The shell also accepts piped commands.

Choose a trusted project directory. Files in it, including hidden files,
are visible to the shell. Read-only mounts do not prevent interaction
with Unix sockets in that directory. The shell does not set resource
limits. Mount paths must be UTF-8 without commas, double quotes or line
breaks.

See [AGENTS.md](AGENTS.md) for contribution guidelines.
