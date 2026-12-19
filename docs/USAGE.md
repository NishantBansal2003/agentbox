# Using Agentbox

## Setup

You need Linux, Rust, Node.js, QEMU, and access to `/dev/kvm`. Run
`cargo install --locked --path .` from the Agentbox checkout. In a tools
directory, run `npm install @earendil-works/gondolin@0.14.0`.

Prepare a Gondolin guest image with Claude Code or Codex, a shell, Git, and CA
certificates. The image must support your Agentbox binary's architecture and
libc. Install task tools in the image or let the agent install them.
[Gondolin image guide](https://earendil-works.github.io/gondolin/custom-images/)

### Build the bundled image

[`image/`](image/) builds an x86-64 Debian guest with Claude Code, Codex,
Docker, Go, Rust, JDK 21, Maven, Node.js and build tools. Building needs
Docker, `lz4` and `mkfs.ext4` on the host. From the Agentbox checkout, run:

```sh
docker build -t agentbox-guest docs/image
npx gondolin build --config docs/image/build.json --output ~/agentbox-guest
```

Run `npx` from the tools directory or use the SDK's `gondolin` binary. Set
`gondolin.image` to the output directory and `limits.disk_gib` to the space
the task needs.

At boot the image loads kernel modules for Docker and, when a background task
sets `devices.kvm = true`, creates `/dev/kvm`. The agent starts `dockerd`
itself. Gondolin intercepts HTTPS with its own certificate authority, which the
guest trusts but containers do not. Give containers the guest's
`/etc/ssl/certs/ca-certificates.crt`, for example as a read-only volume or a
build mount.

## Create and run a task

Copy the [example task](example/) to a new directory. In `PROMPT.md`, tell
the agent what to do, what to save in `$AGENTBOX_OUT`, and when to write
`$AGENTBOX_OUT/DONE`. Use `$AGENTBOX_OUT/BLOCKERS.md` for blockers you want
to see in `agentbox health`.

In `run.toml`, choose `agent = "claude"` or `agent = "codex"`, with optional
`model` and `effort` settings. Set `gondolin.sdk` to the installed SDK's
`dist/src/index.js` and `gondolin.image` to the guest asset directory.
Manifest paths can be absolute or relative to the task directory.

```sh
agentbox check ./my-task
agentbox login ./my-task
agentbox start ./my-task
agentbox logs --follow ./my-task
```

`check` validates settings and paths. `login` signs in to your subscription
in a private VM without task shares. It accepts `--vm-sdk` and `--vm-image`
together as overrides. `start` works in the background.

Use `agentbox health ./my-task` for status and blockers. Add `--json` for
scripts. Run `agentbox dashboard ./my-task` and open `http://127.0.0.1:8765`.
Omit the task to see all retained runs.

## Choose what the VM can access

| Setting or file | What the agent sees |
| --- | --- |
| `workspace.path` with `workspace.mode = "copy"` (default) | A private copy at `/workspace/project`. Omit the path to start with an empty workspace. |
| `workspace.path` with `workspace.mode = "host"` | A writable host checkout at `/workspace/project`. Edits and commits reach the host. |
| `[workspace.references]` | Named read-only directories under `/refs`. |
| `PROMPT.md` | A read-only copy at `/PROMPT.md`. |
| `out/` | The writable results directory on the host, available as `$AGENTBOX_OUT`. |

The agent can write to the host in only two places: `out/` and, in host mode,
the checkout. Both show the agent's changes on the host as they happen. Treat
their contents as untrusted until you review them. `out/` must not overlap the
workspace, a reference, or `PROMPT.md`. Everything else the agent writes stays
on the task's private VM disk.

The agent can run guest commands without approval prompts. In host mode, use
a dedicated standalone Git checkout. Agentbox hides its `.git/config` and
`.git/hooks`. Share only files and Git history you want the agent to see.
Host credentials and runtime sockets stay outside the VM.
Gondolin mediates HTTP and HTTPS and blocks host-local destinations by default.

Each task's VM disk starts as a copy of the guest image's `rootfs.ext4`. Set
`limits.disk_gib` to grow it for downloads, builds and caches. Growing needs
`qemu-img` on the host and `resize2fs` in the image, and a disk never
shrinks. Guest `/tmp` is a memory-backed filesystem limited to half of the
VM's memory.

Use `limits.memory_gib` and `limits.cpus` to size the VM. Leave `swap_gib` and
`pids` unset. For a background task that needs nested virtualization, set
`devices.kvm = true` on a host that supports it. To pass extra kernel arguments,
set `gondolin.kernel_args`.

## Stop, resume, and collect results

```sh
agentbox stop ./my-task
agentbox resume ./my-task
```

Agentbox retries failed turns and waits through reported quota resets. Each
start or resume defaults to eight attempts with a one-hour timeout per turn
and reuses the recorded agent conversation. Adjust these under
`[recovery]` with `attempts`, `timeout_seconds`, and `resume_session`.

`stop` keeps the disk and output. `resume` uses the original launch settings
and a fresh attempt budget. If sign-in expires, run `login` before resuming.
`out/DONE` marks a completed run.

Review `out/` and any edits in the host checkout. Use a new task directory
to change launch settings. Keep the guest image and `.agentbox-gondolin/`
for resume and private workspace edits.

## Run a command in the VM

`exec` runs a foreground command with the configured workspace and returns its
exit status. Add `--persist` to keep a separate private disk across `exec` calls.
Use `/data/refs` for references and `$AGENTBOX_OUT` for results. Use a background
task when you need nested KVM.

```sh
agentbox exec --sdk "$GONDOLIN_SDK" --image "$GONDOLIN_IMAGE" ./my-task -- git status
```
