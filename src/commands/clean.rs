//! Sign out retained task disks before removing private state and finished signals.

use super::CommandError;
use crate::config::{CleanupSettings, ConfigError, WorkspaceMode};
use crate::runs::{self, RunState};
use crate::vm::{self, GondolinError, STATE_DIR};
use clap::Args;
use fs_err as fs;
use rustix::fd::OwnedFd;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Keep the confirmation short even with large result trees.
const MAX_OUTPUT_ENTRIES: usize = 20;
/// A successful rename records that all required logouts have completed.
const CLEANING: &str = ".agentbox-gondolin-cleaning";

/// Arguments for removing a task's private state.
#[derive(Debug, Args)]
pub struct CleanArgs {
    /// Directory containing the task.
    task_dir: PathBuf,
    /// Show the preview and skip the confirmation question.
    #[arg(short, long)]
    yes: bool,
}

/// Failures before or during cleanup.
#[derive(Debug, thiserror::Error)]
pub enum CleanError {
    /// Invalid or inaccessible state.
    #[error(transparent)]
    State(#[from] GondolinError),
    /// Filesystem or terminal operation failed.
    #[error("cannot clean task: {0}")]
    Io(#[from] io::Error),
    /// Entry could redirect cleanup or overwrite results.
    #[error("unsafe cleanup path: {0}")]
    Unsafe(String),
    /// Another command owns a lock.
    #[error("task is busy. Run agentbox stop {0} or wait for login or exec to finish.")]
    Busy(String),
    /// A new disk could contain a sign-in.
    #[error("task disks changed during cleanup. Retry clean.")]
    Changed,
    /// Cleanup needs a terminal or prior consent.
    #[error("confirmation requires a terminal. Use -y to skip the question.")]
    Terminal,
    /// Keep the original disk available for retry.
    #[error(
        "cannot sign out {disk}: {reason}.\nYou can retry agentbox clean.\nManual deletion: rm -rf {quoted}\nWarning: manual deletion may leave the token valid."
    )]
    Logout {
        disk: String,
        reason: String,
        quoted: String,
    },
}

#[derive(Default)]
struct Locks {
    held: BTreeMap<PathBuf, OwnedFd>,
}

type Disks = BTreeMap<PathBuf, (u64, u64)>;

#[derive(Default)]
struct Size {
    allocated: u64,
    bytes: u64,
    files: u64,
}

impl CleanArgs {
    /// Delete only signed-out state while retaining results.
    ///
    /// # Errors
    ///
    /// Stop on busy or unsafe paths, refusal, failed logout or deletion error.
    pub fn execute(&self) -> Result<ExitCode, CommandError> {
        self.clean().map_err(Into::into)
    }

