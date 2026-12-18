# Using Agentbox

Agentbox runs one Claude Code or Codex task in a local Gondolin VM.
Keep its instructions in `PROMPT.md` and configure the VM and host
shares in `run.toml`.

## Install and prepare a guest

Install the Rust toolchain, Node.js, QEMU/KVM, and the Gondolin 0.14.0
SDK on Linux. Build Agentbox with `cargo build --release --locked`.
Install the SDK in a dedicated tools directory with
`npm install @earendil-works/gondolin@0.14.0`.

Prepare local Gondolin guest assets with the agent CLI, Git, shell,
CA certificates and any task tools installed. The assets include a
kernel, initramfs and root filesystem. The guest must be compatible
with the Agentbox binary because the supervisor runs inside the guest.
Use a glibc guest with a compatible library version for a glibc build,
or build Agentbox for Linux musl. See Gondolin's
[custom image guide](https://earendil-works.github.io/gondolin/custom-images/).

Set `gondolin.sdk` to the installed SDK's `dist/src/index.js` and
`gondolin.image` to the local guest asset directory. Treat both paths
as trusted operator inputs. Install task tooling inside the VM rather
than exporting host sockets or broad directories.

## Run a task

Copy the [example files](example/) into a task directory. Keep
`PROMPT.md` focused on the work. Edit `run.toml` to choose the agent,
its model and optional reasoning effort, workspace, references and VM.

```sh
agentbox check ./my-task
agentbox login ./my-task
agentbox start ./my-task
agentbox logs --follow ./my-task
agentbox health ./my-task --json
agentbox dashboard ./my-task
```

`login` opens the provider's subscription sign-in in a VM without task
shares. `start` runs the supervisor in the background. `stop` closes the
VM, retaining its disk and output. `resume` launches the retained
settings and gives the supervisor a new attempt budget.

```sh
agentbox stop ./my-task
agentbox resume ./my-task
```

The supervisor can reuse recorded provider sessions when
`recovery.resume_session` is enabled. It retries failed turns, waits
through reported quota resets, and finishes when `out/DONE` exists.
`agentbox dashboard` lists retained runs on `127.0.0.1:8765`.

## Files and access

| Host input | Guest access |
| --- | --- |
| `PROMPT.md` | Read-only copy at `/PROMPT.md` |
| `workspace.path` in copy mode | Read-only seed for private `/workspace/project` |
| `workspace.path` in host mode | Writable working tree and Git refs at `/workspace/project` |
| `workspace.references` | Read-only directories at `/refs/<name>` |
| `task_dir/out` | Writable output at `/workspace/out` |

Use a clean standalone checkout for host mode. Agentbox masks its
host `.git/config` and `.git/hooks`; commits and edits in the guest
reach the checkout. Share only directories whose contents are safe
to give the task, including existing files and Git history.

Gondolin mediates HTTP and HTTPS and blocks host-local destinations
by default. Agentbox starts it with a private host process environment
and exposes the declared directories only. Provider auth and session
state live on the private VM disk. Desktop Git, SSH, cloud credentials
and host runtime sockets stay outside the guest.

## Resources and storage

Set `limits.memory_gib` and `limits.cpus` for VM sizing. A nonzero
`swap_gib` and `pids` are currently unsupported for Gondolin tasks and
produce a configuration error when launching. Enable `devices.kvm` if
a task VM needs nested virtualization and the Linux host supports it.
Supply additional guest boot settings with `gondolin.kernel_args`.

Keep the guest assets unchanged while a retained disk refers to them.
Agentbox stores retained data under `task_dir/.agentbox-gondolin`.
To apply a changed launch configuration, use a new task directory.
After stopping a VM, preserve the artifacts and private state you need
before discarding the retained run directory.

## Run an operator-supplied command

`exec` runs a foreground command in a fresh VM with the configured
workspace settings. `--persist` keeps a separate private guest disk
between commands. Manual commands use `/data/refs` for references
and receive `AGENTBOX_OUT` for the host-visible output directory.

```sh
agentbox exec --sdk "$GONDOLIN_SDK" --image "$GONDOLIN_IMAGE" ./my-task -- git status
```
