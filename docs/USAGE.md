# Using Agentbox

A task is a folder with two files: `PROMPT.md` says what the agent should do,
and `run.toml` sets up its VM. You start the task, the agent works in the
background, and its results appear in the task's `out/` folder. The task ends
when the agent writes `out/DONE`.

## Set up once

You need Linux with access to `/dev/kvm`, since every task runs in a VM, plus
Rust, Node.js, Docker, QEMU with `qemu-img` and e2fsprogs, which provides
`tune2fs`.

1. Install Agentbox from its checkout:

   ```sh
   cargo install --locked --path .
   ```

2. In a tools folder, such as `~/agentbox-tools`, install the VM runtime:

   ```sh
   npm install @earendil-works/gondolin@0.14.0
   ```

3. Build the guest image, the VM's operating system. Run these commands
   from the Agentbox checkout.

   ```sh
   docker build -t agentbox-guest docs/image
   npx --prefix ~/agentbox-tools gondolin build --config docs/image/build.json --output ~/agentbox-guest
   ```

The image is Ubuntu 26.04 with Claude Code, Codex and common development tools.
Building it also needs `lz4` and `mkfs.ext4`. See
[The guest image](#the-guest-image) for what's inside.

## Run your first task

1. Copy the [example task](example/) to a new folder named for the task, such
   as `security-scan`.

2. In `security-scan/run.toml`, set at least:

   ```toml
   agent = "claude"                # or "codex"

   [gondolin]
   sdk = "~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
   image = "~/agentbox-guest"

   [workspace]
   path = "~/src/payment-service"  # omit to start with an empty folder
   ```

3. In `security-scan/PROMPT.md`, describe the task and say when it's done:

   ```markdown
   Audit this service for security bugs, starting with authentication and
   payment handling. Confirm each finding with a test, and write the findings
   to `$AGENTBOX_OUT/REPORT.md`. When you're done, create `$AGENTBOX_OUT/DONE`.
   ```

4. Check the task, sign in to your subscription, and start:

   ```sh
   agentbox check ./security-scan
   agentbox login ./security-scan
   agentbox start ./security-scan
   ```

`start` returns right away, and the agent works in the background. By default
it works on a private copy of your project, so your files stay unchanged.

## While it runs

Follow the task with any of these:

```sh
agentbox logs --follow ./security-scan   # the agent's output as it happens
agentbox health ./security-scan          # status and blockers, --json too
agentbox dashboard                       # every task at http://127.0.0.1:8765
```

`health` shows the task's phase: `running`, `done`, `stopped`,
`login-required` or `exited`. It also shows the latest activity, when the next
turn starts, and anything the agent wrote to `out/BLOCKERS.md`.

The dashboard shows each task as a header card, then alerts, then the
agent's work beside a sidebar of meters. The header card holds:

- its name, phase and when the agent last wrote output
- what the agent is doing in words. While it waits, the dashboard shows when
  the next turn starts and, for a usage limit, how much of the limit is used.
  Before a retry, and once the task has exited, it shows why the last turn
  failed. An exited task also shows the sandbox's last message, such as a VM
  failure. A task that is not running shows the command that continues it.
- tiles for when the run started, the turn out of the turns allowed, how long
  the current session has run, and when `out/PROGRESS.md` last changed
- its folder, project, effort, and the models its lead agent and subagents
  use, as the log names them

Alerts follow for a blocker, the last allowed turn, and subagents that failed
in the current session.

The work column holds:

- the last 3 lines of `out/PROGRESS.md` as a timeline, with every earlier line
  expandable. A line that starts with an RFC 3339 time, such as
  `2026-12-24T08:42:12Z unit 14 started`, shows that time in its own column.
  A file over 1 MiB shows only its last 1 MiB.
- running subagents and background commands, with each subagent's model, what
  it is doing and how long it has run. Once the task stops, ones it never
  finished are listed as left unfinished.
- collapsed, the last 5 subagents and commands that finished, with how long
  they ran and why any failed
- collapsed, the last 10 tool calls, with who made them and when, and the
  output of any that failed. Repeated calls are merged into one row. Calls
  older than 10 minutes are greyed out.

Long commands show their first line and expand to the whole command.

The sidebar holds:

- how much of each usage limit is used and when it resets, in amber from 75%
  and red from 90%. A limit past its reset shows as reset until the provider
  reports it again.
- while the task runs, the VM's host CPU and memory use, and how much its disk
  image holds and grew over the last hour, measured while the dashboard is
  open

The page refreshes every 3 seconds and keeps expanded parts open. It shows
times in the time zone of the machine that runs `agentbox dashboard`, from
`TZ` or `/etc/localtime`, and names that zone at the bottom. It says when it
cannot reach the dashboard.

Stop and continue a task at any time:

```sh
agentbox stop ./security-scan
agentbox resume ./security-scan
```

`stop` keeps everything. `resume` picks up where the agent left off, with the
memory, CPU and disk sizes now under `[limits]` in `run.toml`. Other settings
keep the values the task started with. A finished task can't be resumed.

When the task ends, read its results in `security-scan/out/`.

## Clean up a task

Stop the task and let any login or exec command finish. Save the log outside
the task's private state if you want to keep it.

```sh
agentbox stop ./security-scan
agentbox logs ./security-scan > security-scan.log
agentbox clean ./security-scan
```

Review the preview before answering `y` or `yes`. `DONE` is the agent's
claim that the results are complete. Check the files yourself, especially
when the listing omits entries. **Cleanup cannot be undone.** In copy mode
you lose project edits that the agent didn't save in `out/`. Use `-y` or
`--yes` to skip the question, including when stdin isn't a terminal. The
preview and sign-out checks still run.

Agentbox signs out every retained task disk, including disks from earlier
settings, then removes the disks, scratch files, log, saved run and dashboard
record. It keeps `run.toml`, `PROMPT.md`, your project, references and all
results, including `out/BLOCKERS.md`. A regular `out/DONE` marks a finished
task. Cleanup removes that file and `out/PROGRESS.md` so you can run
`login` and `start` again. Old results stay in `out/`. An unfinished task
keeps everything in `out/`, including working files, and cannot be resumed
after cleanup. Disk deletion is not a secure erase.

For each installed sign-in, Agentbox runs the provider's logout in a
temporary disk overlay. It requires exit code zero and an HTTP 2xx response
observed by the host at that provider's revocation endpoint. This means the
server accepted the request. An issued access token may still work until
it expires. A hostile agent could have copied the token, submitted another
token or tampered with the logout.

If sign-out fails or cannot be confirmed, the command exits 1 and keeps the
current task for a retry. It stops at the first failure. The VM has 30
seconds to boot before the separate 60-second logout deadline per provider.
Restore connectivity, KVM, the SDK, image or
`run.toml` as needed, then run `clean` again. Earlier remote revocations
cannot be undone. The printed manual deletion command can leave a token
valid and removes only private state. Agentbox never runs that command.
A task with no disks needs no VM or manifest.

After an interruption, rerun `clean` to finish removing signed-out state.
If you started a new run meanwhile, the preview shows both directories.
The previous one is removed first. The new run's record, signals and disks
remain until its own sign-out succeeds. Avoid starting a new command during
cleanup. The final disk check cannot exclude a new disk created between
that check and the rename.

If you suspect compromise, revoke the task's Claude Code sign-in under
[Claude Code settings](https://claude.ai/settings/claude-code) or Settings →
Account → Where you're logged in. [ChatGPT Active sessions](https://help.openai.com/en/articles/20001257-managing-active-sessions-in-chatgpt)
excludes Codex CLI. [Contact OpenAI Support](https://help.openai.com/en/articles/6614161-how-can-i-contact-support)
about an exposed Codex sign-in. Never send token values.

## Choose what the agent can access

The agent can install and run anything inside its VM without asking. Outside
the VM, it reaches only what you share.

### Your project

`workspace.mode` decides what happens to the agent's edits:

- `"copy"` (default): the agent works on a private copy. Its edits stay in the
  VM, and you get its results through `out/`.
- `"host"`: the agent works in your checkout. Its edits and commits appear in
  your folder as it works. Use this to have the agent build from a plan, for
  example, and review its commits.

For host mode, use a dedicated, standalone Git checkout, not a worktree.
Agentbox hides the checkout's `.git/config` and `.git/hooks`. The agent's
commits are unsigned, by `Agentbox <agentbox@localhost>`.

### Extra folders

To give the agent more to read, such as a plan, docs or other code, list
folders as references. They're read-only:

```toml
[workspace.references]
plan = "~/plans/payment-retries"
```

The agent finds this one at `/refs/plan`. For more on sharing tools, see
[Share host tools and data](#share-host-tools-and-data).

> **Note:** You decide what the agent can read. Agentbox shares only your
> project and the references you list, and it doesn't check their contents.
> Never share a folder that holds credentials, such as `~/.ssh`, `~/.aws`,
> `~/.gnupg`, `~/.config/gh` or `~/.claude`, or one that contains them, such as
> `~` or `/home`.

### What stays protected

- Agentbox doesn't share host credentials, tokens or sockets. `agentbox login`
  stores your subscription sign-in on the task's VM disk, where the agent
  can read it.
- On your host, the agent writes only to `out/`, plus your checkout in host
  mode. Review those changes before trusting them.
- The VM can reach any public host over HTTP or HTTPS. Services on your
  host are blocked. Untrusted code could send your subscription sign-in
  or anything you share to an outside server. Share only what the task needs.

## Write better prompts

The agent sees these paths:

| Path | What it is |
| --- | --- |
| `/workspace/project` | Your project. The agent starts here. |
| `/workspace/scratch` | Plans, notes, logs and build output on the VM disk. |
| `$AGENTBOX_OUT` | The task's `out/` folder. |
| `/refs/<name>` | Each reference. |
| `/PROMPT.md` | Your prompt. |

In both copy and host mode, scratch files survive stops and resumes. They
disappear when you delete the VM disk. Agentbox tells the agent to save
all results in `$AGENTBOX_OUT`, including patches, crashes and reproducers.
File locations you specify in the prompt take precedence.

Before creating `DONE`, the agent is asked to review `$AGENTBOX_OUT`, add
missing results, keep every file the results refer to and remove leftover
working files. Review the folder yourself before deleting the VM disk.

These files also belong in `$AGENTBOX_OUT`:

- `DONE`: created when the task is finished.
- `BLOCKERS.md`: anything that needs you. `agentbox health` shows it.
- `PROGRESS.md`: updated as work advances. After three turns in a row that end
  within two minutes without an update, Agentbox pauses the task for 30
  minutes, so a stuck agent doesn't use up your quota.

You don't need to explain the VM. Agentbox tells the agent what it needs to
know, such as how HTTPS works for containers and that `/tmp` is cleared when
the VM stops.

## Run long tasks

Agentbox sends `PROMPT.md` in turns until the agent creates `DONE`. Each turn
continues the same conversation. Along the way, it handles problems by itself:

- **Usage limits:** it waits for your limit to reset. This doesn't count as an
  attempt.
- **Failed turns:** it retries after 1 minute, then waits twice as long each
  time, up to 30 minutes. A turn that updates `PROGRESS.md` starts this again
  at 1 minute.
- **Hung turns:** it ends a turn that runs longer than its time limit.
- **Expired sign-in:** the task stops as `login-required`. Run
  `agentbox login ./security-scan`, then `agentbox resume ./security-scan`.

Adjust this under `[recovery]`:

```toml
[recovery]
attempts = 8              # turns in a row without a PROGRESS.md update
timeout_seconds = 3600    # time limit for each turn
resume_session = true     # false starts a new conversation each turn
```

The task stops after `attempts` turns in a row that don't update
`PROGRESS.md`. A turn that updates it, even one that fails, resets the count,
and so does each `resume`. For a task that runs for days, raise
`timeout_seconds`, and raise `attempts` if a network outage might last hours.

## Size the VM

```toml
[limits]
memory_gib = 8    # default 1
cpus = 4          # default 2
disk_gib = 40     # default: the image's size
```

- **Memory:** exactly 2 GiB can't boot because of a QEMU bug, so Agentbox
  rejects it. Use 1, or 3 or more.
- **Disk:** each task has its own disk, a copy of the image. Raise `disk_gib`
  for downloads, builds and caches. A disk only grows. To grow a stopped task's
  disk, raise `disk_gib` and run `agentbox resume`.
- **`/tmp`:** kept in memory, up to half of the VM's memory, and cleared when
  the VM stops. Everything else is kept on disk.
- **VMs inside the VM:** for tasks that start their own VMs, such as AFL++ Nyx
  mode, set `kvm = true` under `[devices]`. Your host must support nested
  virtualization.

## Share host tools and data

Share what the agent would otherwise download or rebuild: toolchains, source
code, specifications, skills and earlier results. This saves time and quota,
and your copies stay unchanged. Name each one in `PROMPT.md`.

Some tools, like AFL++ with Nyx mode, only work at the path where they were
built. Add `host_path = true` to show a reference at its host path as well:

```toml
[workspace.references]
aflpp = { path = "~/AFLplusplus", host_path = true }
```

The agent then finds it at `/refs/aflpp` and at the same absolute path as on
your host, so your prompt can use host paths too. The agent learns that path.
Paths under system folders, such as `/usr` or `/etc`, can't use this.

A program built on your host runs in the VM if the image has its libraries.
To check, run `agentbox exec ... -- ldd /data/refs/<name>/<program>` and add
any missing libraries to the image. Things to know:

- A tool that writes into its own folder needs a copy in the VM.
- Git can't clone from a reference.

## Docker and HTTPS inside the VM

The image starts Docker at boot. The VM's HTTPS goes through a proxy with its
own certificate authority. The VM trusts it, but containers don't. Give
containers the VM's `/etc/ssl/certs/ca-certificates.crt`, for example as a
read-only volume or a build mount.

For a build you can't edit, rebuild each base image under the same tag with
that file at `/etc/ssl/certs/ca-certificates.crt` and
`/etc/gondolin/mitm/ca.crt` in `/usr/local/share/ca-certificates/`. Builds that
don't pass `--pull` then use your patched image.

## Reference

### `run.toml`

Relative paths are relative to the task folder, and `~` is your home folder.

| Setting | Meaning | Default |
| --- | --- | --- |
| `agent` | `"claude"` or `"codex"` | required |
| `model` | Model for the agent | the agent's default |
| `effort` | Reasoning effort, such as `"high"` | the agent's default |
| `gondolin.sdk` | The VM runtime's `dist/src/index.js` | required |
| `gondolin.image` | The guest image folder | required |
| `gondolin.kernel_args` | Extra kernel arguments used only by `start` and `resume` | none |
| `workspace.path` | Your project | an empty folder |
| `workspace.mode` | `"copy"` or `"host"` | `"copy"` |
| `workspace.references` | Read-only folders | none |
| `limits.memory_gib` | Memory in GiB | 1 |
| `limits.cpus` | CPUs | 2 |
| `limits.disk_gib` | Minimum disk size in GiB | the image's size |
| `devices.kvm` | Allow VMs inside the VM | `false` |
| `recovery.attempts` | Turns in a row without progress | 8 |
| `recovery.timeout_seconds` | Time limit per turn | 3600 |
| `recovery.resume_session` | Continue the same conversation | `true` |

Settings are fixed when a task starts. To change them, use a new task folder.
Each task folder needs its own `agentbox login`, because sign-in is stored
with the task. Agentbox uses your Claude or ChatGPT subscription, not an API
key.

`out/` can't overlap your project, a reference or `PROMPT.md`. In host mode, a
reference also can't sit inside your checkout.

### The guest image

[`image/`](image/) builds an Ubuntu 26.04 image with Claude Code, Codex,
Docker, Go, Rust, JDK 21, Maven, Node.js, tmux and common build tools. It also
has the libraries a host-built AFL++ with Nyx mode needs. Use an Ubuntu 26.04
host, so programs built on your host also run in the VM.

Rebuild the image only when no unfinished task has a disk. Even a task
you signed in to with `agentbox login` but haven't started has a disk.
Booting it with the new kernel uses the old kernel modules on disk.
If the versions differ, Docker can no longer start on that disk.

Every VM runs the host's Agentbox binary, including `login` and `exec`.
The guest needs the same CPU architecture, a compatible ELF loader and
compatible libraries (including glibc for a GNU build). The control share
must allow execution. If the binary cannot start, check the loader error
and rebuild Agentbox for a compatible system. There is no shell fallback.

For `login` and `exec`, Agentbox mounts a temporary directory containing
only that binary read-only at `/data/control`. Login receives no project,
prompt, references, output directory or task environment. Background
runs also share the saved prompt. Each `resume` replaces the saved binary
with the current host executable before starting the worker. It keeps the
original prompt and agent settings and reapplies the current resource limits.
Start a new task for runs saved before the direct supervisor command.

To build your own image instead, include Claude Code or Codex, a shell, Git, CA
certificates and `resize2fs`, and match your host's processor and C library.
See the [Gondolin image guide](https://earendil-works.github.io/gondolin/custom-images/).

### Files in a task folder

| File or folder | What it is |
| --- | --- |
| `PROMPT.md` | The agent's instructions |
| `run.toml` | The task's settings |
| `out/` | Results the agent writes |
| `.agentbox-gondolin/` | The task's VM disk, sign-in and run state |

Keep `.agentbox-gondolin/` while you might resume. In copy mode it also holds
the agent's copy of your project.

### Run one command

`agentbox exec` runs one command in a fresh VM with the task's project, and
returns its exit status. References are at `/data/refs/<name>`, and at their
host paths with `host_path = true`. Results go to `$AGENTBOX_OUT`. Add
`--persist` to keep the VM disk between runs. VMs inside the VM need a
background task.

```sh
agentbox exec ./security-scan -- git status
```
