// Run an Agentbox command in a local VM through Gondolin 0.14.0.
import { execFile } from 'node:child_process';
import { constants, existsSync, lstatSync } from 'node:fs';
import { copyFile, mkdtemp, readFile, rename, rm } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

// Exit codes the shell convention assigns to each handled signal.
const SIGNAL_EXIT_CODES = { SIGINT: 130, SIGTERM: 143 };
// How often a background worker checks for the stop marker.
const STOP_POLL_MS = 100;
// How long the guest may take to flush a retained disk before closing.
const SYNC_TIMEOUT_MS = 5000;
// Request and Background in src/vm.rs define this JSON payload.
// Rust loads the bridge with --eval and passes the JSON argument after --.
const request = JSON.parse(process.argv[1]);
const { control, command, env, sandbox, rootfs } = JSON.parse(await readFile('bridge.json', 'utf8'));
const { VM, RealFSProvider, ReadonlyProvider, ShadowProvider, createShadowPathPredicate,
  createHttpHooks, loadGuestAssets } = await import(pathToFileURL(request.sdk));

const abort = new AbortController();
let interrupted;
for (const [signal, status] of Object.entries(SIGNAL_EXIT_CODES)) {
  process.on(signal, () => {
    // A terminal interrupt may also be forwarded by the parent.
    if (interrupted) return;
    interrupted = status;
    abort.abort();
    if (request.logout && vm) closing = vm.close();
  });
}

let vm;
let closing;
let active;
// Bound the metadata collected during each CLI's retries.
const MAX_RESPONSES = 16;
// Only a small status enum is expected from the helper.
const MAX_OUTCOME_BYTES = 128;
// Allow time for cold boot and the control share to become ready.
const BOOT_TIMEOUT_MS = 30_000;
// One deadline per provider, including retries.
const LOGOUT_TIMEOUT_MS = 60_000;
const logout = request.logout;
// The detached worker receives agentbox stop through a host-side marker file.
const stopPoll = request.background ? setInterval(() => {
  if (!existsSync(request.background.stop_marker)) return;
  interrupted = SIGNAL_EXIT_CODES.SIGTERM;
  abort.abort();
}, STOP_POLL_MS) : undefined;
try {
  if (request.disk !== null) await prepareDisk(request.disk, request.image);
  if (logout) {
    sandbox.imagePath = { ...await loadGuestAssets(request.image), rootfsPath: logout.disk };
  }
  abort.signal.throwIfAborted();
  vm = await VM.create({
    startTimeoutMs: logout ? BOOT_TIMEOUT_MS : undefined,
    sandbox, rootfs: logout ? { mode: 'cow' } : rootfs,
    httpHooks: logout ? createHttpHooks({ onResponse, isRequestAllowed: () => !interrupted }).httpHooks : undefined,
    // Keep only /tmp in memory. Gondolin's defaults also put /root, /var/tmp,
    // /var/cache and /var/log there, which loses work on stop and uses RAM.
    tmpfs: { '/tmp': {} },
    vfs: { mounts: shareMounts() },
  });
  if (logout) {
    // Gondolin queues exec until boot and ignores a previously aborted signal.
    abort.signal.throwIfAborted();
    await vm.start();
    const reports = [];
    for (const target of logout.targets) {
      abort.signal.throwIfAborted();
      const report = await observeLogout(target);
      reports.push(report);
      // Avoid touching a second sign-in after failure. Rust verifies the reports.
      const { outcome, observations } = report;
      if (outcome === 'absent' && !observations.length) continue;
      if (outcome?.exit !== 0 || !observations.some(r => r.status >= 200 && r.status < 300)) break;
    }
    process.stdout.write(JSON.stringify(reports));
    process.exitCode = interrupted ?? 0;
  } else {
    await runCommand();
  }
} catch (error) {
  if (!interrupted) console.error(`Gondolin execution failed: ${error.message}`);
  process.exitCode = interrupted ?? 1;
} finally {
  // An open terminal or pipe would keep Node alive after the guest exits.
  process.stdin.destroy();
  clearInterval(stopPoll);
  if (vm) {
    if (request.disk !== null) await flushDisk(vm);
    await (closing ?? vm.close());
  }
}

async function runCommand() {
  const options = { signal: abort.signal, env };
  // Attach a terminal for interactive login. Stream other commands directly.
  const interactive = request.login && process.stdin.isTTY &&
    process.stdout.isTTY;
  const result = interactive
    ? await vm.shell({ ...options, command, attach: true })
    : await vm.exec(command, {
      ...options,
      stdin: process.stdin, stdout: 'inherit', stderr: 'inherit',
    });
  // A loader failure can look like a target status. Check the executable
  // separately only on failure, without replaying the user's command.
  if (!interrupted && [1, 126, 127].includes(result.exitCode)) await checkBinary(vm);
  // Rust reads Node's process exit code. Guest output travels on the streams.
  process.exitCode = interrupted ?? result.exitCode;
}

// Keep guest output separate from observations made by the host proxy.
function onResponse(response, req) {
  if (!active) return;
  const { target, observations } = active;
  const url = new URL(req.url);
  if (req.method === target.method && url.protocol === 'https:' &&
      url.host === target.host && url.pathname === target.path) {
    if (observations.length >= MAX_RESPONSES) throw new Error('too many logout responses');
    observations.push({ target, status: response.status });
  }
}

async function observeLogout(target) {
  const observations = [];
  const timeout = AbortSignal.timeout(LOGOUT_TIMEOUT_MS);
  const signal = AbortSignal.any([abort.signal, timeout]);
  const provider = target.provider;
  let outcome = 'failed';
  active = { target, observations };
  try {
    const result = await vm.exec([...command, provider], {
      env, signal, stdin: false, stderr: 'ignore',
    });
    if (result.ok && result.stdoutBuffer.length <= MAX_OUTCOME_BYTES) outcome = result.json();
  } catch {
    // A missing result is never evidence of a successful sign-out.
  } finally {
    active = undefined;
  }
  return { provider, observations, outcome: timeout.aborted ? 'timeout' : outcome };
}

async function checkBinary(vm) {
  try {
    const probe = await vm.exec([command[0], '--version'], { signal: abort.signal });
    if (probe.exitCode === 0) return;
  } catch {
    if (interrupted) return;
  }
  console.error(`Cannot run ${command[0]} in the guest. Check the executable mount, CPU architecture, ELF loader and glibc compatibility.`);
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
  mounts['/control'] = readOnly(control);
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
    // Gondolin images lack a journal. A retained disk must recover even
    // when a stop during boot or a crash prevents the guest from syncing.
    await promisify(execFile)('tune2fs', ['-O', 'has_journal', copy]);
    await rename(copy, disk);
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}
