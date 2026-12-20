// Run an Agentbox command in a local VM through Gondolin 0.14.0.
import { constants, existsSync, lstatSync } from 'node:fs';
import { copyFile, mkdtemp, rename, rm } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

// Exit codes the shell convention assigns to each handled signal.
const SIGNAL_EXIT_CODES = { SIGINT: 130, SIGTERM: 143 };
// How often a background worker checks for the stop marker.
const STOP_POLL_MS = 100;
// How long the guest may take to flush a retained disk before closing.
const SYNC_TIMEOUT_MS = 5000;
// Guest home shared by login and background tasks, so sign-in persists.
const GUEST_HOME = '/var/lib/agentbox/auth';
// Gondolin's default PATH omits /usr/local, where image tools often live.
const GUEST_PATH = '/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin';
// Gondolin exposes each mount key below this guest directory.
const SHARES = '/data';
// The control share's prompt. src/commands/start.rs copies it there.
const CONTROL_PROMPT = `${SHARES}/control/PROMPT.md`;

// Request and Background in src/vm.rs define this JSON payload.
// Rust loads the bridge with --eval and passes the JSON argument after --.
const request = JSON.parse(process.argv[1]);
const { VM, RealFSProvider, ReadonlyProvider, ShadowProvider, createShadowPathPredicate,
  loadGuestAssets } = await import(pathToFileURL(request.sdk));

const abort = new AbortController();
let interrupted;
for (const [signal, status] of Object.entries(SIGNAL_EXIT_CODES)) {
  process.once(signal, () => {
    interrupted = status;
    abort.abort();
  });
}

let vm;
// The detached worker receives agentbox stop through a host-side marker file.
const stopPoll = request.background ? setInterval(() => {
  if (!existsSync(request.background.stop_marker)) return;
  interrupted = SIGNAL_EXIT_CODES.SIGTERM;
  abort.abort();
}, STOP_POLL_MS) : undefined;
try {
  if (request.disk !== null) await prepareDisk(request.disk, request.image);
  vm = await VM.create({
    sandbox: sandboxOptions(),
    // Gondolin grows a smaller disk with qemu-img, then runs resize2fs in the
    // guest. It never shrinks a disk.
    rootfs: request.disk_gib === null ? undefined : { size: `${request.disk_gib}G` },
    // Keep only /tmp in memory. Gondolin's defaults also put /root, /var/tmp,
    // /var/cache and /var/log there, which loses work on stop and uses RAM.
    tmpfs: { '/tmp': {} },
    vfs: { mounts: shareMounts() },
  });
  // The shell takes 'agentbox' as $0. Pass the command through "$@" to
  // preserve its argument boundaries.
  const script = [`export PATH=${GUEST_PATH}`, hostPathMounts(), workspaceSetup(),
    backgroundSetup(), 'exec "$@"'].join('\n');
  const command = ['/bin/sh', '-ec', script, 'agentbox', ...request.command];
  const options = { signal: abort.signal };
  // Attach a terminal for interactive login. Stream other commands directly.
  const interactive = request.login_environment !== null && process.stdin.isTTY &&
    process.stdout.isTTY;
  const result = interactive
    ? await vm.shell({ ...options, command, attach: true })
    : await vm.exec(command, {
      ...options,
      env: taskEnvironment(),
      stdin: process.stdin, stdout: 'inherit', stderr: 'inherit',
    });
  // Rust reads Node's process exit code. Guest output travels on the streams.
  process.exitCode = interrupted ?? result.exitCode;
} catch (error) {
  if (interrupted === undefined) console.error(`Gondolin execution failed: ${error.message}`);
  process.exitCode = interrupted ?? 1;
} finally {
  clearInterval(stopPoll);
  if (vm) {
    if (request.disk !== null) await flushDisk(vm);
    await vm.close();
  }
}

// Flush retained disk writes after the command exits or is interrupted. A
// failed flush is reported and fails the run, but keeps an interrupted run's
// signal status.
async function flushDisk(vm) {
  try {
    const synced = await vm.exec(['/bin/sync'], { signal: AbortSignal.timeout(SYNC_TIMEOUT_MS) });
    if (synced.exitCode === 0) return;
    console.error('Gondolin execution failed: could not flush the private disk');
  } catch (error) {
    console.error(`Gondolin execution failed: could not flush the private disk: ${error.message}`);
  }
  process.exitCode = interrupted ?? 1;
}

// Mount the task's shares under /data. Copy mode uses the source share only to
// seed the private workspace.
function shareMounts() {
  const readOnly = (path) => new ReadonlyProvider(new RealFSProvider(path));
  const mounts = {};
  if (request.output !== null) mounts['/out'] = new RealFSProvider(request.output);
  for (const [name, path] of request.references) mounts[`/refs/${name}`] = readOnly(path);
  if (request.source !== null) mounts['/source'] = readOnly(request.source);
  if (request.background) mounts['/control'] = readOnly(request.background.control);
  if (request.checkout === null) return mounts;
  // Let the guest edit the checkout and its Git refs while hiding host Git
  // configuration and hooks. Reject renames of .git itself.
  const hidden = createShadowPathPredicate(['/.git/config', '/.git/hooks']);
  mounts['/project'] = new ShadowProvider(new RealFSProvider(request.checkout), {
    shouldShadow: (entry) => hidden(entry) || [entry.oldPath, entry.newPath].includes('/.git'),
    writeMode: 'deny',
  });
  return mounts;
}

