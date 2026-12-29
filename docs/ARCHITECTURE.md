# Architecture

Agentbox runs the same Rust binary on your machine and inside the VM.
On the host, it checks your settings, manages the VM and shows progress.
Inside the VM, it prepares the workspace and supervises Claude Code or
Codex. A small Node script called the bridge uses the Gondolin SDK to
run the VM in QEMU.

For a background run, the host shares a few folders and sends one command.
The host records the output in a log while the agent writes results to
`out/`. Agentbox can show you how the run is going by reading files, checking
locks and watching the QEMU process, all on the host.

```
               HOST                             |              TASK VM
                                                |
 +-------------------------------+              |
 |    agentbox start / resume    |              |
 |     saves the launch plan     |              |
 +-------------------------------+              |
                 |                              |
                 |                              |
                 v                              |
 +-------------------------------+              |
 |           VM worker           |              |
 |  holds the run and disk locks |              |
 +-------------------------------+              |
                 |                              |
                 |                              |
                 v                              |
 +-------------------------------+              |     +-----------------------+
 |                               |  one command |     |      guest setup      |
 |                               | -------------|---> |  prepares /workspace  |
 |                               |              |     +-----------------------+
 |                               |              |                 |
 |          Node bridge          |              |                 | becomes
 |  runs the VM through Gondolin |              |                 |
 |                               |              |                 v
 |                               |              |     +-----------------------+
 |                               |  JSON events |     |       supervisor      |
 |                               | <------------|---- |   retries and limits  |
 +-------------------------------+              |     +-----------------------+
                 |                              |                 |
                 |                              |                 |
                 v                              |                 |
 +-------------------------------+              |                 |
 |           output.log          |              |                 |
 |  agent and supervisor events  |              |                 |
 +-------------------------------+              |                 |
                 |                              |                 |
                 |                              |                 | each turn
                 v                              |                 |
 +-------------------------------+              |                 |
 |    logs, health, dashboard    |              |                 |
 |   show progress and problems  |              |                 |
 +-------------------------------+              |                 |
                 ^                              |                 |
                 |                              |                 |
                 |                              |                 v
 +-------------------------------+              |     +-----------------------+
 |              out/             |  results     |     |                       |
 |   results, PROGRESS.md, DONE  | <------------|---- |                       |
 +-------------------------------+              |     |                       |
                                                |     |                       |
                                                |     |                       |
 +-------------------------------+              |     |                       |
 |      project, references      |  files       |     |                       |
 |     the folders you share     | -------------|---> |                       |
 +-------------------------------+              |     |                       |
                                                |     |     claude / codex    |
                                                |     |  works in /workspace  |
 +-------------------------------+              |     |                       |
 |           task disk           |  saved work  |     |                       |
 |  sign-in, project copy, notes | <------------|---> |                       |
 +-------------------------------+              |     |                       |
                                                |     |                       |
                                                |     |                       |
 +-------------------------------+              |     |                       |
 |        Gondolin's proxy       |  HTTP(S)     |     |                       |
 |  reaches the public internet  | <------------|---> |                       |
 +-------------------------------+              |     +-----------------------+
```

## What happens in a run

1. **`agentbox start`** validates `run.toml`, picks the task's disk, and
   copies the prompt and its own binary into a private control folder. It
   saves the launch plan, starts the worker and returns once the worker
   holds its locks.
2. **The worker** owns the run. It starts the bridge, sends all output to
   `output.log` and records the exit code when the VM closes.
3. **The bridge** creates the disk from the guest image on first use, boots
   the VM, runs one command and passes its output through. On a stop it
   cancels the command, flushes the disk and closes the VM.
4. **Guest setup** is that command. It copies the project onto the disk if
   needed, creates the stable paths under `/workspace`, then replaces itself
   with the supervisor.
5. **The supervisor** runs the agent in turns until the task is done or
   needs help. Its exit code normally becomes the run's exit code.

`stop` writes a marker file that the bridge watches for. `resume` starts a
new worker with the saved plan, the same disk and the currently installed
Agentbox binary. It takes only the memory, CPU and disk limits from the
current `run.toml`. A disk can grow but never shrink.

## The turn loop

Each turn starts the agent's CLI with the prompt on stdin and reads JSON
events from stdout. The supervisor adds its own events to the same stream.
The host parses both with the types in `runner/events.rs`.

| After a turn | The supervisor |
| --- | --- |
| Turn succeeded and `out/DONE` exists | Exits with 0 |
| Sign-in is missing or expired | Exits with 77 |
| Usage limit reached | Waits for the reset, or 30 minutes if the time is unknown, without spending an attempt |
| Turn failed or timed out | Waits 1 minute, doubling up to 30 minutes |
| Turn ended without `DONE` | Continues after 10 seconds |
| Third or later successful turn in a row under 2 minutes without progress | Waits 30 minutes |

