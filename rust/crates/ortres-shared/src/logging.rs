#![allow(dead_code)]
//! Rotating file sinks, ported from `packages/shared/src/logging.ts`.

use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::Mutex;

type SinkResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatingFileSinkOptions {
    pub file_path: String,
    pub max_bytes: i64,
    pub max_files: i64,
    pub throw_on_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RotatingFileSinkConfigurationError {
    pub option: String,
    pub received: f64,
    pub minimum: f64,
}

impl RotatingFileSinkConfigurationError {
    pub fn message(&self) -> String {
        format!(
            "{} must be >= {} (received {})",
            self.option, self.minimum, self.received
        )
    }
}

impl fmt::Display for RotatingFileSinkConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl Error for RotatingFileSinkConfigurationError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatingFileSinkError {
    pub operation: String,
    pub file_path: String,
    pub cause: String,
}

impl RotatingFileSinkError {
    pub fn message(&self) -> String {
        format!(
            "Failed to {} rotating log file {}",
            self.operation, self.file_path
        )
    }
}

impl fmt::Display for RotatingFileSinkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl Error for RotatingFileSinkError {}

fn sink_error(operation: &str, file_path: &str, cause: impl fmt::Display) -> RotatingFileSinkError {
    RotatingFileSinkError {
        operation: operation.to_owned(),
        file_path: file_path.to_owned(),
        cause: cause.to_string(),
    }
}

/// `isRotatingFileSinkError`.
pub fn is_rotating_file_sink_error(error: &(dyn Error + 'static)) -> bool {
    error.downcast_ref::<RotatingFileSinkError>().is_some()
}

/// `isFileNotFoundError`.
pub fn is_file_not_found_error(cause: &std::io::Error) -> bool {
    cause.kind() == std::io::ErrorKind::NotFound
}

fn dirname(file_path: &str) -> String {
    match Path::new(file_path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        _ => ".".to_owned(),
    }
}

fn basename(file_path: &str) -> String {
    match Path::new(file_path).file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => file_path.to_owned(),
    }
}

/// `Number.isInteger(suffix) && String(suffix) === suffixText`.
fn canonical_integer_suffix(text: &str) -> Option<i64> {
    if text == "0" {
        return Some(0);
    }
    let digits = match text.strip_prefix('-') {
        Some(rest) => rest,
        None => text,
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if digits.starts_with('0') {
        return None;
    }
    text.parse::<i64>().ok()
}

fn prune_backups_raw(directory: &str, file_path: &str, max_files: i64) -> Result<(), String> {
    let base = basename(file_path);
    let entries = fs::read_dir(directory).map_err(|error| error.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(suffix_text) = name.strip_prefix(&format!("{base}.")) else {
            continue;
        };
        if suffix_text.contains('/') || suffix_text.contains('\\') {
            continue;
        }
        let Some(suffix) = canonical_integer_suffix(suffix_text) else {
            continue;
        };
        if suffix <= max_files {
            continue;
        }
        let path = entry.path();
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.to_string());
        }
    }
    Ok(())
}

fn read_current_size_raw(file_path: &str) -> Result<i64, Box<RotatingFileSinkError>> {
    match fs::metadata(file_path) {
        Ok(metadata) => Ok(i64::try_from(metadata.len()).unwrap_or(i64::MAX)),
        Err(error) if is_file_not_found_error(&error) => Ok(0),
        Err(error) => Err(Box::new(sink_error("read", file_path, error))),
    }
}

