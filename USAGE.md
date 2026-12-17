# Using [Agentbox](README.md)

Give each task a **task directory** beside your project. It holds the
instructions and results. The agent runs in Docker. It works in a
private workspace by default or edits a host checkout when requested.

## Set up a run

[Images](#choose-an-image) · [Commands](#run-and-monitor) · [Retrieve edits](#inspect-and-retrieve-edits) · [Settings](#optional-settings)

Use Linux, Rust with edition 2024 support and a local Docker daemon.
Run commands from this repository. Use `cargo run -- help` to list
commands. Use
`cargo run -- --version` to check the package version.
Diagnostics go to stderr at `info` level by default. Set `RUST_LOG=warn`
to hide informational messages such as the workspace volume name and
dashboard address. Set `RUST_LOG=debug` for additional diagnostics.

Create the **task directory** (`my-task/`) beside the **workspace
directory** (`myproject/`). Commands take the task directory. Set the
workspace directory with `workspace.path` in `run.toml`.

**`my-task/run.toml`**

```toml
agent = "claude" # or "codex"

[workspace]
path = "../myproject"
```

For a scan, omit `workspace.path` to start with an empty private
workspace. Ask the agent to clone a public Git repo over HTTPS and
write findings to `$AGENTBOX_OUT`. Mount any local skills or reference
material under `[workspace.references]`. To start with a copy of a clean
local source directory instead, set `workspace.path` and leave
`workspace.mode = "copy"`.

For a build, set `workspace.mode = "host"` and point `workspace.path`
at a dedicated, clean, standalone Git clone. The agent can edit and
commit there with the unsigned identity `Agentbox <agentbox@localhost>`.
The container masks the host Git config and hooks. Use a standard
checkout without Git config extensions, a linked worktree, or external
object storage. Keep host credentials and any unrelated files out of
the checkout, its Git history, references, and the output directory.

Use rootless Docker with an image that runs as container root to keep
new files owned by your host user. Use a separate checkout for each
concurrent task. [Docker UID and GID mapping](https://docs.docker.com/engine/security/rootless/uid-gid-mapping/)

In **`my-task/PROMPT.md`**, describe the task and when to mark it complete.

```text
Fix the failing tests and run the suite.
Record progress in $AGENTBOX_OUT/PROGRESS.md.
Record active blockers and what would clear them in $AGENTBOX_OUT/BLOCKERS.md.
Remove resolved blockers from that file.
Create $AGENTBOX_OUT/DONE only when all tests pass.
```

```sh
cargo run -- check ./my-task
```

`check` validates the configuration, directories and presence of the
prompt locally. It doesn't check the image or agent. Paths are relative
to the task directory. Absolute paths and `~/` work too.

`start` creates `my-task/out/`. The agent can write
reports, progress and other results there via `$AGENTBOX_OUT`
(`/workspace/out`). Keep this directory separate from the project and
references. It cannot be a symlink.

Agents can read `/PROMPT.md` and hidden project files. Nested mounts
are excluded. Agentbox rejects existing sockets and other special files
in shared directories. Keep host processes from adding such files while
a task is running.
Mount paths must be UTF-8 without commas, double quotes or line breaks.

| Other directory | Role |
| --- | --- |
| `my-task/out/` | Host output directory for artifacts, progress and blockers. The sandbox sees it at `/workspace/out`. |
| Reference directories | Optional host inputs from `workspace.references`, mounted read-only at `/refs/<name>`. |
| `/workspace` | Docker volume for recovery state. The project at `/workspace/project` is stored in this volume in copy mode and bound to the workspace directory in host mode. |
| `/agent-home` | Separate Docker volume for session history and agent settings. |
| `/tmp` | Temporary in-memory storage inside the sandbox. |

## Choose an image

Agentbox only uses local images. Use a trusted image with the selected
CLI, your project's tools, and `/bin/sh`. Seeded copy mode also needs
`cp -RP`, `mktemp` and `mv -T`. Include Git for project builds that commit.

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

### Networking and subscription login

Agentbox uses Docker bridge networking. Agents can clone public repos,
read documentation, and download dependencies. Outbound connections
can also reach other services available through the host network.
Agentbox does not filter requests to public services that accept
anonymous writes.

Agentbox uses the official CLI sign-in for Claude or ChatGPT. A
dedicated Docker volume holds the sign-in and conversation history.
Task commands can read that task’s provider token. Agentbox leaves
host Git, `gh`, SSH, cloud, and Docker proxy credentials outside the
container. Without Git hosting credentials, the agent can commit
locally and GitHub will reject pushes and pull request creation. Keep
credentials out of task inputs and mounted directories as well.

Disable Claude paid usage credits and avoid holding purchased ChatGPT
credits if you want runs to stop consuming usage at the included
subscription limit. Those billing settings live in the provider accounts.

Agentbox derives Docker container and volume names from task and workspace
paths using SHA-256.

## Run and monitor

```sh
cargo run -- login ./my-task
cargo run -- start ./my-task
cargo run -- dash ./my-task
cargo run -- logs -f ./my-task
```

`login` opens Claude subscription sign-in or displays a ChatGPT device
code for Codex. Complete sign-in in your regular browser. If Claude
prompts for a code, paste it into the login terminal. Run `login` again
after an expired or revoked sign-in. Codex device-code authentication
may need to be enabled in your ChatGPT security settings.

`start` launches the task in a background Docker sandbox and prints the
container ID. Both CLIs run without permission prompts. A successful run reports `done` with `DONE` and `incomplete`
without it. The dashboard shows states such as `failed`, `interrupted`
and `out-of-memory`.

`logs` shows what the Agentbox sandbox wrote to stdout and stderr.
Agent and tool messages appear when they are emitted. Agentbox also reports retries, quota waits, and timeouts here. Use `-f`
to keep watching new messages. Ctrl-C closes the log viewer while the
sandbox keeps running.

```sh
cargo run -- stop ./my-task
cargo run -- resume ./my-task
```

`stop` stops the sandbox and keeps the saved workspace and output.
`resume` restarts that sandbox to continue unfinished work with its
original settings and saved files. Containers created before
subscription-only mode must be removed and started again. To switch a
container created with the old proxy setup to direct networking, remove
`provider_socket` from `run.toml`, remove the stopped container, and run
`start` again. Keep the Docker volumes to retain your subscription
login, session, and workspace. Task output stays on the host.

Run `cargo run -- dash` and open <http://127.0.0.1:8765/> for sandbox
state, container IDs, start and finish times, exit codes, activity,
retry times, and token usage. The page refreshes every 15 seconds.
Counts cover completed turns in retained logs. By default, `dash` shows
all Agentbox sandboxes that still exist in Docker, including stopped
ones. Pass a task directory to show only its sandbox, or save a snapshot with
`cargo run -- dash --once ./my-task > my-task/dashboard.html`.

### Diagnose a sandbox

```sh
cargo run -- health ./my-task
cargo run -- health ./my-task --json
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

With `workspace.mode = "host"`, open the checkout named by
`workspace.path` to see edits and commits as they happen. Run tests
there with your host tools. Avoid editing the same checkout while the
agent is writing to it.

Review scan artifacts in `my-task/out/`. In copy mode, the original is
mounted read-only and the agent's copy is initialized once per run and source path, or begins empty if
no source is set. If you need that copy, use the container ID shown in the
dashboard and a new destination.

```sh
id=YOUR_CONTAINER_ID
docker cp "$id":/workspace/project ./review
cargo run -- logs ./my-task > my-task/session.log 2>&1
```

## Clean up

1. Save any results and edits you want to keep. Remove the stopped
   container and its logs with `docker rm "$id"`.
2. To restart with changed settings, keep the workspace and use `start`.
   Remove `my-task/out/DONE` first or the agent will skip the work.
3. To discard the isolated copy or recovery state, remove the workspace
   volume printed by Agentbox. A host checkout is managed separately.
   Save any artifacts before deleting `my-task/`.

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
- **Limits** apply to sandboxes where Docker supports them.
  Each is optional. Use positive integers for RAM, CPUs and processes
  (including threads). Swap is extra GiB, requires a RAM limit and
  defaults to zero with that limit.
- **Recovery** defaults to eight attempts, a one-hour timeout per
  attempt, and session resumption. If you supply a recovery table,
  set positive integers for `attempts` and `timeout_seconds` and set
  `resume_session = true` to keep using the same conversation. Each
  start or resume gets a fresh attempt budget.

Recovery uses a read-only mount of the Agentbox executable. A resume
uses the command stored in the existing container, so keep a compatible
Agentbox executable at the same path. Use an image compatible with its
architecture and runtime libraries, or build Agentbox for a static
Linux musl target.

Recovery retries failures after one minute, doubling up to 30 minutes.
Incomplete turns wait 10 seconds, rising to 30 minutes after three
consecutive turns under two minutes without a `PROGRESS.md` update.
`stop` cancels retries.

Recognized login failures stop with `login-required`. Quota limits
pause retries until two minutes after reset, or 30 minutes if unknown.
Quota waits do not use an attempt. Resuming respects the saved wait.
