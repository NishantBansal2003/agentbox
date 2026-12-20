// Run an Agentbox command in a local VM through Gondolin 0.14.0.
import { constants, existsSync, lstatSync } from 'node:fs';
import { copyFile, mkdtemp, rename, rm } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

// Request and Background in src/commands/exec.rs define this JSON payload.
// Rust loads the bridge with --eval and passes the JSON argument after --.
const request = JSON.parse(process.argv[1]);
const { VM, RealFSProvider, ReadonlyProvider, ShadowProvider, createShadowPathPredicate,
  loadGuestAssets } = await import(pathToFileURL(request.sdk));

// Gondolin exposes mount keys under /data in the guest. Copy mode uses the
// source share only to seed the private workspace.
const readOnly = (path) => new ReadonlyProvider(new RealFSProvider(path));
const mounts = {};
if (request.output !== null) mounts['/out'] = new RealFSProvider(request.output);
for (const [name, path] of request.references) mounts[`/refs/${name}`] = readOnly(path);
if (request.source !== null) mounts['/source'] = readOnly(request.source);
if (request.background) mounts['/control'] = readOnly(request.background.control);
if (request.checkout !== null) {
  // Let the guest edit the checkout and its Git refs while hiding host Git
  // configuration and hooks. Reject renames of .git itself.
  const hidden = createShadowPathPredicate(['/.git/config', '/.git/hooks']);
  mounts['/project'] = new ShadowProvider(new RealFSProvider(request.checkout), {
    shouldShadow: (entry) => hidden(entry) ||
      [entry.oldPath, entry.newPath].includes('/.git'),
    writeMode: 'deny',
  });
}

const abort = new AbortController();
let interrupted;
for (const [signal, status] of [['SIGINT', 130], ['SIGTERM', 143]]) {
  process.once(signal, () => {
    interrupted = status;
    abort.abort();
  });
}

