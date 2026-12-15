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

The shell validates the job first and starts in `/workspace`. By default
the project is read-only. To experiment on a writable copy, run

```sh
cargo run -- shell --copy ./my-job
```

**Edits disappear when the shell exits.** Each run copies the project,
including hidden files, from read-only `/source` into a fresh `tmpfs`
at `/workspace`. The copy must fit in that memory-backed filesystem.
If copying fails, the shell does not start.

## Keep edits between shells

Run this command again to reopen the same writable copy.

```sh
cargo run -- shell --persist ./my-job
```

The first run copies the project into `/workspace/project` in a Docker
volume. Later runs start there with your edits intact. Changes in the
original project remain visible at `/source` and are never merged into
the copy. If the initial copy fails, the next run retries from scratch.

Agentbox prints the volume name. It depends on the canonical paths of
the job and source directories. Moving either selects a different
volume. Reusing both paths reopens the previous copy. The volume stays
on disk after the shell exits. To discard its contents permanently,
stop all shells using it and run `docker volume rm <volume-name>`.

## Shell restrictions

In all modes, `/PROMPT.md` is read-only and nested mounts are excluded.
Docker runs without external networking, drops all capabilities and
removes the container on exit. The shell also accepts piped commands.

Choose a trusted project directory. Files in it, including hidden files,
are visible to the shell. Read-only mounts do not prevent interaction
with Unix sockets in that directory. The shell does not set resource
limits. Mount paths must be UTF-8 without commas, double quotes or line
breaks.

See [AGENTS.md](AGENTS.md) for contribution guidelines.
