//! Test run artifacts and the notes read from the output directory.

use super::*;
use std::os::unix::fs::symlink;

#[test]
fn artifact_opens_a_regular_file() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(DONE), "").unwrap();
    assert!(artifact(root.path(), DONE).unwrap().is_some());
}

#[test]
fn artifact_ignores_a_symlinked_file() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("target"), "").unwrap();
    symlink("target", root.path().join(DONE)).unwrap();
    assert!(artifact(root.path(), DONE).unwrap().is_none());
}

#[test]
fn artifact_ignores_a_fifo_without_blocking() {
    let root = tempfile::tempdir().unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        root.path().join(DONE),
        rustix::fs::FileType::Fifo,
        Mode::RUSR | Mode::WUSR,
        0,
    )
    .unwrap();
    assert!(artifact(root.path(), DONE).unwrap().is_none());
}

#[test]
fn artifact_rejects_a_symlinked_output_directory() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("real")).unwrap();
    fs::write(root.path().join("real").join(DONE), "").unwrap();
    symlink("real", root.path().join("out")).unwrap();
    assert!(artifact(&root.path().join("out"), DONE).is_err());
}

#[test]
fn read_progress_returns_the_whole_file_and_its_time() {
    let root = tempfile::tempdir().unwrap();
    // Larger than a smaller byte limit would read, well within this one.
    let lines: Vec<_> = (0..20_000).map(|index| format!("line {index}")).collect();
    let path = root.path().join("PROGRESS.md");
    fs::write(&path, lines.join("\n") + "\n\n").unwrap();
    std::fs::File::open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(123_456))
        .unwrap();
    let Progress { text, modified } = read_progress(root.path()).unwrap().unwrap();
    assert_eq!(text, lines.join("\n"));
    assert_eq!(modified, Some(123_456));
}

#[test]
fn read_progress_reads_whole_lines_within_the_byte_limit() {
    let limit = usize::try_from(PROGRESS_BYTES).unwrap();
    for (head, expected) in [
        (
            "x".repeat(limit - 5),
            format!("{}\nlast", "x".repeat(limit - 5)),
        ),
        ("x".repeat(limit - 4), "last".to_owned()),
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("PROGRESS.md"), format!("{head}\nlast")).unwrap();
        let Progress { text, .. } = read_progress(root.path()).unwrap().unwrap();
        assert_eq!(text, expected, "{} bytes before the last line", head.len());
    }
}

#[test]
fn read_progress_keeps_line_starting_at_byte_limit() {
    let limit = usize::try_from(PROGRESS_BYTES).unwrap();
    let root = tempfile::tempdir().unwrap();
    let line = "a".repeat(limit);
    for prefix in ["x\n", "\n", "x"] {
        fs::write(root.path().join("PROGRESS.md"), format!("{prefix}{line}")).unwrap();
        let progress = read_progress(root.path()).unwrap();
        let expected = prefix.ends_with('\n').then_some(&line);
        assert_eq!(
            progress.as_ref().map(|progress| progress.text.len()),
            expected.map(String::len),
            "{prefix:?}"
        );
        assert_eq!(
            progress.as_ref().map(|progress| &progress.text),
            expected,
            "{prefix:?}"
        );
    }
}

#[test]
fn read_progress_strips_control_characters() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("PROGRESS.md"),
        "unit\u{1b}[2J 01\tdone\r\n",
    )
    .unwrap();
    let Progress { text, .. } = read_progress(root.path()).unwrap().unwrap();
    assert_eq!(text, "unit[2J 01\tdone");
}

#[test]
fn read_progress_ignores_missing_blank_and_symlinked_files() {
    let root = tempfile::tempdir().unwrap();
    assert!(read_progress(root.path()).unwrap().is_none());
    fs::write(root.path().join("PROGRESS.md"), " \n\t\n").unwrap();
    assert!(read_progress(root.path()).unwrap().is_none());
    fs::remove_file(root.path().join("PROGRESS.md")).unwrap();
    fs::write(root.path().join("notes"), "secret").unwrap();
    symlink("notes", root.path().join("PROGRESS.md")).unwrap();
    assert!(read_progress(root.path()).unwrap().is_none());
}