// Build QEMU settings from the request's limits and background options.
function sandboxOptions() {
  const sandbox = { vmm: 'qemu', accel: 'kvm', imagePath: request.image };
  // KVM accelerates the outer VM. Hide nested virtualization on x86 by default.
  if (process.arch === 'x64' && !request.background?.nested_kvm) {
    sandbox.cpu = 'host,vmx=off,svm=off';
  }
  if (request.background?.kernel_args.length) {
    // The append option replaces the SDK's default kernel arguments. Carry
    // over the console and initramfs settings when adding task arguments.
    const consoleDevice = process.arch === 'arm64' ? 'ttyAMA0' : 'ttyS0';
    sandbox.append = [`console=${consoleDevice}`, 'initramfs_async=1',
      ...request.background.kernel_args].join(' ');
  }
  if (request.memory_gib !== null) sandbox.memory = `${request.memory_gib}G`;
  if (request.cpus !== null) sandbox.cpus = request.cpus;
  if (request.disk !== null) {
    sandbox.rootDiskPath = request.disk;
    sandbox.rootDiskFormat = 'raw';
  }
  return sandbox;
}

// Show opted-in references at their host paths too, so prompts and host-built
// tools with recorded paths work unchanged. The bind mount stays read-only.
function hostPathMounts() {
  return request.references
    .filter(([name]) => request.host_path_references.includes(name))
    .map(([name, hostPath]) =>
      `mkdir -p ${quote(hostPath)} && mount --bind ${SHARES}/refs/${name} ${quote(hostPath)}`)
    .join('\n');
}

// Pick the starting directory. Login uses the private home. Tasks work in the
// live checkout or seed a private project once, staged so a failed copy can
// be retried.
function workspaceSetup() {
  if (request.login_environment !== null) {
    return `${request.login_environment}
      export HOME=${GUEST_HOME}
      mkdir -m 700 -p "$HOME"
      cd /tmp`;
  }
  if (request.checkout !== null) return `cd ${SHARES}/project`;
  return `workspace=${request.disk === null ? '/tmp' : '/var/lib/agentbox'}
    mkdir -p "$workspace"
    cd "$workspace"
    if [ ! -d project ]; then
      staging=$(mktemp -d .project.XXXXXX)
      trap 'rm -rf -- "$staging"' EXIT
      if [ -d ${SHARES}/source ]; then cp -RP ${SHARES}/source/. "$staging/"; fi
      mv -T "$staging" project
      trap - EXIT
    fi
    cd project`;
}

// Background tasks share the login home and get stable paths for the prompt,
// project, references, and output across both workspace modes.
function backgroundSetup() {
  if (!request.background) return '';
  return `export HOME=${GUEST_HOME}
    mkdir -m 700 -p "$HOME"
    mkdir -p /workspace
    ln -sfn ${SHARES}/out /workspace/out
    ln -sfn "$PWD" /workspace/project
    if [ -d ${SHARES}/refs ]; then ln -sfn ${SHARES}/refs /refs; fi
    ln -sfn ${CONTROL_PROMPT} /PROMPT.md
    cd /workspace/project`;
}

// Environment for task commands. Login gets none, so no task setting reaches
// the provider's sign-in.
function taskEnvironment() {
  if (request.output === null) return {};
  return {
    AGENTBOX_OUT: request.background ? '/workspace/out' : `${SHARES}/out`,
    AGENTBOX_MODEL: request.background?.model ?? '',
    AGENTBOX_EFFORT: request.background?.effort ?? '',
    IS_SANDBOX: '1',
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_AUTHOR_NAME: 'Agentbox',
    GIT_AUTHOR_EMAIL: 'agentbox@localhost',
    GIT_COMMITTER_NAME: 'Agentbox',
    GIT_COMMITTER_EMAIL: 'agentbox@localhost',
    // Trust the mounted checkout and let the guest commit without hooks or
    // signing keys. These settings apply to the Git process environment.
    GIT_CONFIG_COUNT: '3',
    GIT_CONFIG_KEY_0: 'safe.directory',
    GIT_CONFIG_VALUE_0: `${SHARES}/project`,
    GIT_CONFIG_KEY_1: 'core.hooksPath',
    GIT_CONFIG_VALUE_1: '/dev/null',
    GIT_CONFIG_KEY_2: 'commit.gpgSign',
    GIT_CONFIG_VALUE_2: 'false',
  };
}

// Quote a host path as one shell word.
function quote(value) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

// Seed the retained disk from the image on first use. The Rust launcher holds
// the disk lock while this process runs.
async function prepareDisk(disk, image) {
  const existing = lstatSync(disk, { throwIfNoEntry: false });
  if (existing) {
    if (!existing.isFile()) throw new Error('persistent disk is not a regular file');
    return;
  }
  const { rootfsPath } = await loadGuestAssets(image);
  // Publish a complete disk image with a rename on the same filesystem.
  const staging = await mkdtemp(join(dirname(disk), '.disk-'));
  try {
    const copy = join(staging, 'rootfs.ext4');
    // Prefer a copy-on-write clone and fall back to a regular copy.
    await copyFile(rootfsPath, copy, constants.COPYFILE_FICLONE);
    await rename(copy, disk);
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}