An update to `PROGRESS.md` counts as progress and resets the attempts. When
they run out, the supervisor exits with 75, or with 1 if the last turn
failed. The conversation ID and any pending usage limit are saved on the
task disk, so both survive a restart.

## Run phases

Whenever you check `health` or view the dashboard, Agentbox checks the host
files and locks in the order below. The first match determines the phase.

| Phase | Meaning | What you can do |
| --- | --- | --- |
| `running` | The worker holds its lock | `stop` |
| `done` | `out/DONE` exists | Collect the results, then `clean` |
| `stopped` | `stop` was requested | `resume` |
| `login-required` | The run exited with 77 | `login`, then `resume` |
| `exited` | Any other ending, such as no attempts left | Read the log, then `resume` |

## State on the host

Each task keeps its private state in `.agentbox-gondolin/`, readable only by
its owner:

| Path | Purpose |
| --- | --- |
| `<hash>.ext4` | VM disk with the sign-in, scratch files and project copy |
| `<hash>.lock` | Held while a command uses that disk |
| `run/launch.json` | Launch plan that `resume` reuses |
| `run/control/` | Agentbox binary and prompt, shared read-only |
| `run/output.log` | Agent and supervisor output |
| `run/worker.lock` | Held while the VM runs |
| `run/transition.lock` | Allows only one start, stop or resume at a time |
| `run/ready`, `run/stop`, `run/exit` | Worker is ready, stop requested, exit code |

If the worker crashes, the system releases its lock. There's no stale PID
file to make a stopped task look active.

The disk's name is a hash of the workspace mode, image path and project
path. `login` and `start` also include the agent, so they share a disk,
while `exec --persist` gets its own. A registry, by default in
`~/.local/state/agentbox/gondolin-runs`, lists the tasks for the dashboard.

## State in the VM

Background work uses these paths on the task's disk, so they survive a stop:

| Path | Purpose |
| --- | --- |
| `/var/lib/agentbox/auth` | Home folder with the subscription sign-in |
| `/var/lib/agentbox/project` | Private project copy, or an empty folder |
| `/workspace/scratch` | The agent's plans, notes and builds |
| `/workspace/.<agent>-state.json` | Conversation ID and pending usage limit |

`/workspace/project` and `/workspace/out` are links to the project and the
shared output folder. In host mode, the project link points to the shared
checkout instead of a copy. `/tmp` is in memory and is lost on a stop.

## The VM boundary

Only these host folders are shared with the VM:

| In the VM | On the host | Access |
| --- | --- | --- |
| `/data/out` | The task's `out/` | Read and write |
| `/data/control` | Agentbox binary and prompt | Read-only |
| `/data/refs/<name>` | Each reference | Read-only |
| `/data/source` | Project in copy mode | Read-only |
| `/data/project` | Project in host mode | Read and write, Git config and hooks hidden |

- Agentbox refuses to share a folder that overlaps its private state or
  contains special files such as sockets.
- Web traffic goes through Gondolin's proxy. Public hosts are reachable,
  services on the host are not.
- The sign-in lives only on the task's disk. The agent can read it.
- Files in `out/` come from the agent, so the host doesn't trust them. It
  opens status files without following symlinks and limits how much it reads.

## Other commands

- **`login`** boots the task's disk with a terminal and no project,
  references or output folder.
- **`exec`** runs one command in a separate VM in the foreground. Its disk
  is temporary unless you pass `--persist`.
- **`logs`, `health` and `dashboard`** only read files on the host: the log, the
  run state and `out/`. The dashboard also reads the QEMU process's CPU and
  memory use from `/proc`.
- **`clean`** boots a throwaway layer over each disk and signs out any agent
  it finds there. The bridge must see the provider accept each sign-out
  before the disks are deleted. The state folder is renamed first, which
  marks the sign-out as finished, so an interrupted cleanup can continue.

## Where to look

| Path | Responsibility |
| --- | --- |
| [src/commands/](../src/commands) | One file per command, including the hidden ones for the worker and guest |
| [src/config.rs](../src/config.rs) | Reads and validates `run.toml` |
| [src/vm.rs](../src/vm.rs) | VM requests, disks, locks, running the bridge, checking sign-out |
| [src/guest.rs](../src/guest.rs) | Guest paths, environment and the bridge's input |
| [scripts/gondolin-exec.mjs](../scripts/gondolin-exec.mjs) | The bridge, the only code that calls the Gondolin SDK |
| [src/runs.rs](../src/runs.rs) | Background run state, worker startup, registry and status |
| [src/runner.rs](../src/runner.rs) | The turn loop, with processes, events and checkpoints in `runner/` |
| [src/agent.rs](../src/agent.rs) | Command lines for Claude Code and Codex |
| [src/commands/dashboard/](../src/commands/dashboard) | Log summary, VM use and page rendering |
| [docs/image/](image) | Recipe for the guest image |

See the [usage guide](USAGE.md) for settings and the
[testing guide](TESTING.md) for how each layer is tested.
