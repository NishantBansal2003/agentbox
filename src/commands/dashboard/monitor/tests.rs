//! Verify VM process identification and resource sampling.

use super::*;
use crate::scenario::{self, Action, Step};
use std::io::{Read, Write};

#[test]
fn sample_measures_the_process_that_runs_the_disk() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    disk.as_file().write_all(&[1; 8192]).unwrap();
    disk.as_file().sync_all().unwrap();
    let drive = format!("file={},format=raw", disk.path().display());
    let root = tempfile::tempdir().unwrap();
    scenario::install(root.path(), &["qemu"]);
    scenario::queue(root.path(), 0, &Step::new("qemu", Action::Sample, 0));
    let mut vm = std::process::Command::new("qemu")
        .env_clear()
        .env("PATH", root.path().join("bin"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .arg(&drive)
        .spawn()
        .unwrap();
    vm.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
    let mut monitor = VmMonitor::default();
    let first = monitor.sample(disk.path(), Some(1), 100);
    let second = monitor.sample(disk.path(), Some(1), 100);
    vm.kill().unwrap();
    vm.wait().unwrap();
    assert_eq!(scenario::call(root.path(), 0).argv, [drive]);
    assert_eq!(monitor.pid, Some(vm.id()));
    assert!(first.cpu.is_none());
    assert!(second.cpu.is_some());
    assert!(second.memory.is_some_and(|bytes| bytes > 0));
    assert!(second.disk.is_some_and(|bytes| bytes >= 8192));
}

#[test]
fn sample_forgets_a_process_that_exited_but_keeps_the_disk_history() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    let mut monitor = VmMonitor {
        pid: Some(u32::MAX),
        last_cpu: Some((5, Instant::now())),
        cpu: Some(0.5),
        disk_history: VecDeque::from([DiskSample { at: 100, bytes: 0 }]),
    };
    let usage = monitor.sample(disk.path(), Some(1), 100 + DISK_SAMPLE_SECONDS);
    assert_eq!(
        (monitor.pid, monitor.cpu, usage.cpu, usage.memory),
        (None, None, None, None)
    );
    assert!(usage.disk.is_some());
    assert_eq!(
        usage.disk_growth,
        Some(DiskGrowth {
            bytes: 0,
            seconds: DISK_SAMPLE_SECONDS
        })
    );
}

#[test]
fn record_disk_reports_growth_over_the_kept_span() {
    let mut monitor = VmMonitor::default();
    let start = 1000;
    let steps = [
        (start, 10, None),
        (start + DISK_SAMPLE_SECONDS - 1, 15, None),
        (
            start + DISK_SAMPLE_SECONDS,
            20,
            Some(DiskGrowth {
                bytes: 10,
                seconds: DISK_SAMPLE_SECONDS,
            }),
        ),
        (
            start + DISK_TREND_SECONDS,
            40,
            Some(DiskGrowth {
                bytes: 30,
                seconds: DISK_TREND_SECONDS,
            }),
        ),
        (
            start + DISK_TREND_SECONDS + 1,
            40,
            Some(DiskGrowth {
                bytes: 20,
                seconds: DISK_TREND_SECONDS + 1 - DISK_SAMPLE_SECONDS,
            }),
        ),
        (start + 3 * DISK_TREND_SECONDS, 50, None),
    ];
    for (now, bytes, expected) in steps {
        assert_eq!(monitor.record_disk(bytes, now), expected, "at {now}");
    }
    let times: Vec<_> = monitor
        .disk_history
        .iter()
        .map(|sample| sample.at)
        .collect();
    assert_eq!(times, [start + 3 * DISK_TREND_SECONDS]);
}

#[test]
fn cmdline_uses_disk_requires_the_whole_drive_path() {
    let disk = Path::new("/state/disk.ext4");
    for (cmdline, expected) in [
        (
            b"qemu\0-drive\0file=/state/disk.ext4,format=raw\0".as_slice(),
            true,
        ),
        (b"qemu\0file=/state/disk.ext4", true),
        (b"qemu\0file=/state/disk.ext4x,format=raw", false),
        (b"qemu\0-kernel\0/state/disk.ext4", false),
        (b"qemu\0xfile=/state/disk.ext4", false),
        (b"", false),
    ] {
        assert_eq!(cmdline_uses_disk(cmdline, disk), expected, "{cmdline:?}");
    }
}

#[test]
fn cpu_ticks_counts_fields_after_the_process_name() {
    let tail = "S 1 2 3 4 5 6 7 8 9 10 250 50 0 0";
    for (stat, expected) in [
        (format!("42 (qemu) {tail}"), Some(300)),
        (format!("42 (a) (b c) {tail}"), Some(300)),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 250".to_owned(), None),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 x 50".to_owned(), None),
        (
            format!("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 {} 1", u64::MAX),
            None,
        ),
        ("no name".to_owned(), None),
    ] {
        assert_eq!(cpu_ticks(&stat), expected, "{stat}");
    }
}

#[test]
fn resident_bytes_reads_vmrss() {
    for (status, expected) in [
        ("Name:\tqemu\nVmRSS:\t  2048 kB\n", Some(2_097_152)),
        (&format!("VmRSS: {} kB", u64::MAX / 1024 + 1), None),
        ("VmRSS:\t2048 MB\n", None),
        ("VmRSS:\tlots kB\n", None),
        ("Name:\tqemu\n", None),
    ] {
        assert_eq!(resident_bytes(status), expected, "{status:?}");
    }
}

#[test]
fn cpu_fraction_divides_by_wall_time_and_cores() {
    let second = Duration::from_secs(1);
    let overflow = u64::from(u32::MAX) + 1;
    for (ticks, elapsed, rate, cpus, expected) in [
        (400, second, 100, 4, Some(1.0)),
        (100, second * 2, 100, 4, Some(0.125)),
        (0, second, 100, 4, Some(0.0)),
        (100, Duration::ZERO, 100, 4, None),
        (100, second, 100, 0, None),
        (100, second, 0, 4, None),
        (100, second, overflow, 4, None),
        (overflow, second, 100, 4, None),
    ] {
        assert_eq!(
            cpu_fraction(ticks, elapsed, rate, cpus),
            expected,
            "{ticks} {elapsed:?} {rate} {cpus}"
        );
    }
}