fn rotate_raw(
    file_path: &str,
    max_files: i64,
    fail_remove_file: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let oldest = format!("{file_path}.{max_files}");
    if Path::new(&oldest).exists() {
        match fail_remove_file(Path::new(&oldest)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let mut index = max_files - 1;
    while index >= 1 {
        let source = format!("{file_path}.{index}");
        let target = format!("{file_path}.{}", index + 1);
        if Path::new(&source).exists() {
            fs::rename(&source, &target).map_err(|error| error.to_string())?;
        }
        index -= 1;
    }
    if Path::new(file_path).exists() {
        fs::rename(file_path, format!("{file_path}.1")).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn append_raw(file_path: &str, chunk: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
        .map_err(|error| error.to_string())?;
    file.write_all(chunk).map_err(|error| error.to_string())
}

#[derive(Debug)]
pub struct RotatingFileSink {
    file_path: String,
    max_bytes: i64,
    max_files: i64,
    throw_on_error: bool,
    current_size: i64,
}

impl RotatingFileSink {
    pub fn new(options: RotatingFileSinkOptions) -> SinkResult<Self> {
        if options.max_bytes < 1 {
            return Err(Box::new(RotatingFileSinkConfigurationError {
                option: "maxBytes".to_owned(),
                received: options.max_bytes as f64,
                minimum: 1.0,
            }));
        }
        if options.max_files < 1 {
            return Err(Box::new(RotatingFileSinkConfigurationError {
                option: "maxFiles".to_owned(),
                received: options.max_files as f64,
                minimum: 1.0,
            }));
        }
        let file_path = options.file_path;
        let throw_on_error = options.throw_on_error.unwrap_or(false);
        let mut sink = Self {
            file_path,
            max_bytes: options.max_bytes,
            max_files: options.max_files,
            throw_on_error,
            current_size: 0,
        };
        if let Err(error) = fs::create_dir_all(dirname(&sink.file_path)) {
            return Err(Box::new(sink_error("initialize", &sink.file_path, error)));
        }
        sink.prune_overflow_backups()?;
        sink.current_size = sink.read_current_size()?;
        Ok(sink)
    }

    pub fn write(&mut self, chunk: &[u8]) -> SinkResult<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let length = chunk.len() as i64;
        if self.current_size > 0 && self.current_size + length > self.max_bytes {
            self.rotate()?;
        }
        if let Err(error) = append_raw(&self.file_path, chunk) {
            if self.throw_on_error {
                return Err(Box::new(sink_error("write", &self.file_path, error)));
            }
            self.current_size = self.read_current_size()?;
            return Ok(());
        }
        self.current_size += length;
        Ok(())
    }

    fn rotate(&mut self) -> SinkResult<()> {
        let result = rotate_raw(&self.file_path, self.max_files, &|path| {
            fs::remove_file(path)
        });
        match result {
            Ok(()) => {
                self.current_size = 0;
                Ok(())
            }
            Err(cause) if self.throw_on_error => {
                Err(Box::new(sink_error("rotate", &self.file_path, cause)))
            }
            Err(_) => {
                self.current_size = self.read_current_size()?;
                Ok(())
            }
        }
    }

    fn prune_overflow_backups(&self) -> SinkResult<()> {
        match prune_backups_raw(&dirname(&self.file_path), &self.file_path, self.max_files) {
            Ok(()) => Ok(()),
            Err(cause) if self.throw_on_error => {
                Err(Box::new(sink_error("prune", &self.file_path, cause)))
            }
            Err(_) => Ok(()),
        }
    }

    fn read_current_size(&self) -> Result<i64, Box<RotatingFileSinkError>> {
        read_current_size_raw(&self.file_path)
    }
}

struct AsyncState {
    file_path: String,
    max_bytes: i64,
    max_files: i64,
    current_size: i64,
}

impl AsyncState {
    fn read_size(&self) -> i64 {
        read_current_size_raw(&self.file_path).unwrap_or(0)
    }

    fn write(&mut self, chunk: &[u8]) -> Result<(), RotatingFileSinkError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let length = chunk.len() as i64;
        if self.current_size > 0 && self.current_size + length > self.max_bytes {
            if let Err(cause) = rotate_raw(&self.file_path, self.max_files, &|path| {
                fs::remove_file(path)
            }) {
                let error = sink_error("rotate", &self.file_path, cause);
                self.current_size = self.read_size();
                return Err(error);
            }
            self.current_size = 0;
        }
        if take_write_failure(&self.file_path) {
            let error = sink_error("write", &self.file_path, "");
            self.current_size = self.read_size();
            return Err(error);
        }
        if let Err(cause) = append_raw(&self.file_path, chunk) {
            let error = sink_error("write", &self.file_path, cause);
            self.current_size = self.read_size();
            return Err(error);
        }
        self.current_size += length;
        Ok(())
    }
}

/// The `{ write }` returned by `makeAsyncRotatingFileSink`.
pub struct AsyncRotatingFileSink {
    state: Arc<Mutex<AsyncState>>,
}

impl AsyncRotatingFileSink {
    pub async fn write(&self, chunk: &[u8]) -> Result<(), RotatingFileSinkError> {
        let mut state = self.state.lock().await;
        state.write(chunk)
    }
}

/// `makeAsyncRotatingFileSink`.
pub async fn make_async_rotating_file_sink(
    options: RotatingFileSinkOptions,
) -> Result<AsyncRotatingFileSink, Box<dyn Error + Send + Sync>> {
    if options.max_bytes < 1 {
        return Err(Box::new(RotatingFileSinkConfigurationError {
            option: "maxBytes".to_owned(),
            received: options.max_bytes as f64,
            minimum: 1.0,
        }));
    }
    if options.max_files < 1 {
        return Err(Box::new(RotatingFileSinkConfigurationError {
            option: "maxFiles".to_owned(),
            received: options.max_files as f64,
            minimum: 1.0,
        }));
    }
    let file_path = options.file_path;
    let directory = dirname(&file_path);
    if let Err(error) = fs::create_dir_all(&directory) {
        return Err(Box::new(sink_error("initialize", &file_path, error)));
    }
    if let Err(cause) = prune_backups_raw(&directory, &file_path, options.max_files) {
        return Err(Box::new(sink_error("prune", &file_path, cause)));
    }
    let current_size = match fs::metadata(&file_path) {
        Ok(metadata) => i64::try_from(metadata.len()).unwrap_or(i64::MAX),
        Err(error) if is_file_not_found_error(&error) => 0,
        Err(error) => {
            return Err(Box::new(sink_error("read", &file_path, error)));
        }
    };
    Ok(AsyncRotatingFileSink {
        state: Arc::new(Mutex::new(AsyncState {
            file_path,
            max_bytes: options.max_bytes,
            max_files: options.max_files,
            current_size,
        })),
    })
}

#[cfg(test)]
mod write_failure_hook {
    use std::sync::Mutex;

    static FAIL_NEXT_WRITE: Mutex<Option<String>> = Mutex::new(None);

    pub fn fail_next_write(file_path: &str) {
        *FAIL_NEXT_WRITE
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(file_path.to_owned());
    }

    pub fn take_write_failure(file_path: &str) -> bool {
        let mut hook = FAIL_NEXT_WRITE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if hook.as_deref() == Some(file_path) {
            *hook = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
use write_failure_hook::take_write_failure;

#[cfg(not(test))]
fn take_write_failure(_file_path: &str) -> bool {
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory {
        path: PathBuf,
    }

    impl TempDirectory {
        fn new() -> Self {
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path =
                std::env::temp_dir().join(format!("ortres-logging-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir");
            Self { path }
        }

        fn file(&self, name: &str) -> String {
            self.path.join(name).to_string_lossy().into_owned()
        }

        fn entries(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.path)
                .expect("read dir")
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn read(path: &str) -> String {
        fs::read_to_string(path).expect("read file")
    }

    #[test]
    fn synchronous_startup_prunes_only_canonical_rotation_suffixes() {
        let directory = TempDirectory::new();
        let file_path = directory.file("debug.log");
        let retained = ["1", "3", "04", "4.0", "4e0", "0x4", "+4", "notes"];
        for suffix in retained.iter().chain(["4", "50"].iter()) {
            fs::write(format!("{file_path}.{suffix}"), suffix).expect("write backup");
        }
        let mut sink = RotatingFileSink::new(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 100,
            max_files: 3,
            throw_on_error: None,
        })
        .expect("sink");
        sink.write(b"current").expect("write");
        let mut expected: Vec<String> = std::iter::once("debug.log".to_owned())
            .chain(retained.iter().map(|suffix| format!("debug.log.{suffix}")))
            .collect();
        expected.sort();
        assert_eq!(directory.entries(), expected);
        assert_eq!(read(&file_path), "current");
        for suffix in retained {
            assert_eq!(read(&format!("{file_path}.{suffix}")), suffix);
        }
    }

    #[tokio::test]
    async fn asynchronous_startup_prunes_only_canonical_rotation_suffixes() {
        let directory = TempDirectory::new();
        let file_path = directory.file("debug.log");
        let retained = ["1", "3", "04", "4.0", "4e0", "0x4", "+4", "notes"];
        for suffix in retained.iter().chain(["4", "50"].iter()) {
            fs::write(format!("{file_path}.{suffix}"), suffix).expect("write backup");
        }
        let sink = make_async_rotating_file_sink(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 100,
            max_files: 3,
            throw_on_error: None,
        })
        .await
        .expect("sink");
        sink.write(b"current").await.expect("write");
        let mut expected: Vec<String> = std::iter::once("debug.log".to_owned())
            .chain(retained.iter().map(|suffix| format!("debug.log.{suffix}")))
            .collect();
        expected.sort();
        assert_eq!(directory.entries(), expected);
        assert_eq!(read(&file_path), "current");
        for suffix in retained {
            assert_eq!(read(&format!("{file_path}.{suffix}")), suffix);
        }
    }

    #[tokio::test]
    async fn serializes_concurrent_appends_across_rotation_and_resumes_an_existing_file() {
        let directory = TempDirectory::new();
        let file_path = directory.file("async.log");
        fs::write(format!("{file_path}.50"), "obsolete").expect("write obsolete");
        let lines: Vec<String> = (0..100).map(|index| format!("{index:03}\n")).collect();
        let sink = make_async_rotating_file_sink(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 32,
            max_files: 20,
            throw_on_error: None,
        })
        .await
        .expect("sink");
        let mut handles = Vec::new();
        for line in lines.clone() {
            let inner = Arc::clone(&sink.state);
            handles.push(tokio::spawn(async move {
                inner.lock().await.write(line.as_bytes()).expect("write");
            }));
        }
        for handle in handles {
            handle.await.expect("join");
        }
        let resumed = make_async_rotating_file_sink(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 32,
            max_files: 20,
            throw_on_error: None,
        })
        .await
        .expect("resumed sink");
        resumed.write(b"100\n").await.expect("write 100");
        assert!(!Path::new(&format!("{file_path}.50")).exists());
        let mut backups: Vec<String> = directory
            .entries()
            .into_iter()
            .filter(|name| name.starts_with("async.log."))
            .collect();
        backups.sort_by(|left, right| {
            let left: i64 = left.trim_start_matches("async.log.").parse().unwrap_or(0);
            let right: i64 = right.trim_start_matches("async.log.").parse().unwrap_or(0);
            right.cmp(&left)
        });
        let mut contents: Vec<String> = backups
            .iter()
            .map(|name| read(&directory.path.join(name).to_string_lossy()))
            .collect();
        contents.push(read(&file_path));
        assert!(contents.iter().all(|chunk| chunk.len() <= 32));
        let expected = format!("{}100\n", lines.join(""));
        assert_eq!(contents.join(""), expected);
    }

    #[tokio::test]
    async fn reports_a_failed_append_and_recovers_its_size_before_the_next_rotation() {
        let directory = TempDirectory::new();
        let file_path = directory.file("recovery.log");
        fs::write(&file_path, "old\n").expect("write old");
        let sink = make_async_rotating_file_sink(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 8,
            max_files: 2,
            throw_on_error: None,
        })
        .await
        .expect("sink");
        write_failure_hook::fail_next_write(&file_path);
        let failed = sink.write(b"new\n").await.expect_err("first write fails");
        assert_eq!(failed.operation, "write");
        sink.write(b"new\n").await.expect("second write");
        sink.write(b"end\n").await.expect("third write");
        assert_eq!(read(&format!("{file_path}.1")), "old\nnew\n");
        assert_eq!(read(&file_path), "end\n");
    }

    #[test]
    fn never_reports_a_rotation_failure_after_successfully_appending_a_chunk() {
        let directory = TempDirectory::new();
        let file_path = directory.file("log.ndjson");
        fs::create_dir(format!("{file_path}.1")).expect("directory backup");
        let mut sink = RotatingFileSink::new(RotatingFileSinkOptions {
            file_path: file_path.clone(),
            max_bytes: 1,
            max_files: 1,
            throw_on_error: Some(true),
        })
        .expect("sink");
        sink.write(b"oversized").expect("first write");
        assert_eq!(read(&file_path), "oversized");
        let thrown = sink.write(b"next").expect_err("rotation fails");
        assert!(is_rotating_file_sink_error(thrown.as_ref()));
        let error = thrown
            .downcast_ref::<RotatingFileSinkError>()
            .expect("rotating error");
        assert_eq!(error.operation, "rotate");
        assert_eq!(error.file_path, file_path);
        assert_eq!(read(&file_path), "oversized");
    }
}
