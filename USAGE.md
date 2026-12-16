# Using [Agentbox](README.md)

Run Claude Code or Codex in a local Docker container. Each job gets a
writable copy of your project. **Edits stay in Docker until you copy
them out.** Jobs are offline by default.

## Set up a job

[Images](#choose-an-image) · [Commands](#run-and-monitor) · [Retrieve edits](#inspect-and-retrieve-edits) · [Settings](#optional-settings)

Use Linux, Rust with edition 2024 support and a local Docker daemon.
Run commands from this repository. Use `cargo run -- help` to list
commands and `cargo run -- help shell` or `cargo run -- shell --help`
for shell options. Use
`cargo run -- --version` to check the package version.
Diagnostics go to stderr. Set `RUST_LOG=warn` to hide informational
messages such as the workspace volume name and dashboard address.

Create `my-job/` beside `myproject/` and add two files.

**`my-job/job.toml`**

```toml
agent = "claude" # or "codex"

[workspace]
path = "../myproject"
```

In **`my-job/PROMPT.md`**, describe the task and when to mark it complete.

```text
Fix the failing tests and run the suite.
Record progress in $AGENTBOX_OUT/PROGRESS.md.
Create $AGENTBOX_OUT/DONE only when all tests pass.
```

```sh
cargo run -- check ./my-job
```

`check` validates the configuration, directories and presence of the
prompt locally. It doesn't check the image or agent. Paths are relative
to the job directory. Absolute paths and `~/` work too.

Agents and shells can read `/PROMPT.md` and hidden project files. Nested
mounts are excluded. Read-only directories can still expose Unix sockets.
Mount paths must be UTF-8 without commas, double quotes or line breaks.

## Choose an image

Agentbox only uses local images. For a shell without an agent, run
`docker pull alpine:3.23` once to get the default image.

For background jobs, use a trusted image with the selected CLI,
your project's tools and write access to the workspace volume. It needs
`/bin/sh`, `cp -RP`, `mktemp` and `mv -T`.

To build the [workbench](images/workbench/Dockerfile) with
Git and both agents, put standalone Linux binaries for your architecture
in `~/.local/bin` and run this with GNU tar. Wrapper scripts won't work.
Rebuild after upgrading either CLI.

```sh
tar --dereference --create --file=- -C images/workbench Dockerfile \
    -C "$HOME/.local/bin" claude codex | docker build -t agentbox-workbench:local -
```

Add these settings **above `[workspace]`** in `job.toml`. Omit `hosted`
and skip login for offline jobs.

```toml
image = "agentbox-workbench:local"
hosted = true
```

**Only enable hosted access for trusted jobs.** Login and agent
containers have network access beyond the provider. The agent and its
tools can read the saved login. Login runs without your project,
references, prompt or host credentials. Credentials persist in a separate
Docker volume per job, source and provider.

## Run and monitor

```sh
cargo run -- login ./my-job     # hosted jobs only
cargo run -- start ./my-job
cargo run -- status ./my-job
cargo run -- logs -f ./my-job
```

`start` prints the container ID. A successful run reports `done`
with `DONE` and `incomplete` without it. Check the logs
for `failed`, `interrupted` or `out-of-memory`. Omit `-f` for retained
logs only. Ctrl-C stops following logs and leaves the job running.

```sh
cargo run -- stop ./my-job
cargo run -- resume ./my-job
```

`resume` restarts an exited, unfinished job with its original settings
and saved files. To renew a login, stop the job, run `login`, then resume.

Run `cargo run -- dash` and open <http://127.0.0.1:8765/> for activity,
retry times and token usage across jobs. The page refreshes every 15
seconds. Counts cover completed turns in retained logs. Append a job
directory to filter, or save a snapshot with
`cargo run -- dash --once ./my-job > job.html`.

## Inspect and retrieve edits

| Command | Project |
| --- | --- |
| `cargo run -- shell ./my-job` | Read-only original at `/workspace` |
| `cargo run -- shell --copy ./my-job` | In-memory copy at `/workspace`, discarded on exit |
| `cargo run -- shell --persist ./my-job` | Agent's saved copy at `/workspace/project` |

Shells stay offline without the hosted login. Writable modes expose the
original at `/source` read-only. The saved copy is initialized once per
job and source path. Moving either directory selects another volume.
Later source edits don't sync into the copy.

After the job exits, use the ID from `status` and new destination paths
to review the project and output on the host.

```sh
id=YOUR_CONTAINER_ID
docker cp "$id":/workspace/project ./review
docker cp "$id":/workspace/out ./output
```

To change settings or switch an existing job to the new recovery runner,
remove the stopped container with
`docker rm "$id"` before starting again. This deletes its logs
but keeps the workspace. An existing `/workspace/out/DONE` skips the
agent. Remove that file in a persistent shell to run again.

To **discard all saved edits and output**, remove the container, exit
persistent shells and run `docker volume rm VOLUME_NAME` with the
workspace volume printed by Agentbox. The hosted login survives.

## Optional settings

Append any of these tables to `job.toml`.

```toml
[workspace.references]
docs = "../project-docs" # read-only at /refs/docs

[limits]
memory_gib = 16
swap_gib = 0
cpus = 6
pids = 4096

[recovery]
attempts = 8
timeout_seconds = 3600
resume_session = true
```

- **References** accept ASCII letters, digits, hyphens and underscores
  in names.
- **Limits** apply to agents and shells where Docker supports them.
  Each is optional. Use positive integers for RAM, CPUs and processes
  (including threads). Swap is extra GiB, requires a RAM limit and
  defaults to zero with that limit.
- **Recovery** requires positive integers
  for both `attempts` and `timeout_seconds`. Each start or resume gets
  a fresh attempt budget, with a timeout per attempt. Without recovery,
  the agent runs once. Conversations start fresh unless `resume_session`
  is enabled and a session ID is available.

Recovery uses a read-only mount of the Agentbox executable. Keep it at
the same path for resumes. Use an image compatible with its architecture
and runtime libraries, or build Agentbox for a static Linux musl target.

Recovery retries failures after one minute, doubling up to 30 minutes.
Incomplete turns wait 10 seconds, rising to 30 minutes after three
consecutive turns under two minutes without a `PROGRESS.md` update.
`stop` cancels retries.

Recognized login failures stop with `login-required`. Quota limits
pause retries until two minutes after reset, or 30 minutes if unknown.
A limit on the last attempt reports `limited`. Resuming respects the
saved wait.