    /// Hold the original locks through the last removal, even across rename.
    fn clean(&self) -> Result<ExitCode, CleanError> {
        let task = vm::resolve(&self.task_dir, "task", true)?;
        let state = task.join(STATE_DIR);
        let pending = task.join(CLEANING);
        let current = private(&state)?;
        let mut locks = Locks::default();
        let disks = if current {
            locks.scan(&state, false)?
        } else {
            Disks::new()
        };
        let previous = private(&pending)?;
        let old_disks = if previous {
            Some(locks.scan(&pending, false)?)
        } else {
            None
        };
        let registered = metadata(&registry_record(&task)?)?.is_some();
        if !current && !previous && !registered {
            println!("Nothing to clean.");
            return Ok(ExitCode::SUCCESS);
        }
        let out = task.join("out");
        directory(&out)?;
        let done = out.join("DONE");
        let progress = out.join("PROGRESS.md");
        let finished = (current || previous) && metadata(&done)?.is_some_and(|m| m.is_file());
        let settings = (!disks.is_empty()).then(|| CleanupSettings::load(&task));
        let allocated = preview_state(&pending, &state)?;
        if registered {
            eprintln!("  Task registry record");
        }
        if finished {
            if metadata(&progress)?.is_some_and(|m| m.is_dir()) {
                return Err(unsafe_path(&progress));
            }
            eprintln!("  out/DONE, out/PROGRESS.md");
        }
        preview(&out, finished)?;
        if let Some(settings) = &settings {
            match settings.as_ref().map(CleanupSettings::mode) {
                Ok(WorkspaceMode::Copy) => {
                    eprintln!("Warning: copy mode. Project edits not saved to out/ will be lost.");
                }
                Err(_) => eprintln!("Warning: unknown workspace mode. Project edits may be lost."),
                Ok(WorkspaceMode::Host) => {}
            }
        }
        if !self.yes && !confirm()? {
            eprintln!("Nothing deleted.");
            return Ok(ExitCode::FAILURE);
        }
        // Recovery may have no current lock paths while the prompt is open.
        if private(&state)? != current {
            return Err(CleanError::Changed);
        }
        if let Some(old) = old_disks {
            locks.recheck(&pending, &old)?;
        }
        let mut confirmed = BTreeSet::new();
        if current {
            locks.recheck(&state, &disks)?;
            if previous {
                fs::remove_dir_all(&pending)?;
            }
            if let Some(settings) = &settings {
                confirmed = sign_out(&state, &disks, settings)?;
            }
            locks.recheck(&state, &disks)?;
            renameat_with(CWD, &state, CWD, &pending, RenameFlags::NOREPLACE)
                .map_err(|e| GondolinError::File("rename", state, e.into()))?;
        }
        // The preview and VM shutdown may have taken a long time.
        directory(&out)?;
        unlink(&registry_record(&task)?)?;
        if finished {
            unlink(&progress)?;
            unlink(&done)?;
        }
        if current || previous {
            fs::remove_dir_all(&pending)?;
        }
        let providers = if confirmed.is_empty() {
            "none this run".to_owned()
        } else {
            confirmed.into_iter().collect::<Vec<_>>().join(", ")
        };
        println!(
            "Signed out: {providers}. Estimated space freed: {}. Kept {}/",
            size_text(allocated),
            display(&out)
        );
        Ok(ExitCode::SUCCESS)
    }
}

/// Sign out every disk before allowing the state rename. Never discard a
/// failed disk, even if earlier providers have already accepted revocation.
fn sign_out(
    state: &Path,
    disks: &Disks,
    settings: &Result<CleanupSettings, ConfigError>,
) -> Result<BTreeSet<String>, CleanError> {
    let mut confirmed = BTreeSet::new();
    for disk in disks.keys() {
        let result = match settings {
            Ok(config) => match &config.gondolin {
                Some(assets) => {
                    vm::sign_out(assets, &config.limits, disk).map_err(|e| e.to_string())
                }
                None => Err(ConfigError::MissingGondolin.to_string()),
            },
            Err(error) => Err(error.to_string()),
        };
        confirmed.extend(result.map_err(|reason| CleanError::Logout {
            disk: display(disk),
            reason: reason.trim_end().into(),
            quoted: quote(state),
        })?);
    }
    Ok(confirmed)
}

/// Inspect registry parents before targeting the task's exact record.
fn registry_record(task: &Path) -> Result<PathBuf, CleanError> {
    let registry = runs::registry()?;
    directory(registry.parent().expect("registry has a parent"))?;
    directory(&registry)?;
    Ok(runs::record_path(&registry, task))
}

/// Report each state directory separately, propagating inspection errors.
fn preview_state(pending: &Path, state: &Path) -> io::Result<u64> {
    eprintln!("This will sign out and permanently delete:");
    let mut allocated = 0;
    for (path, label) in [
        (pending, "Previously signed-out state"),
        (state, "VM disk, sign-in, log and saved run"),
    ] {
        if let Some(meta) = metadata(path)? {
            let size = measure(path, &meta)?.allocated;
            allocated += size;
            eprintln!("  {label}   {}  {}", size_text(size), display(path));
        }
    }
    Ok(allocated)
}

