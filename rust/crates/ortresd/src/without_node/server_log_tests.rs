#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

fn log(level: LevelFilter, folder: &Path) -> (Lines, Log) {
    let lines = Lines::start(folder.join("logs").join(FILE_NAME), ROTATE_AT).unwrap();
    let log = Log {
        level,
        lines: lines.clone(),
    };
    (lines, log)
}

/// What `tell` logs, without the times.
fn written(level: LevelFilter, tell: impl FnOnce()) -> Vec<Value> {
    let home = tempfile::tempdir().unwrap();
    let (lines, log) = log(level, home.path());
    tracing::subscriber::with_default(log, tell);
    lines.flush(Duration::from_secs(30));
    let text = std::fs::read_to_string(home.path().join("logs").join(FILE_NAME)).unwrap();
    let lines = text.lines().map(|line| {
        let mut line: Value = serde_json::from_str(line).unwrap();
        let time = line.as_object_mut().unwrap().remove("time").unwrap();
        assert!(crate::iso::parse(time.as_str().unwrap()).is_some());
        line
    });
    lines.collect()
}

fn line(level: &'static str, fields: Vec<(&'static str, Captured)>) -> Line {
    Line {
        level,
        fields,
        ..Line::now()
    }
}

#[test]
fn writes_warnings_and_errors_with_their_fields() {
    let lines = written(LevelFilter::WARN, || {
        let error = std::io::Error::other("the disk is gone");
        tracing::warn!(thread_id = "t1", attempts = 3, %error, "Could not save");
        tracing::error!(level = "mine", kept = false, "It broke");
        tracing::info!("not at this level");
        tracing::warn!(target: "hyper", "a library");
    });
    let target = module_path!();
    assert_eq!(
        lines,
        [
            json!({
                "level": "WARN",
                "target": target,
                "message": "Could not save",
                "thread_id": "t1",
                "attempts": 3,
                "error": "the disk is gone",
            }),
            json!({
                "level": "ERROR",
                "target": target,
                "message": "It broke",
                "field.level": "mine",
                "kept": false,
            }),
        ]
    );
}

#[test]
fn writes_more_or_nothing_when_told_to() {
    let tell = || {
        tracing::error!("error");
        tracing::debug!("debug");
        tracing::trace!("trace");
    };
    assert_eq!(written(LevelFilter::DEBUG, tell).len(), 2);
    assert_eq!(written(LevelFilter::OFF, tell).len(), 0);
}

#[test]
fn a_remote_text_forges_no_line_and_no_secret_passes() {
    let forged = "x\r\n{\"time\":\"2026-01-01T00:00:00.000Z\",\"level\":\"ERROR\"}\n";
    let lines = written(LevelFilter::WARN, || {
        tracing::warn!(name = forged, "from a client");
        tracing::warn!("in the message: {forged}");
        tracing::warn!(prompt = "sesame", body = "sesame", "content");
        tracing::warn!(url = "https://host.example/pair#token=sesame", "a link");
        tracing::warn!("Bearer sesame");
    });
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|line| line["level"] == "WARN"));
    assert!(!format!("{lines:?}").contains("sesame"));
}

#[test]
fn only_counts_a_value_that_is_too_long() {
    let lines = written(LevelFilter::WARN, || {
        let long = "a ".repeat(MAX_CAPTURED);
        tracing::warn!(long, "large");
    });
    assert_eq!(lines[0]["long"], "[32768 bytes left out]");
}

#[test]
fn a_full_queue_drops_lines_and_does_not_wait() {
    let (lines, jobs) = Lines::queue(2);
    for _ in 0..5 {
        lines.send(line("WARN", Vec::new()));
    }
    assert_eq!(lines.dropped.load(Ordering::Relaxed), 3);
    lines.flush(Duration::from_millis(20));
    drop(jobs);
    lines.flush(Duration::from_secs(30));
}

#[test]
fn keeps_two_files_within_the_limit() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(FILE_NAME);
    let mut file = LogFile::open(path.clone(), 100).unwrap();
    for _ in 0..50 {
        file.write(&"x".repeat(29));
    }
    // Counts what an earlier process left.
    let mut file = LogFile::open(path.clone(), 100).unwrap();
    for _ in 0..3 {
        file.write(&"y".repeat(29));
    }
    let sizes: Vec<u64> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .collect();
    assert_eq!(sizes.len(), 2);
    assert!(sizes.iter().all(|size| *size <= 100), "{sizes:?}");
}

#[test]
fn a_file_that_cannot_be_moved_does_not_grow() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(FILE_NAME);
    // A folder in the place of the older file stops the move.
    std::fs::create_dir_all(home.path().join(format!("{FILE_NAME}.1/folder"))).unwrap();
    let mut file = LogFile::open(path.clone(), 100).unwrap();
    for _ in 0..50 {
        file.write(&"x".repeat(29));
    }
    assert!(std::fs::metadata(&path).unwrap().len() <= 100);
}

#[test]
fn starts_nothing_in_a_folder_that_cannot_be_written() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("logs"), "a file").unwrap();
    assert!(Lines::start(home.path().join("logs").join(FILE_NAME), ROTATE_AT).is_err());
    // It says so and returns.
    start(home.path(), LevelFilter::WARN);
}

#[cfg(unix)]
#[test]
fn only_its_owner_reads_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(FILE_NAME);
    LogFile::open(path.clone(), 100).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
