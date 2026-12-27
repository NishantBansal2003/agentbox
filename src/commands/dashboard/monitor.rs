//! Track CPU, resident memory and disk growth for the task VM.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// Longest span of disk image sizes kept to show the image's growth, in
/// seconds.
const DISK_TREND_SECONDS: u64 = 3600;
/// Shortest interval between kept disk image sizes, in seconds. Growth is
/// shown once the kept sizes span at least this long.
const DISK_SAMPLE_SECONDS: u64 = 60;

/// Finds a task's QEMU process and samples its resource use on the host.
#[derive(Default)]
pub struct VmMonitor {
    /// QEMU process found for the task's disk, kept while it runs.
    pid: Option<u32>,
    /// CPU time in clock ticks at the previous sample, and when it was taken.
    last_cpu: Option<(u64, Instant)>,
    /// CPU use between the last two samples, as a fraction of all vCPUs.
    cpu: Option<f64>,
    /// Disk image sizes in bytes and when they were measured, in Unix
    /// seconds, oldest first. They span at most [`DISK_TREND_SECONDS`].
    disk_history: VecDeque<DiskSample>,
}

struct DiskSample {
    at: u64,
    bytes: u64,
}

/// Change in allocated disk space over an observation interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskGrowth {
    /// Additional bytes allocated.
    pub bytes: u64,
    /// Time between observations.
    pub seconds: u64,
}

/// A task VM's resource use as seen from the host.
#[derive(Default)]
pub struct VmUse {
    /// CPU use as a fraction of the VM's vCPUs.
    pub cpu: Option<f64>,
    /// Resident memory of the QEMU process in bytes. It includes the guest's
    /// page cache, so it rises to the VM's limit and stays there.
    pub memory: Option<u64>,
    /// Bytes allocated to the disk image. Space the guest frees stays
    /// allocated, so this never shrinks.
    pub disk: Option<u64>,
    /// Bytes the disk image grew by, and the seconds it grew over.
    pub disk_growth: Option<DiskGrowth>,
}

impl VmMonitor {
    /// Sample the QEMU process that runs `disk` at `now`, in Unix seconds,
    /// finding it again when the VM has restarted. CPU use needs two
    /// samples, so the first has none. `cpus` is the VM's vCPU count, or one
    /// core when unknown.
    pub fn sample(&mut self, disk: &Path, cpus: Option<u16>, now: u64) -> VmUse {
        let disk_bytes = fs::metadata(disk)
            .ok()
            .map(|metadata| metadata.blocks().saturating_mul(512));
        let disk_growth = disk_bytes.and_then(|bytes| self.record_disk(bytes, now));
        self.pid = self
            .pid
            .filter(|pid| runs_disk(*pid, disk))
            .or_else(|| find_vm_process(disk));
        let Some(pid) = self.pid else {
            self.last_cpu = None;
            self.cpu = None;
            return VmUse {
                disk: disk_bytes,
                disk_growth,
                ..VmUse::default()
            };
        };
        let ticks = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| cpu_ticks(&stat));
        if let Some(ticks) = ticks {
            let sampled = Instant::now();
            if let Some((previous, at)) = self.last_cpu {
                self.cpu = cpu_fraction(
                    ticks.saturating_sub(previous),
                    sampled.duration_since(at),
                    rustix::param::clock_ticks_per_second(),
                    cpus.unwrap_or(1),
                );
            }
            self.last_cpu = Some((ticks, sampled));
        }
        VmUse {
            cpu: self.cpu,
            memory: fs::read_to_string(format!("/proc/{pid}/status"))
                .ok()
                .and_then(|status| resident_bytes(&status)),
            disk: disk_bytes,
            disk_growth,
        }
    }

    /// Keep the disk image's size `bytes` at `now` when the last kept size
    /// is at least [`DISK_SAMPLE_SECONDS`] old, and forget sizes older than
    /// [`DISK_TREND_SECONDS`]. Return how much the image grew since the
    /// oldest kept size and over how many seconds, once they span at least
    /// [`DISK_SAMPLE_SECONDS`].
    fn record_disk(&mut self, bytes: u64, now: u64) -> Option<DiskGrowth> {
        let due = self
            .disk_history
            .back()
            .is_none_or(|sample| now.saturating_sub(sample.at) >= DISK_SAMPLE_SECONDS);
        if due {
            self.disk_history.push_back(DiskSample { at: now, bytes });
        }
        while self
            .disk_history
            .front()
            .is_some_and(|sample| now.saturating_sub(sample.at) > DISK_TREND_SECONDS)
        {
            self.disk_history.pop_front();
        }
        let oldest = self.disk_history.front()?;
        let span = now.saturating_sub(oldest.at);
        (span >= DISK_SAMPLE_SECONDS).then(|| DiskGrowth {
            bytes: bytes.saturating_sub(oldest.bytes),
            seconds: span,
        })
    }
}

/// Find the QEMU process that runs `disk`. Gondolin passes each VM's disk
/// to QEMU as a `file=` drive option, and every task has its own disk.
fn find_vm_process(disk: &Path) -> Option<u32> {
    fs::read_dir("/proc")
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .find(|pid| runs_disk(*pid, disk))
}

/// Check whether process `pid` is a VM whose command line names `disk`.
fn runs_disk(pid: u32, disk: &Path) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| cmdline_uses_disk(&cmdline, disk))
}

/// Check whether a NUL-separated command line passes `disk` as a drive file.
fn cmdline_uses_disk(cmdline: &[u8], disk: &Path) -> bool {
    let file = format!("file={}", disk.display());
    cmdline.split(|byte| *byte == 0).any(|argument| {
        argument
            .strip_prefix(file.as_bytes())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b","))
    })
}

/// Read a process's user and system CPU time, in clock ticks, from its
/// `/proc/<pid>/stat` line. The name field can hold spaces and brackets, so
/// fields are counted from its closing bracket.
fn cpu_ticks(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    user.checked_add(system)
}

/// Read a process's resident memory in bytes from its `/proc/<pid>/status`.
fn resident_bytes(status: &str) -> Option<u64> {
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// Return CPU time used over `elapsed` as a fraction of `cpus` cores.
fn cpu_fraction(ticks: u64, elapsed: Duration, ticks_per_second: u64, cpus: u16) -> Option<f64> {
    let ticks = f64::from(u32::try_from(ticks).ok()?);
    let ticks_per_second = f64::from(u32::try_from(ticks_per_second).ok()?);
    let capacity = elapsed.as_secs_f64() * ticks_per_second * f64::from(cpus);
    (capacity > 0.0).then_some(ticks / capacity)
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod tests;
