# Using Agentbox

## Set up

To run Agentbox, you need an x86-64 Linux machine with read and write
access to `/dev/kvm` and a Claude or ChatGPT subscription. Agentbox does not
support API keys.

Install Node.js 22.19 or newer with npm, Docker, QEMU with `qemu-img`,
e2fsprogs and lz4. Then install the Gondolin runtime that starts the VM.

```sh
mkdir -p ~/agentbox-tools
npm install --prefix ~/agentbox-tools @earendil-works/gondolin@0.14.0
```

### Download a release

Choose a tag from the
[release page](https://github.com/NishantBansal2003/agentbox/releases).
Use a recent GitHub CLI (`gh`) with `gh attestation verify` and sign in
with `gh auth login` if needed. From an empty folder, download the archive
and checksum for that tag.

```sh
tag=v0.1.0-rc.1
folder="agentbox-$tag-x86_64-linux"
archive="$folder.tar.gz"
gh release download "$tag" --repo NishantBansal2003/agentbox \
  --pattern "$archive" --pattern SHA256SUMS
sha256sum -c SHA256SUMS
gh attestation verify "$archive" --repo NishantBansal2003/agentbox
```

The checksum detects a corrupted download. The attestation verifies
that the archive came from a workflow in the Agentbox repository. Only
continue if both checks pass. In the same shell, unpack the release and
install the binary. Keep the folder for the guest image build.

```sh
tar -xzf "$archive"
cd "$folder"
install -Dm755 agentbox "$HOME/.local/bin/agentbox"
export PATH="$HOME/.local/bin:$PATH"
```

Add the `export` line to your shell profile if `~/.local/bin` isn't already
on your `PATH` in new shells.

### Build from source instead

If you prefer to build from a checkout, install stable Rust and make sure
`~/.cargo/bin` is on your `PATH`. Run this from the root of the checkout.

```sh
cargo install --locked --path .
```

## Build or update the guest image

Build the image once before your first task. You can reuse it for other
tasks, each of which gets its own disk and subscription sign-in.

**Before you replace an existing image, finish and [clean up](#clean-up)
every task that uses it**, including any you signed in to but never started.
If you boot an old disk with a new kernel, Docker can break because the
kernel modules no longer match.

From the unpacked release folder or the root of the checkout, build an
Ubuntu 26.04 image with both agents, Docker and development tools.
The second command turns it into the guest image you'll name in `run.toml`.
It uses your home folder for several GB of
temporary files because `/tmp` may be too small.

```sh
docker build -t agentbox-guest docs/image
TMPDIR=$HOME npx --prefix ~/agentbox-tools gondolin build --config docs/image/build.json --output ~/agentbox-guest
```

Even with `--output`, each build leaves about 5 GB in
`~/.cache/gondolin/images`. Agentbox uses `~/agentbox-guest`, so you can
reclaim that space. Check what else you keep in the cache first. The
following command asks for confirmation, then removes **every untagged
Gondolin image**, including images for other projects. It leaves
`~/agentbox-guest` in place.

```sh
npx --prefix ~/agentbox-tools gondolin image rm --untagged
```

If you build a [custom image][image], include your agent's CLI, a shell,
Git, trusted CA certificates and `resize2fs`. Every VM runs a copy of the
Agentbox binary from your host, so the guest must allow execution from
shared folders and have a compatible CPU architecture. The release binary
is statically linked. If you build a dynamically linked binary, the guest
also needs a compatible program loader and libraries, including glibc for
a glibc build.

## Build a feature from a spec

Suppose you want to add SHRINCS, a post-quantum signature scheme for Bitcoin,
to a Rust library. Its draft spec, [BIP 363][bip363], comes with slow but
readable Python code, which gives an agent something to test its own version
against. You want to let it work through the spec overnight and review the
changes in the morning.

Start with your own copy of the BIP. While it's a draft, you can fetch it
from its pull request.

```sh
git clone --depth 1 https://github.com/bitcoin/bips ~/src/bips
git -C ~/src/bips fetch --depth 1 origin pull/2407/head
git -C ~/src/bips switch --detach FETCH_HEAD
```

If you don't have a library to extend, create one with
`cargo new --lib ~/src/shrincs-rs`. Either way, commit your files before you
start, so the patch contains only the agent's changes.

By default, Agentbox copies the project to the task's disk. The agent can
edit that copy without changing your checkout. The BIPs are shared as a
read-only reference, so the agent can't change the spec or the code that
checks its work.

**Only run code you trust.** Agentbox keeps host credentials and sockets
out of the VM, but it doesn't check shared files for secrets. Never share
your home folder, keys or other secrets. Keep `~/.ssh`, `~/.aws`, `~/.gnupg`,
`~/.config/gh`, `~/.claude`, `~/.codex` and any folder that contains them out
of the project and references.

Choose a place outside the project and all reference folders for your task.
Create `build-shrincs/run.toml` there to tell Agentbox which agent, runtime,
image, project and references to use. This example uses Claude Code. For
Codex, change the first line of the file to `agent = "codex"`.

```sh
mkdir build-shrincs
cat > build-shrincs/run.toml <<'EOF'
agent = "claude"

[gondolin]
sdk = "~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
image = "~/agentbox-guest"

[workspace]
path = "~/src/shrincs-rs"

[workspace.references]
bips = "~/src/bips"
EOF
```

Since the edits stay on the private disk, ask for a patch you can apply
later. In `PROMPT.md`, tell the agent to save it alongside the test results
in `$AGENTBOX_OUT`. You'll find those files in `build-shrincs/out/` on your
machine. Inside the VM, the BIPs are in `/refs/bips`.

```sh
cat > build-shrincs/PROMPT.md <<'EOF'
Read /refs/bips/bip-0363.md and add SHRINCS signature verification to this
Rust library, one section of the spec at a time. Record each finished
section in $AGENTBOX_OUT/PROGRESS.md.

Make test signatures with /refs/bips/bip-0363/impl/shrincs.py, the BIP's own
Python code. Accept every valid signature and reject it after changing any
single bit. Then fuzz the library for ten minutes to check that bad input
never crashes it.

If you need a decision from me, such as what the public API should look like,
explain the options in $AGENTBOX_OUT/BLOCKERS.md and carry on with work that
doesn't depend on it. Check that file for my answer at the start of each turn.

Run the full test suite. Save the output in $AGENTBOX_OUT/tests.txt and
explain how you tested each part of the spec in $AGENTBOX_OUT/report.md.
Save all changes, including new files, as a unified diff with a/ and b/
prefixes in $AGENTBOX_OUT/shrincs.patch. Create $AGENTBOX_OUT/DONE only
when the tests pass and you've checked the saved files.
EOF
```

## Check the task and boot the VM

From the folder that contains `build-shrincs`, check the settings and paths.
If you see `run configuration is valid`, try a real boot before signing in.
The second command runs Python in a fresh VM and should print its version.

```sh
agentbox check build-shrincs
agentbox exec build-shrincs -- python3 --version
```

## Sign in and start

Follow the prompts to sign in. During login the VM has no access to your
project, references, output or prompt. Once you start the task, **the
agent can read the sign-in on its disk and everything you share**. The VM
blocks access to host services but can reach public HTTP and HTTPS sites.
Code running there could send your sign-in or files to any of them.

```sh
agentbox login build-shrincs
agentbox start build-shrincs
```

## Watch the run

`start` returns as soon as the background worker takes over. To see what
the agent is doing, follow the log. Press Ctrl-C to stop following it
without interrupting the task, then check the current phase.

```sh
agentbox logs --follow build-shrincs
agentbox health build-shrincs
```

For scripts, use `agentbox health --json build-shrincs`. If the phase is
anything other than `running` or `done`, see
[When something goes wrong](#when-something-goes-wrong).

To watch several tasks at once, run `agentbox dashboard` and open
<http://127.0.0.1:8765>. You'll see progress, blockers, usage limits and VM
activity. Use `agentbox dashboard build-shrincs` to focus on this task.
Ctrl-C closes the dashboard and leaves the tasks running.

## Review and apply the patch

The `done` phase means the agent thinks it finished. Before you run any
code it wrote, read the report and test output, then review the entire
patch. Check which files it touches and compare the changes with the BIP.
For example, look for the test that changes single bits and expects every
signature to fail. Without it, a verifier that accepts everything would pass.

```sh
cat build-shrincs/out/report.md build-shrincs/out/tests.txt
cat build-shrincs/out/shrincs.patch
```

If you approve the changes, use the `patch` utility on a clean checkout.
The dry run checks that the patch still applies to your files. The `-p1`
option strips the `a/` and `b/` prefixes you asked for in the prompt.

```sh
patch -d ~/src/shrincs-rs -p1 --dry-run < build-shrincs/out/shrincs.patch
```

Only if the dry run succeeds, apply the patch and rerun the test suite.

```sh
patch -d ~/src/shrincs-rs -p1 < build-shrincs/out/shrincs.patch
cargo test --manifest-path ~/src/shrincs-rs/Cargo.toml
```

Passing tests don't prove that new cryptographic code is safe. Have someone
who knows the scheme review it before real money depends on it.

## Clean up

**Cleanup is permanent.** Check `out/` yourself because the preview may
omit files. Make sure it contains everything you need from the VM.
You'll lose scratch files and any edits left in the private copy, and you
won't be able to resume. Deleting a disk doesn't securely erase its data.

Keep `.agentbox-gondolin/` private and intact until cleanup. Close any
login or exec sessions, stop the task if it's still running and save the
log if you want to keep it.

```sh
agentbox stop build-shrincs
agentbox logs build-shrincs > build-shrincs.log
```

Don't run another command for this task while cleanup is in progress.

```sh
agentbox clean build-shrincs
```

When you answer `yes`, Agentbox signs out on each disk before deleting the
disks, log and dashboard entry. Without a terminal, use `-y` or `--yes` to
skip the question. Agentbox still [checks each sign-out](#sign-out-fails).

Your prompt, settings, project and references stay in place. For a finished
task, Agentbox removes `out/DONE` and `out/PROGRESS.md` and keeps all other
results. For unfinished work, it keeps everything in `out/`. You'll still
see those files if you sign in and start again in the same folder.

## Work directly in a checkout

If you need to see edits as they happen or the project is too large to
copy, set `mode = "host"` under `[workspace]` before you sign in.
**The agent can overwrite or delete files in `workspace.path`.** Give it a
dedicated standalone Git checkout. Linked worktrees won't work. Keep the
checkout and reference folders separate so neither contains the other.

Agentbox hides the checkout's Git config and hooks. By default the agent
makes unsigned commits as `Agentbox <agentbox@localhost>`. Review them
before you use them.

## Write a useful prompt

A spec tells the agent what to build. Use the prompt to spell out how to
judge the result. For example, changing one bit of a valid signature gives
the agent a concrete way to check that the library rejects bad ones. Name
the files to read, any constraints, the tests to run and the results you
want to keep. For a job that ends in a report instead of a patch, see the
[sample audit of a Lightning node](example/PROMPT.md).

Use these paths in your instructions for background work.

| Path in the VM | Purpose |
| --- | --- |
| `/PROMPT.md` | The agent can reread your instructions. |
| `/workspace/project` | The agent starts here, in the project or an empty folder. |
| `/refs/<name>` | Each reference is a read-only folder you chose. |
| `/workspace/scratch` | Plans and builds survive stops and restarts. |
| `/tmp` | Temporary files use up to half the VM's RAM and disappear on stop. |
| `$AGENTBOX_OUT` | Files here appear in the task's `out/` on your machine. |

For long jobs, ask the agent to record milestones in
`$AGENTBOX_OUT/PROGRESS.md`. Each update resets the attempt count even if
the turn fails. Ask the agent to create a regular file called `DONE` in
the same folder only after checking and saving the results.

If the agent needs a decision from you, have it write the question in
`BLOCKERS.md` in the same folder. This doesn't pause the task. Agentbox
keeps starting turns until it sees `DONE`, sign-in fails or the agent runs
out of attempts, so tell the agent what it can work on while it waits for
[your answer](#the-task-needs-your-help).

## Pause and resume

If you need the machine for something else, stop the task while it's
running. Its disk and files will still be there when you resume.

```sh
agentbox stop build-shrincs
```

Before you resume, you can change the CPU, memory and disk limits in
`run.toml`. A disk can grow but can't shrink. Agentbox reuses the original
prompt and all other settings, and resets the attempt count.

```sh
agentbox resume build-shrincs
```

You can't resume a finished task or one you've cleaned up.

## Open a shell

To try a command in the guest environment, start Bash with `exec`. Each
invocation boots a separate VM and returns the command's exit status.
You can't attach to the background VM this way.

```sh
agentbox exec build-shrincs -- bash
```

Bash accepts commands even if you don't see a prompt. Type `exit` to leave.
The disk disappears when you exit unless you use `--persist`, which reuses
a separate disk across `exec --persist` commands.

```sh
agentbox exec --persist build-shrincs -- bash
```

Both shells can write to `out/` and, in host mode, to the checkout.
During `exec`, look for references under `/data/refs/<name>`.

## Settings

Edit `run.toml` before you sign in. Relative paths start at the task
folder, and `~` expands to your home folder. If the project sits beside
`build-shrincs`, put `path = "../shrincs-rs"` under `[workspace]`. Omit the
path to start with an empty folder in copy mode.

### Fuzz for longer

The example prompt asks for ten minutes of fuzzing. For a four-hour run, give
the VM more resources and raise the time limit for each turn, which is one
hour by default. If you've saved inputs from earlier fuzzing, for example in
`~/shrincs-corpus`, share them as a second reference. Before you sign in,
replace the last section of the
[task configuration](#build-a-feature-from-a-spec) with these three.

```toml
[workspace.references]
bips = "~/src/bips"
corpus = "~/shrincs-corpus"

[limits]
memory_gib = 8
cpus = 4
disk_gib = 40

[recovery]
timeout_seconds = 18000
```

The VM now gets four CPUs, 8 GiB of RAM and at least 40 GiB of disk space,
and each turn can take up to five hours. In `PROMPT.md`, ask for four hours
of fuzzing that starts from the saved inputs. Fuzzers add files to that
folder, so tell the agent to copy `/refs/corpus` to `/workspace/scratch`
first. Run `agentbox check build-shrincs` again after editing the settings.

Reference names can contain ASCII letters, digits, underscores and hyphens.
The name determines the path in the VM. You can't clone a Git repository
from a reference. If a tool writes to its own folder, copy it into the
workspace before running it.

If a tool needs a reference at the same absolute path it uses on your
machine, set `host_path = true` as shown in the table. This also reveals
that path to the agent. System paths such as `/usr` are reserved.

### All settings

Use positive whole numbers for sizes and counts. You can write
`limits.cpus = 4` before the first section or put `cpus = 4` under
`[limits]`, as in the [example configuration](example/run.toml).
If you enable `devices.kvm`, you can use nested VMs during background work
on supported hosts, but `exec` won't run with that setting enabled.

| Key | Meaning | Default | Example |
| --- | --- | --- | --- |
| `agent` | Claude Code or Codex | Required | `"claude"` or `"codex"` |
| `model` | Provider model name | Provider choice | `"sonnet"` |
| `effort` | Lowercase reasoning level | Provider choice | `"high"` |
| `gondolin.sdk` | Runtime entry file | Required | `"~/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"` |
| `gondolin.image` | Guest image folder | Required | `"~/agentbox-guest"` |
| `gondolin.kernel_args` | Extra kernel arguments for background work | `[]` | `["quiet"]` |
| `workspace.path` | Project folder | Empty workspace | `"~/src/shrincs-rs"` |
| `workspace.mode` | Private copy or direct edits | `"copy"` | `"host"` |
| `workspace.references.bips` | Read-only folder named bips | None | `"~/src/bips"` or `{ path = "~/src/bips", host_path = true }` |
| `limits.memory_gib` | RAM in GiB | 1 | `8` |
| `limits.cpus` | Virtual CPUs | 2 | `4` |
| `limits.disk_gib` | Minimum disk size in GiB | Image size | `40` |
| `devices.kvm` | Allow nested VMs | `false` | `true` |
| `recovery.attempts` | Consecutive turns without progress | 8 | `12` |
| `recovery.timeout_seconds` | Maximum seconds per turn | 3600 | `7200` |
| `recovery.resume_session` | Continue the conversation across turns | `true` | `false` |

## When something goes wrong

### The task needs your help

If `health` reports `login-required`, renew the sign-in with
`agentbox login build-shrincs`, then [resume the task](#pause-and-resume).
For `stopped` or `exited`, run `agentbox logs build-shrincs` to see what
happened.

If the agent asks a question in `build-shrincs/out/BLOCKERS.md`, write
your answer in that file. The example prompt tells the agent to check it
at the start of each turn. If the task has stopped, fix any remaining
problems and run `agentbox resume build-shrincs`. Editing `PROMPT.md`
has no effect on the run because `resume` uses the original prompt.

### The agent is waiting

A usage limit pauses work without spending an attempt. After a failed
turn, Agentbox waits a minute before retrying. Consecutive failures
without progress double the wait up to 30 minutes. If the agent completes
three successful turns in a row in under two minutes each without making
progress, Agentbox pauses for 30 minutes. See the
[turn loop](ARCHITECTURE.md#the-turn-loop) for the full schedule.

### The VM won't boot or runs out of space

Check your access to `/dev/kvm` and the SDK and image paths. The VM won't
boot with exactly 2 GiB of RAM, so choose 1 GiB or at least 3 GiB for
`limits.memory_gib`. If the disk fills up, increase `limits.disk_gib` and
[resume the task](#pause-and-resume).

### HTTPS fails in Docker

Containers need to trust the VM's HTTPS proxy. Copy the guest's
`/etc/ssl/certs/ca-certificates.crt` into the container or build environment.

### Cleanup was interrupted

Run `agentbox clean build-shrincs` again. Agentbox finishes deleting files
from the old signed-out task before cleaning a new run. If there are no
disks, cleanup works without a VM or `run.toml`.

### Sign-out fails

For each sign-in, cleanup requires both a successful logout and a response
from the provider accepting the revocation request. Agentbox stops at the
first failure and keeps the current task. Earlier sign-outs still apply.

Fix the reported problem with the connection, KVM, runtime, image or
settings, then [retry cleanup](#clean-up). Agentbox prints a manual deletion
command but never runs it. **That command deletes private task files and
may leave the sign-in valid.**

Even after a successful sign-out, an issued access token may work until
it expires. A hostile guest could copy the token or submit a different one.
If you suspect exposure, revoke the [Claude Code session][claude] or
[contact OpenAI Support][support]. The [ChatGPT active sessions][sessions]
list excludes Codex CLI. **Never send tokens to support.**

[bip363]: https://github.com/bitcoin/bips/pull/2407
[claude]: https://support.claude.com/en/articles/10310342-how-do-i-log-out-of-all-active-sessions
[support]: https://help.openai.com/en/articles/6614161-how-can-i-contact-support
[sessions]: https://help.openai.com/en/articles/20001257-managing-active-sessions-in-chatgpt
[image]: https://earendil-works.github.io/gondolin/custom-images/