impl Locks {
    /// Recheck the set and identities before acting on the preview.
    fn recheck(&mut self, state: &Path, disks: &Disks) -> Result<(), CleanError> {
        if &self.scan(state, true)? != disks {
            return Err(CleanError::Changed);
        }
        Ok(())
    }

    /// Reject redirected entries and competing holders, including orphan locks.
    fn scan(&mut self, state: &Path, create: bool) -> Result<Disks, CleanError> {
        vm::validate_private_directory(state)?;
        let run = RunState::new(state);
        if directory(run.dir())? || create {
            if create {
                vm::ensure_private_directory(run.dir())?;
            }
            self.take(run.transition_lock(), state, create)?;
            self.take(run.worker_lock(), state, create)?;
        }
        let mut disks = Disks::new();
        for entry in fs::read_dir(state)? {
            let path = entry?.path();
            match path.extension().and_then(|s| s.to_str()) {
                Some("ext4") => {
                    let m = fs::symlink_metadata(&path)?;
                    if !m.is_file() {
                        return Err(unsafe_path(&path));
                    }
                    self.take(path.with_extension("lock"), state, create)?;
                    disks.insert(path, (m.dev(), m.ino()));
                }
                Some("lock") => self.take(path, state, create)?,
                _ => {}
            }
        }
        Ok(disks)
    }

