# Using Agentbox

## Set up

Use an x86-64 Linux machine with access to `/dev/kvm`. Install stable Rust,
Node.js 22.19 or newer with npm, Docker, QEMU with `qemu-img`, e2fsprogs
and lz4. Use a Claude or ChatGPT subscription. API keys aren't supported.

From the Agentbox checkout, install the command and the VM runtime.
Make sure `~/.cargo/bin` is on your PATH.

```sh
cargo install --locked --path .
mkdir -p ~/agentbox-tools
npm install --prefix ~/agentbox-tools @earendil-works/gondolin@0.14.0
```

[Build the guest image](#build-or-update-the-guest-image) once before
your first task. The examples use that image and the paths above.

## Run your first task

Start in an empty folder. Each task gets a folder, a prompt and its own
subscription sign-in. This one needs no project. For Claude Code,
use `agent = "claude"`.

```sh
mkdir hello
cat > hello/run.toml <<'EOF_TASK'
agent = "codex"
[gondolin]
sdk = "~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
image = "~/agentbox-guest"
EOF_TASK
cat > hello/PROMPT.md <<'EOF_PROMPT'
Write a Python program that prints the squares of 1 through 10.
Save the program in $AGENTBOX_OUT/squares.py and its output in
$AGENTBOX_OUT/squares.txt. Check the output, then create $AGENTBOX_OUT/DONE.
EOF_PROMPT
agentbox check hello
```

Check validates the settings and paths. Try a real boot before signing in.

```sh
agentbox exec hello -- python3 --version
```

**Only run code you trust.** Agentbox keeps host credentials and sockets
out of the VM. It doesn't inspect the folders you share. Never share your
home folder, keys or other secrets. Keep `~/.ssh`, `~/.aws`, `~/.gnupg`,
`~/.config/gh`, `~/.claude`, `~/.codex` and any folder that contains them
out of the project and references.

Login stores a subscription sign-in on the task's VM disk where the
agent can read it. Host services are blocked,
but any public HTTP or HTTPS host is reachable. Untrusted code could send
out the sign-in or anything you share.

Sign in when prompted. Login sees no project, references, output or prompt.
Start returns as soon as the background worker takes over.

```sh
agentbox login hello
agentbox start hello
agentbox logs --follow hello
agentbox health hello
```

When the phase is `done`, read `hello/out/squares.txt`. Expect ten numbers
from 1 through 100. Inspect the program before running it yourself.
`DONE` means the agent thinks it finished.

## Work on your own project

Suppose `prices/` is a Python project with a rounding bug. Create a task
beside it. The path in `run.toml` is relative to the task folder.

```sh
mkdir rounding
cat > rounding/run.toml <<'EOF_TASK'
agent = "codex"
[gondolin]
sdk = "~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
image = "~/agentbox-guest"
[workspace]
path = "../prices"
mode = "copy"
EOF_TASK
cat > rounding/PROMPT.md <<'EOF_PROMPT'
In prices.py, total(["0.10", "0.20"]) must return exactly Decimal("0.30").
Keep the list-of-strings input. Add a regression test in test_prices.py,
fix the calculation and run python3 -m unittest. Use only the standard library.
Save the test output in $AGENTBOX_OUT/tests.txt and a unified diff of both
files in $AGENTBOX_OUT/rounding.patch with a/ and b/ path prefixes.
Create $AGENTBOX_OUT/DONE only when the tests pass and both files are saved.
EOF_PROMPT
agentbox check rounding
agentbox login rounding
agentbox start rounding
agentbox logs --follow rounding
agentbox health rounding
```

Copy mode gives the agent a private copy of the project. Your original
files stay unchanged. Once the task finishes, read the test results and
the entire patch. Check which files it touches. If you approve the changes,
try them on a clean checkout with the `patch` utility. Run the last command
only if the dry run succeeds.

```sh
cat rounding/out/tests.txt rounding/out/rounding.patch
patch -d prices -p1 --dry-run < rounding/out/rounding.patch
patch -d prices -p1 < rounding/out/rounding.patch
```

Use `mode = "host"` when you want to see edits immediately or copying the
project would take too much space. The agent can overwrite or delete files
in `workspace.path`. Give it a dedicated standalone Git checkout. A linked
worktree won't work. Agentbox hides Git config and hooks. The agent's
commits are unsigned and use `Agentbox <agentbox@localhost>`. Review them.

### Write a useful prompt

Give a concrete example of success. Name the files to read, constraints,
tests and deliverables. Tell the agent where to save results and what
to do if it gets stuck. These paths are available during background work.

| Path in the VM | Purpose |
| --- | --- |
| `/PROMPT.md` | The agent can reread your instructions. |
| `/workspace/project` | The agent starts here, in the project or an empty folder. |
| `/refs/<name>` | Each reference is a read-only folder you chose. |
| `/workspace/scratch` | Plans and builds survive stops and restarts. |
| `/tmp` | Temporary files use up to half the VM's RAM and disappear on stop. |
| `$AGENTBOX_OUT` | Files here appear in the task's `out/` on your machine. |

Ask the agent to record milestones in `$AGENTBOX_OUT/PROGRESS.md`.
Updating it resets the attempt count even if the turn fails. Use
`BLOCKERS.md` in the same folder to explain what needs your help.
The agent should create a regular file called `DONE` there when it has
checked and saved the results. Agentbox stops when it sees this file.

## Everyday use

Run `agentbox dashboard` and open <http://127.0.0.1:8765> to see progress,
blockers, usage limits and VM activity across tasks. Use
`agentbox dashboard hello` for one task. For scripts, use
`agentbox health --json hello`. Press Ctrl-C to leave the dashboard or
stop following logs without stopping the task.

### Pause and continue

```sh
agentbox stop hello
agentbox resume hello
```

Stopping a task keeps its disk and files. Before you resume, you can change
the CPU, memory and disk limits in `run.toml`. Agentbox keeps the original
prompt and all other settings as they were when you started the task.
Resuming resets the attempt count. You can't resume a finished task.

### Open a shell

```sh
agentbox exec hello -- bash
agentbox exec --persist hello -- bash
```

Bash reads commands even if it shows no prompt. Type `exit` to leave.
Each command boots a separate VM and returns the command's exit status.
It can't attach to the background task. Use `--persist` to reuse the disk
between exec commands. Both can write to `out/` and, in host mode, the
checkout. References appear at `/data/refs/<name>` during exec.

### Collect results and clean up

Save the files you need in `out/` before you clean up. Stop the task
and close any login or exec sessions. Save the log if you want to keep it.

```sh
agentbox stop hello
agentbox logs hello > hello.log
agentbox clean hello
```

**Cleanup is permanent.** Check the results yourself because the preview
may omit some files. When you answer `yes`, Agentbox signs out on each
disk and deletes the disks, log and dashboard entry. This also removes
scratch files and any changes left in a private project copy. You can't
resume the task or rely on disk deletion to securely erase data.

Leave the hidden `.agentbox-gondolin/` folder private and intact until
cleanup. Don't start another command for this task during cleanup.
If you have no terminal, use `-y` or `--yes` to skip the question.
Agentbox still checks that sign-out succeeded.

Your prompt, settings, project and references stay in place. For a finished
task, Agentbox removes `out/DONE` and `out/PROGRESS.md` and keeps the
other results. For unfinished work it keeps everything in `out/`.
If you sign in and start again in the same folder, old results will
still be there.

## Settings

Edit `run.toml` before login. Agentbox resolves relative paths from
the task folder. Use `~` for your home folder. You can write
`limits.cpus = 4` before the first section or put `cpus = 4` under
`[limits]` as shown in the [example](example/run.toml). Use positive whole
numbers for sizes and counts.

| Key | Meaning | Default | Example |
| --- | --- | --- | --- |
| `agent` | Claude Code or Codex | Required | `"claude"` or `"codex"` |
| `model` | Provider model name | Provider choice | `"sonnet"` |
| `effort` | Lowercase reasoning level | Provider choice | `"high"` |
| `gondolin.sdk` | Runtime entry file | Required | `"~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"` |
| `gondolin.image` | Guest image folder | Required | `"~/agentbox-guest"` |
| `gondolin.kernel_args` | Extra kernel arguments for background work | `[]` | `["quiet"]` |
| `workspace.path` | Project folder | Empty workspace | `"~/src/app"` |
| `workspace.mode` | Private copy or direct edits | `"copy"` | `"host"` |
| `workspace.references.plan` | Read-only folder named plan | None | `"~/plans"` or `{ path = "~/plans", host_path = true }` |
| `limits.memory_gib` | RAM in GiB | 1 | `8` |
| `limits.cpus` | Virtual CPUs | 2 | `4` |
| `limits.disk_gib` | Minimum disk size in GiB | Image size | `40` |
| `devices.kvm` | Nested VMs for background work on supported hosts | `false` | `true` |
| `recovery.attempts` | Consecutive turns without progress | 8 | `12` |
| `recovery.timeout_seconds` | Maximum seconds per turn | 3600 | `7200` |
| `recovery.resume_session` | Continue the conversation across turns | `true` | `false` |

Keep the task folder outside the project and all reference folders.
In host mode, keep references outside the checkout. Use a name such as
`plan` for each reference. Names can contain letters, digits, underscores
and hyphens.
Tell the agent to read `/refs/plan`. If a tool needs the same absolute
path it uses on your machine, set `host_path = true` for its reference.
This also reveals that path to the agent. System paths such as `/usr`
are reserved. You can't clone a Git repository from a reference.
Copy tools into the workspace if they write into their own folders.

## When something goes wrong

- **Login required.** Run `agentbox login hello`, then `agentbox resume hello`.
- **Stopped or exited.** Read `agentbox logs hello` and `out/BLOCKERS.md`.
  Resolve the problem and resume.
- **Waiting.** Usage limits pause work without spending an attempt. After a
  failed turn, Agentbox waits a minute before retrying. Each further
  failure doubles the wait up to 30 minutes. Three successful
  turns under two minutes without progress trigger a 30-minute pause.
- **VM won't boot or runs out of space.** Check KVM access and image paths.
  The VM won't boot with exactly 2 GiB of RAM. Set `limits.memory_gib`
  to 1 or at least 3. To grow a disk, increase `limits.disk_gib` and
  resume the task. You can't shrink the disk.
- **HTTPS fails in Docker.** Copy `/etc/ssl/certs/ca-certificates.crt`
  from the guest into the container or build environment so it trusts
  the VM's HTTPS proxy.
- **Cleanup interrupted.** Run `agentbox clean hello` again. Agentbox
  finishes deleting the old signed-out files before it cleans a new run.
  If there are no disks, cleanup works without a VM or `run.toml`.
- **Sign-out unconfirmed.** Agentbox stops at the first failure and keeps
  the current task. Any earlier sign-outs still apply. Fix the reported
  problem with the connection, KVM, runtime, image or settings and retry.
  Agentbox prints a manual deletion command but never runs it. That command
  deletes private task files and may leave the sign-in valid.

For each sign-in, cleanup requires a successful logout and a response
from the provider accepting a revocation request.
An issued access token may work until expiry. A hostile guest could copy
the token or submit a different one. If exposed, revoke the
[Claude Code session](https://support.claude.com/en/articles/10310342-how-do-i-log-out-of-all-active-sessions)
or [contact OpenAI Support](https://help.openai.com/en/articles/6614161-how-can-i-contact-support).
The [ChatGPT active sessions](https://help.openai.com/en/articles/20001257-managing-active-sessions-in-chatgpt)
list excludes Codex CLI. Never send tokens to support.

## Build or update the guest image

Run these commands from the Agentbox checkout. The first builds an Ubuntu
26.04 image with both agents, Docker and development tools. The second
turns it into the guest image used by `run.toml`.
The build needs several GB of temporary space, which may not fit in `/tmp`.

**Before updating, finish and clean up tasks that use the old image.**
Include tasks where you signed in but never started work. Booting an old
disk with a new kernel can break Docker if the kernel modules no longer
match.

```sh
docker build -t agentbox-guest docs/image
TMPDIR=$HOME npx --prefix ~/agentbox-tools gondolin build --config docs/image/build.json --output ~/agentbox-guest
```

Each build leaves an extra copy of about 5 GB in `~/.cache/gondolin/images`,
even with `--output`. Agentbox doesn't use these copies. The command below
asks for confirmation, then removes **every untagged Gondolin image**,
including those built for other projects. It keeps `~/agentbox-guest`.

```sh
npx --prefix ~/agentbox-tools gondolin image rm --untagged
```

Every VM runs the Agentbox executable from your host. The guest must
allow programs to run from shared folders. It needs a compatible CPU
architecture, program loader and libraries, including glibc. If Agentbox
can't run there, rebuild it on a system compatible with the guest.

If you build a [custom image](https://earendil-works.github.io/gondolin/custom-images/),
include your agent's command-line tool, a shell, Git, trusted CA
certificates and `resize2fs`.