let vm;
// The detached worker receives agentbox stop through a host-side marker file.
const stopPoll = request.background ? setInterval(() => {
  if (existsSync(join(request.background.state, 'stop'))) {
    interrupted = 143;
    abort.abort();
  }
}, 100) : undefined;
try {
  const sandbox = { vmm: 'qemu', accel: 'kvm', imagePath: request.image };
  // KVM accelerates the outer VM. Hide nested virtualization on x86 by default.
  if (process.arch === 'x64' && !request.background?.nested_kvm) sandbox.cpu = 'host,vmx=off,svm=off';
  if (request.background?.kernel_args.length) {
    // The append option replaces the SDK's default kernel arguments. Carry
    // over the console and initramfs settings when adding task arguments.
    const consoleDevice = process.arch === 'arm64' ? 'ttyAMA0' : 'ttyS0';
    sandbox.append = [`console=${consoleDevice}`, 'initramfs_async=1', ...request.background.kernel_args].join(' ');
  }
  if (request.memory_gib !== null) sandbox.memory = `${request.memory_gib}G`;
  if (request.cpus !== null) sandbox.cpus = request.cpus;
  if (request.disk !== null) {
    await prepareDisk(request.disk, request.image);
    sandbox.rootDiskPath = request.disk;
    sandbox.rootDiskFormat = 'raw';
  }
  // Gondolin grows a smaller disk with qemu-img, then runs resize2fs in the
  // guest. It never shrinks a disk.
  const rootfs = request.disk_gib === null ? undefined : { size: `${request.disk_gib}G` };
  // Keep only /tmp in memory. Gondolin's defaults also put /root, /var/tmp,
  // /var/cache and /var/log there, which loses work on stop and uses RAM.
  const tmpfs = { '/tmp': {} };
  vm = await VM.create({ sandbox, rootfs, tmpfs, vfs: { mounts } });
  // Login uses the private home. Tasks work in the live checkout or seed a
  // private project once. Stage the seed so a failed copy can be retried.
  const prepare = request.login_environment !== null ? `
    ${request.login_environment}
    export HOME=/var/lib/agentbox/auth
    mkdir -m 700 -p "$HOME"
    cd /tmp
  ` : request.checkout !== null ? 'cd /data/project' : `
    workspace=${request.disk === null ? '/tmp' : '/var/lib/agentbox'}
    mkdir -p "$workspace"
    cd "$workspace"
    if [ ! -d project ]; then
      staging=$(mktemp -d .project.XXXXXX)
      trap 'rm -rf -- "$staging"' EXIT
      if [ -d /data/source ]; then cp -RP /data/source/. "$staging/"; fi
      mv -T "$staging" project
      trap - EXIT
    fi
    cd project
  `;
  // Background tasks share the login home and get stable paths for the prompt,
  // project, references, and output across both workspace modes.
  const backgroundSetup = request.background ? `
    export HOME=/var/lib/agentbox/auth
    mkdir -m 700 -p "$HOME"
    mkdir -p /workspace
    ln -sfn /data/out /workspace/out
    ln -sfn "$PWD" /workspace/project
    if [ -d /data/refs ]; then ln -sfn /data/refs /refs; fi
    ln -sfn /data/control/PROMPT.md /PROMPT.md
    cd /workspace/project
  ` : '';
  // Show opted-in references at their host paths too, so prompts and
  // host-built tools with recorded paths work unchanged. The bind mount keeps
  // the share read-only.
  const references = request.references
    .filter(([name]) => request.host_path_references.includes(name))
    .map(([name, hostPath]) =>
      `mkdir -p ${quote(hostPath)} && mount --bind /data/refs/${name} ${quote(hostPath)}`)
    .join('\n');
  // Every command gets the usual tool directories, since Gondolin's default
  // PATH omits /usr/local. The shell takes 'agentbox' as $0. Pass the command
  // through "$@" to preserve its argument boundaries.
  const path = 'export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin';
  const command = ['/bin/sh', '-ec', `${path}\n${references}\n${prepare}\n${backgroundSetup}\nexec "$@"`, 'agentbox', ...request.command];
  const options = { signal: abort.signal };
  // Attach a terminal for interactive login. Stream other commands directly.
  const result = request.login_environment !== null && process.stdin.isTTY && process.stdout.isTTY
    ? await vm.shell({ ...options, command, attach: true })
    : await vm.exec(command, {
      ...options,
      env: request.output === null ? {} : {
        AGENTBOX_OUT: request.background ? '/workspace/out' : '/data/out',
        AGENTBOX_MODEL: request.background?.model ?? '', AGENTBOX_EFFORT: request.background?.effort ?? '',
        IS_SANDBOX: '1', GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null',
        GIT_AUTHOR_NAME: 'Agentbox', GIT_AUTHOR_EMAIL: 'agentbox@localhost',
        GIT_COMMITTER_NAME: 'Agentbox', GIT_COMMITTER_EMAIL: 'agentbox@localhost',
        // Trust the mounted checkout and let the guest commit without hooks or
        // signing keys. These settings apply to the Git process environment.
        GIT_CONFIG_COUNT: '3', GIT_CONFIG_KEY_0: 'safe.directory', GIT_CONFIG_VALUE_0: '/data/project',
        GIT_CONFIG_KEY_1: 'core.hooksPath', GIT_CONFIG_VALUE_1: '/dev/null',
        GIT_CONFIG_KEY_2: 'commit.gpgSign', GIT_CONFIG_VALUE_2: 'false',
      },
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
    try {
      // Flush retained disk writes after the command exits or is interrupted.
      if (request.disk !== null) {
        const synced = await vm.exec(['/bin/sync'], { signal: AbortSignal.timeout(5000) });
        if (synced.exitCode !== 0) throw new Error('could not flush the private disk');
      }
    } finally {
      await vm.close();
    }
  }
}

// Quote a host path as one shell word.
function quote(value) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

// The Rust launcher holds the disk lock while this process runs.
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