    /// Avoid opening an already held lock twice. Reject replacements.
    fn take(&mut self, path: PathBuf, state: &Path, create: bool) -> Result<(), CleanError> {
        let meta = metadata(&path)?;
        if meta.as_ref().is_some_and(|m| !m.is_file()) {
            return Err(unsafe_path(&path));
        }
        if let Some(fd) = self.held.get(&path) {
            let held = rustix::fs::fstat(fd)
                .map_err(|e| GondolinError::File("inspect lock", path.clone(), e.into()))?;
            if !meta.is_some_and(|m| m.ino() == held.st_ino && m.dev() == held.st_dev) {
                return Err(CleanError::Changed);
            }
            return Ok(());
        }
        if !create && meta.is_none() {
            return Ok(());
        }
        let lock = if create {
            vm::lock_path(&path)
        } else {
            vm::lock_existing(&path)
        };
        match lock {
            Ok(fd) => {
                self.held.insert(path, fd);
            }
            Err(GondolinError::StateBusy(_)) => {
                return Err(CleanError::Busy(quote(state.parent().expect("task state"))));
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

/// Check state ownership and permissions without creating a directory.
fn private(path: &Path) -> Result<bool, CleanError> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    vm::validate_private_directory(path)?;
    Ok(true)
}

/// Reject symlinks and files in directory positions.
fn directory(path: &Path) -> Result<bool, CleanError> {
    match metadata(path)? {
        None => Ok(false),
        Some(m) if m.is_dir() => Ok(true),
        Some(_) => Err(unsafe_path(path)),
    }
}

fn unsafe_path(path: &Path) -> CleanError {
    CleanError::Unsafe(display(path))
}

/// Distinguish absence from inspection failures without dereferencing links.
fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

/// A prior interrupted cleanup may already have removed the entry.
fn unlink(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Require an explicit affirmative answer from a terminal.
fn confirm() -> Result<bool, CleanError> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Err(CleanError::Terminal);
    }
    eprint!("Delete? [y/N] ");
    io::stderr().flush()?;
    let mut reply = Vec::new();
    stdin.lock().read_until(b'\n', &mut reply)?;
    let reply = reply.strip_suffix(b"\n").unwrap_or(&reply);
    let reply = reply.strip_suffix(b"\r").unwrap_or(reply);
    Ok(reply.eq_ignore_ascii_case(b"y") || reply.eq_ignore_ascii_case(b"yes"))
}

/// Sum logical file sizes for results and allocated blocks for sparse disks.
/// Propagate inspection errors rather than showing a partial listing.
fn measure(path: &Path, m: &Metadata) -> io::Result<Size> {
    let mut size = Size {
        allocated: m.blocks() * 512,
        ..Size::default()
    };
    if !m.is_dir() {
        size.files = 1;
        size.bytes = m.len();
        return Ok(size);
    }
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        let child = measure(&path, &fs::symlink_metadata(&path)?)?;
        size.allocated += child.allocated;
        size.bytes += child.bytes;
        size.files += child.files;
    }
    Ok(size)
}

/// List retained entries in size order or fail before requesting consent.
fn preview(out: &Path, finished: bool) -> io::Result<()> {
    let mut entries = Vec::new();
    let mut total = 0;
    let missing = metadata(out)?.is_none();
    if !missing {
        for entry in fs::read_dir(out)? {
            let entry = entry?;
            let name = entry.file_name();
            if finished && (name == "DONE" || name == "PROGRESS.md") {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            let size = measure(&path, &meta)?;
            total += size.bytes;
            entries.push((
                std::cmp::Reverse(size.bytes),
                name,
                meta.is_dir(),
                size.files,
            ));
        }
    }
    entries.sort();
    eprintln!(
        "Kept:\n  run.toml, PROMPT.md\n  out/ ({})",
        size_text(total)
    );
    for (std::cmp::Reverse(bytes), name, dir, files) in entries.iter().take(MAX_OUTPUT_ENTRIES) {
        let name = display(Path::new(name));
        let size = size_text(*bytes);
        if *dir {
            eprintln!("    {name}/  {size}  {files} files");
        } else {
            eprintln!("    {name}  {size}");
        }
    }
    if entries.len() > MAX_OUTPUT_ENTRIES {
        eprintln!(
            "  {} more entries not shown",
            entries.len() - MAX_OUTPUT_ENTRIES
        );
    }
    eprintln!("Check that out/ holds everything you want to keep.");
    if missing {
        eprintln!("Warning: out/ is missing.");
    } else if entries.is_empty() {
        eprintln!("Warning: out/ is empty.");
    }
    if !finished {
        eprintln!(
            "Warning: unfinished task. Results may be incomplete or include working files. This task can no longer be resumed after cleanup."
        );
    }
    Ok(())
}

fn size_text(bytes: u64) -> String {
    for (unit, scale) in [
        ("TiB", 1_u64 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
    ] {
        if bytes >= scale {
            return format!("{}.{:01} {unit}", bytes / scale, bytes % scale * 10 / scale);
        }
    }
    format!("{bytes} B")
}

/// Keep terminal controls and invalid path bytes out of diagnostics.
fn display(path: &Path) -> String {
    let mut text = String::new();
    for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch.is_ascii_control() {
                text.push_str(&[ch as u8].escape_ascii().to_string());
            } else if ch.is_control() {
                text.extend(ch.escape_unicode());
            } else {
                text.push(ch);
            }
        }
        text.push_str(&chunk.invalid().escape_ascii().to_string());
    }
    text
}

/// Quote the canonical path for the operator, including non-printable bytes.
fn quote(path: &Path) -> String {
    if let Some(s) = path.to_str().filter(|s| !s.contains(char::is_control)) {
        return format!("'{}'", s.replace('\'', "'\"'\"'"));
    }
    format!("$'{}'", path.as_os_str().as_encoded_bytes().escape_ascii())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_text_binary_units() {
        for (n, expected) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1 << 20, "1.0 MiB"),
            (1 << 30, "1.0 GiB"),
            (1 << 40, "1.0 TiB"),
        ] {
            assert_eq!(size_text(n), expected, "{n}");
        }
    }

    #[test]
    fn metadata_rejects_unreadable_paths() {
        assert!(metadata(Path::new(&"a".repeat(256))).is_err());
    }

    #[test]
    fn display_escapes_only_invalid_bytes_and_controls() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"a'\\\"\xff\xc2\x85\n");
        assert_eq!(display(Path::new(name)), r#"a'\"\xff\u{85}\n"#);
    }

    #[test]
    fn quote_escapes_nonprintable_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/a\n\xff"));
        assert_eq!(quote(path), r"$'/a\n\xff'");
    }
}
