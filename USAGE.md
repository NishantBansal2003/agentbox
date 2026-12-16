# Using [Agentbox](README.md)

Give each task a **run directory** beside your project. It holds the
instructions and results. The agent works on a separate project copy in
Docker and uses the network to reach its provider.

## Set up a run

[Images](#choose-an-image) · [Commands](#run-and-monitor) · [Retrieve edits](#inspect-and-retrieve-edits) · [Settings](#optional-settings)

Use Linux, Rust with edition 2024 support and a local Docker daemon.
Run commands from this repository. Use `cargo run -- help` to list
commands and `cargo run -- help shell` or `cargo run -- shell --help`
for shell options. Use
`cargo run -- --version` to check the package version.
Diagnostics go to stderr at `info` level by default. Set `RUST_LOG=warn`
to hide informational messages such as the workspace volume name and
dashboard address. Set `RUST_LOG=debug` for additional diagnostics.

Create `my-run/` beside `myproject/` and add these two files.

**`my-run/run.toml`**

```toml
agent = "claude" # or "codex"

[workspace]
path = "../myproject"
```

In **`my-run/PROMPT.md`**, describe the task and when to mark it complete.

```text
Fix the failing tests and run the suite.
Record progress in $AGENTBOX_OUT/PROGRESS.md.
Record active blockers and what would clear them in $AGENTBOX_OUT/BLOCKERS.md.
Remove resolved blockers from that file.
Create $AGENTBOX_OUT/DONE only when all tests pass.
```

```sh
cargo run -- check ./my-run
```

`check` validates the configuration, directories and presence of the
prompt locally. It doesn't check the image or agent. Paths are relative
to the run directory. Absolute paths and `~/` work too.

`start` and `shell --persist` create `my-run/out/`. The agent can write
reports, progress and other results there via `$AGENTBOX_OUT`
(`/workspace/out`). Keep this directory separate from the project and
references. It cannot be a symlink.

Agents and shells can read `/PROMPT.md` and hidden project files. Nested
mounts are excluded. Read-only directories can still expose Unix sockets.
Mount paths must be UTF-8 without commas, double quotes or line breaks.

## Choose an image

Agentbox only uses local images. For a shell without an agent, run
`docker pull alpine:3.23` once to get the default image.

For background runs, use a trusted image with the selected CLI,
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

Add the image setting **above `[workspace]`** in `run.toml`.

```toml
image = "agentbox-workbench:local"
```

**Only start agents on trusted projects.** Login and agent containers
have network access beyond the provider. The agent and its
tools can read the saved login. Login runs without your project,
references, prompt or host credentials. Credentials persist in a separate
Docker volume per run, source and provider.

## Run and monitor

```sh
cargo run -- login ./my-run
cargo run -- start ./my-run
cargo run -- dash ./my-run
cargo run -- logs -f ./my-run
```

`start` launches the task in a background Docker sandbox and prints the
container ID. A successful run reports `done` with `DONE` and `incomplete`
without it. Check the logs for `failed`, `interrupted` or `out-of-memory`.
Omit `-f` for retained logs only. Ctrl-C stops following logs while the
sandbox keeps running.

```sh
cargo run -- stop ./my-run
cargo run -- resume ./my-run
```

`stop` stops the sandbox and keeps the saved workspace and output.
`resume` restarts that sandbox to continue unfinished work with its
original settings and saved files. To renew a login, use `stop`, then
`login`, then `resume`.

Run `cargo run -- dash` and open <http://127.0.0.1:8765/> for sandbox
state, container IDs, start and finish times, exit codes, activity,
retry times, and token usage. The page refreshes every 15 seconds.
Counts cover completed turns in retained logs. Append a run directory
to filter, or save a snapshot with
`cargo run -- dash --once ./my-run > my-run/dashboard.html`.

### Diagnose a sandbox

```sh
cargo run -- health ./my-run
cargo run -- health ./my-run --json
```

`health` runs from the host and reports Docker exit and OOM evidence, a
live resource sample while the sandbox is running, recent login and quota
errors, turn timeouts, and the progress timestamp. It also reads active
task blockers from `out/BLOCKERS.md`. It works for retained containers
after they stop.
The command exits successfully when it produces a report, including
when the report contains findings. An unavailable probe is reported in
the findings.

Ten minutes without recent log output or progress can indicate a
possible stall. A quiet tool may still be working. Live resource samples
can miss short spikes, and Docker retains a limited event history.
Use `logs` for detailed diagnostics and ask the task to record blockers
that are only visible within its workflow.

## Inspect and retrieve edits

| Command | Project |
| --- | --- |
| `cargo run -- shell ./my-run` | Read-only original at `/workspace` |
| `cargo run -- shell --copy ./my-run` | In-memory copy at `/workspace`, discarded on exit |
| `cargo run -- shell --persist ./my-run` | Agent's saved copy at `/workspace/project` |

Shells stay offline and have no access to the saved login. Writable modes
expose the original at `/source` read-only. The saved copy is initialized
once per run and source path. Moving either directory selects another volume.
Later source edits don't sync into the copy.

Review results in `my-run/out/`. To retrieve project edits after the
agent exits, use the container ID shown in the dashboard and a new
destination.

```sh
id=YOUR_CONTAINER_ID
docker cp "$id":/workspace/project ./review
cargo run -- logs ./my-run > my-run/session.log 2>&1
```

## Clean up

1. Save any results and edits you want to keep. Remove the stopped
   container and its logs with `docker rm "$id"`.
2. To restart with changed settings, keep the workspace and use `start`.
   Remove `my-run/out/DONE` first or the agent will skip the work.
3. To discard the workspace instead, exit persistent shells and run
   `docker volume rm VOLUME_NAME` with the volume name printed by Agentbox.
   You can now delete `my-run/`. The original project and saved login remain.

## Optional settings

Append any of these tables to `run.toml`.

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
