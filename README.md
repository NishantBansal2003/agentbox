# agentbox

Agentbox runs one command-line coding agent per job in a local Docker
container. Jobs are offline by default.

## Build the local workbench

The optional [workbench image](images/workbench/Dockerfile) includes
Python, Git, CA certificates and both agent CLIs. On Linux with a local
Docker daemon, standalone Linux executables in `~/.local/bin` and GNU
tar, run this from the repository root.

```sh
tar --dereference --create --file=- -C images/workbench Dockerfile \
    -C "$HOME/.local/bin" claude codex | docker build -t agentbox-workbench:local -
```

The build context contains only the Dockerfile and those two executables.
Use native binaries for the target architecture. Package-manager wrapper
scripts that need other files on the host will not work. The build
checks both versions offline. Rebuild after upgrading the host CLIs.
Set `image = "agentbox-workbench:local"` above `[workspace]` to use it.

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

## Choose tools and references

Set `image` before the first table in `job.toml` to use a trusted local
image. The default is `alpine:3.23`. Agentbox never pulls an image and
overrides its entrypoint with `/bin/sh`. Writable modes also need
`cp -RP`, `mktemp` and `mv -T`.

```toml
agent = "claude"
image = "agentbox-workbench:local"

[workspace]
path = "../myproject"

[workspace.references]
docs = "../project-docs"
examples = "~/examples"
```

Each optional reference is a read-only directory under `/refs`, such
as `/refs/docs`. Names accept ASCII letters, digits, hyphens and
underscores. Paths resolve the same way as the project directory.

## Sign in for hosted jobs

For a trusted job, set `hosted = true` at the top of `job.toml`. Then run
`cargo run -- login ./my-job` and follow the provider's instructions.
Agentbox invokes `claude auth login` or `codex login --device-auth` in
the configured image without mounting the source, references or prompt.
The CLI stores its login in a Docker home volume specific to the job,
source and provider. Use a trusted image that writes login state under
`$HOME`. To renew the login, stop the job and run login again.

Hosted login and agent containers have ordinary Docker bridge network
access, including destinations beyond the provider. The agent and the
programs it runs can read its home. Interactive shells stay offline and
do not mount that home. Agentbox does not import host credentials.
Removing the project volume does not remove the separate login volume.

## Run a background job

Set `image` to a trusted local image providing the selected `claude` or
`codex` executable. The default Alpine shell image has neither. Agentbox
does not install clients at runtime. The image user must be able to
write to the workspace volume.

```sh
cargo run -- start ./my-job
cargo run -- status ./my-job
cargo run -- logs ./my-job
cargo run -- logs -f ./my-job
cargo run -- stop ./my-job
cargo run -- resume ./my-job
```

`start` prints the container ID once Docker launches it. Check `status`
and `logs` for the result. Docker reserves one container name per job
directory and retains the container after exit. Logs contain the agent's
raw output across invocations, subject to Docker log retention. Use
`logs -f` or `logs --follow` to follow new output. Ctrl-C stops the
viewer and leaves the job running. `status` includes the container ID
and timestamps for the latest invocation.

Each invocation passes `PROMPT.md` on stdin to Claude Code in print mode
or Codex in exec mode, requesting JSON events. The agent runs in
`/workspace/project`. Its home is `/agent-home` for hosted jobs and
`/workspace/home` otherwise. Output persists at `/workspace/out`.

Tell the agent in the prompt to record its progress and write
`$AGENTBOX_OUT/DONE` only after completing the task. A successful exit
with this file reports `done`. A successful exit without it reports
`incomplete`. A failed invocation reports `failed`. Exits 137 and 143
report `interrupted` unless Docker reports an out-of-memory kill.

`resume` restarts an unfinished container with the original Docker
configuration. It launches a fresh CLI process using the saved files.
By default each start or resume runs one turn. To inspect files
after a stop, use `shell --persist` with the same job and source paths.
To change container settings, remove the stopped container with
`docker rm <container-id>` before starting again. This removes the
container's logs and retains the named volume, including any DONE file.

## Continue unfinished jobs

To opt into automatic recovery, add the following table to `job.toml`.
The job image then needs Python 3.10 or newer. The supervisor ships
inside the Agentbox binary and uses only the Python standard library.

```toml
[recovery]
attempts = 8
timeout_seconds = 3600
resume_session = true
```

The two positive integers are required when the table is present.
Each manual start or resume gets a new invocation budget. A timeout
kills the invocation's process group. Failed turns wait one minute,
doubling up to 30 minutes. A successful turn without DONE waits ten
seconds. After three consecutive turns under two minutes without an
update to `$AGENTBOX_OUT/PROGRESS.md`, that wait rises to 30 minutes.

By default each turn uses a fresh conversation. With `resume_session`
enabled, Agentbox records the provider session ID on the project volume
and passes it to the next invocation. If no ID was reported, the next
invocation starts fresh. Stopping the container stops pending retries.

With recovery enabled, recognized login failures stop with
`login-required`. Sign in again before resuming. A rejected quota event
or a recognized usage-limit error waits until two minutes after the
reported Unix reset time. Without a usable timestamp the wait is 30
minutes. Each invocation counts toward the budget. A quota rejection on
the final attempt reports `limited`. A manual resume honors the saved
deadline. The supervisor uses structured errors and failed CLI stderr,
and ignores ordinary transcript text. Unknown failures follow the
normal crash backoff.

## Monitor jobs

Run `cargo run -- dash` and open <http://127.0.0.1:8765/>. The
read-only page refreshes every 15 seconds. Pass a job directory to
restrict the view to one job. Ctrl-C stops the dashboard only. To
save a standalone HTML snapshot, run

```sh
cargo run -- dash --once ./my-job > job.html
```

The dashboard shows Docker state, the last reported activity, retry
deadlines, provider reset timestamps and token counts by model. Times
are Unix seconds with a countdown. It reads retained Docker logs on
each refresh. Counts cover reported final results and completed turns
only. They exclude rotated logs. Cached reads can overlap the input
count, depending on the provider. Missing model names appear as
**Unspecified**. No prompt, transcript or tool arguments are rendered.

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

## Limit job resources

Add an optional `[limits]` table to `job.toml`. The same settings apply
to the agent and every shell mode.

```toml
[limits]
memory_gib = 16
swap_gib = 0
cpus = 6
pids = 4096
```

Each setting is optional. Use positive whole numbers for memory, CPU
quota and the process limit (including threads). Swap is additional
space in GiB and requires a memory limit. It defaults to zero when
memory is capped. For example, `memory_gib = 20` and `swap_gib = 2`
allow up to 20 GiB of RAM plus 2 GiB of swap.

Without this table, Agentbox leaves resource limits to Docker.
`check` validates the settings locally. Enforcement depends on the
Docker host's cgroup support.

## Shell restrictions

The agent and inspection shells mount `/PROMPT.md` read-only and exclude
nested mounts. Docker drops all capabilities and removes interactive
shell containers on exit. Background containers stay
available for inspection. The shell also accepts piped commands.

Choose a trusted project directory. Files in it, including hidden files,
are visible to the shell. Read-only mounts do not prevent interaction
with Unix sockets in that directory. Mount paths must be UTF-8 without
commas, double quotes or line breaks.

See [AGENTS.md](AGENTS.md) for contribution guidelines.
