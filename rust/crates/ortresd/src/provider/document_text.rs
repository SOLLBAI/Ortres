#![allow(dead_code)]

//! Port of `apps/server/src/provider/DocumentText.ts`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ortres_shared::host_process;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::Semaphore;

pub static EXTENSIONS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "docx", "xlsx", "pptx", "odt", "ods", "odp", "rtf", "epub", "ipynb",
    ])
});

#[path = "document_text/code_pages.rs"]
mod code_pages;
#[path = "document_text/epub.rs"]
mod epub;
#[path = "document_text_notebook.rs"]
mod notebook;
#[path = "document_text/office.rs"]
mod office;
#[path = "document_text/output.rs"]
mod output;
#[path = "document_text/package.rs"]
mod package;
#[path = "document_text/rtf.rs"]
mod rtf;
#[path = "document_text/tree.rs"]
mod tree;
#[path = "document_text/xml.rs"]
mod xml;

use output::{Output, Stop};

const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024;
const EXTRACT_TIMEOUT_MS: u64 = 15_000;
const MAX_OUTPUT_BUFFER: usize = 4 * 1024 * 1024 + 1024;
const MAX_FAILED_ENTRIES: usize = 1024;
const FAILED_RETRY_MS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentTextError {
    pub operation: String,
    pub path: String,
    pub extension: String,
    pub cause: String,
}

impl DocumentTextError {
    pub fn message(&self) -> String {
        format!(
            "Failed to {} {} document text.",
            self.operation, self.extension
        )
    }
}

impl std::fmt::Display for DocumentTextError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for DocumentTextError {}

fn last_extension(path: &str) -> Option<String> {
    let last = path.split('.').next_back()?;
    if last.is_empty() {
        return None;
    }
    Some(last.to_lowercase())
}

pub async fn resolve_extracted_text_path(path: &str) -> Option<String> {
    let extension = last_extension(path)?;
    if !EXTENSIONS.contains(extension.as_str()) {
        return None;
    }
    let sidecar = format!("{path}.txt");
    if std::path::Path::new(&sidecar).exists() {
        Some(sidecar)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunInput {
    executable: String,
    args: Vec<String>,
    environment: BTreeMap<String, String>,
    timeout_ms: u64,
    max_buffer: usize,
}

#[derive(Debug, Clone)]
struct RunError {
    code: Option<i32>,
    message: String,
}

type RunFuture = Pin<Box<dyn Future<Output = Result<String, RunError>> + Send>>;
type Runner = Box<dyn Fn(RunInput) -> RunFuture + Send + Sync>;
type NowFn = Box<dyn Fn() -> u64 + Send + Sync>;

struct FailedState {
    until: HashMap<String, f64>,
    order: VecDeque<String>,
}

impl FailedState {
    fn new() -> Self {
        Self {
            until: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn record(&mut self, path: &str, until_ms: f64) {
        if !self.until.contains_key(path) {
            while self.until.len() >= MAX_FAILED_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.until.remove(&oldest);
            }
            self.order.push_back(path.to_owned());
        }
        self.until.insert(path.to_owned(), until_ms);
    }

    fn blocked_until(&self, path: &str) -> Option<f64> {
        self.until.get(path).copied()
    }
}

struct Inner {
    executable: String,
    is_executable: bool,
    entry: String,
    environment: BTreeMap<String, String>,
    runner: Runner,
    now_ms: NowFn,
    // A large DOCX worker peaks near 270 MiB RSS, so two slots bound parser memory near 540 MiB.
    lock: Arc<Semaphore>,
    failed: Mutex<FailedState>,
    // A cancelled extraction can still be publishing while its retry runs in the other slot.
    attempt: AtomicU64,
    extracting: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

#[derive(Clone)]
pub struct DocumentText {
    inner: Arc<Inner>,
}

async fn run_real(input: RunInput) -> Result<String, RunError> {
    let mut command = tokio::process::Command::new(&input.executable);
    command
        .args(&input.args)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in &input.environment {
        command.env(key, value);
    }
    let child = command.spawn().map_err(|error| RunError {
        code: None,
        message: error.to_string(),
    })?;
    let output = match tokio::time::timeout(
        Duration::from_millis(input.timeout_ms),
        child.wait_with_output(),
    )
    .await
    {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(RunError {
                code: None,
                message: error.to_string(),
            });
        }
        Err(_) => {
            return Err(RunError {
                code: None,
                message: String::new(),
            });
        }
    };
    if output.stdout.len() > input.max_buffer {
        return Err(RunError {
            code: None,
            message: String::new(),
        });
    }
    if !output.status.success() {
        return Err(RunError {
            code: output.status.code(),
            message: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn environment_map(environment: host_process::Environment) -> BTreeMap<String, String> {
    environment
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
}

fn document_text_error(path: &str, extension: &str, cause: String) -> DocumentTextError {
    DocumentTextError {
        operation: "extract".to_owned(),
        path: path.to_owned(),
        extension: extension.to_owned(),
        cause,
    }
}

impl DocumentText {
    async fn extract(&self, path: &str) -> Result<Option<String>, DocumentTextError> {
        let inner = Arc::clone(&self.inner);
        {
            let Ok(_permit) = inner.lock.acquire().await else {
                return Ok(None);
            };
            let extension = last_extension(path).unwrap_or_default();
            let sidecar = format!("{path}.txt");
            if std::path::Path::new(&sidecar).exists() {
                return Ok(Some(sidecar));
            }
            let now = (inner.now_ms)();
            if let Ok(failed) = inner.failed.lock()
                && let Some(until) = failed.blocked_until(path)
                && until > now as f64
            {
                return Ok(None);
            }
            let info = tokio::fs::metadata(path)
                .await
                .map_err(|cause| document_text_error(path, &extension, cause.to_string()))?;
            if info.len() > MAX_INPUT_BYTES {
                return Ok(None);
            }
            let mut args: Vec<String> = Vec::new();
            if !inner.is_executable {
                args.push(inner.entry.clone());
            }
            args.push("__document-text".to_owned());
            args.push(path.to_owned());
            args.push(format!(".{extension}"));
            let mut environment = inner.environment.clone();
            environment.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
            let node_options = environment.get("NODE_OPTIONS").cloned().unwrap_or_default();
            environment.insert(
                "NODE_OPTIONS".to_owned(),
                format!("{node_options} --max-old-space-size=192"),
            );
            let content = match (inner.runner)(RunInput {
                executable: inner.executable.clone(),
                args,
                environment,
                timeout_ms: EXTRACT_TIMEOUT_MS,
                max_buffer: MAX_OUTPUT_BUFFER,
            })
            .await
            {
                Ok(content) => content,
                Err(error) => {
                    if let Ok(mut failed) = inner.failed.lock() {
                        let until = if error.code == Some(2) {
                            f64::INFINITY
                        } else {
                            ((inner.now_ms)() + FAILED_RETRY_MS) as f64
                        };
                        failed.record(path, until);
                    }
                    eprintln!("Document text extraction failed.");
                    return Err(document_text_error(path, &extension, error.message));
                }
            };
            let attempt = inner.attempt.fetch_add(1, Ordering::SeqCst);
            let pending = format!("{sidecar}.{attempt}.part");
            let write_result = async {
                tokio::fs::write(&pending, content.as_bytes()).await?;
                tokio::fs::rename(&pending, &sidecar).await?;
                Ok::<(), std::io::Error>(())
            }
            .await;
            let _ = tokio::fs::remove_file(&pending).await;
            match write_result {
                Ok(()) => Ok(Some(sidecar)),
                Err(cause) => Err(document_text_error(path, &extension, cause.to_string())),
            }
        }
    }

    pub async fn ensure(&self, path: &str) -> Option<String> {
        let extension = last_extension(path)?;
        if !EXTENSIONS.contains(extension.as_str()) {
            return None;
        }
        let sidecar = format!("{path}.txt");
        if std::path::Path::new(&sidecar).exists() {
            return Some(sidecar);
        }
        let path_lock = {
            let Ok(mut extracting) = self.inner.extracting.lock() else {
                return None;
            };
            Arc::clone(
                extracting
                    .entry(path.to_owned())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let _guard = path_lock.lock().await;
        if std::path::Path::new(&sidecar).exists() {
            return Some(sidecar);
        }
        self.extract(path).await.ok().flatten()
    }
}

fn make_with(
    executable: String,
    is_executable: bool,
    entry: String,
    environment: BTreeMap<String, String>,
    runner: Runner,
    now_ms: NowFn,
) -> DocumentText {
    DocumentText {
        inner: Arc::new(Inner {
            executable,
            is_executable,
            entry,
            environment,
            runner,
            now_ms,
            lock: Arc::new(Semaphore::new(2)),
            failed: Mutex::new(FailedState::new()),
            attempt: AtomicU64::new(0),
            extracting: Mutex::new(HashMap::new()),
        }),
    }
}

pub fn make() -> DocumentText {
    let executable = host_process::executable_path();
    make_with(
        executable.clone(),
        host_process::is_executable(),
        executable,
        environment_map(host_process::environment()),
        Box::new(|input| Box::pin(run_real(input))),
        Box::new(system_now_ms),
    )
}

pub fn layer() -> DocumentText {
    make()
}

/// It only finds the text that Node extracted: ortresd has no worker, and must not run itself as
/// one.
pub fn stored_only() -> DocumentText {
    make_with(
        String::new(),
        true,
        String::new(),
        BTreeMap::new(),
        Box::new(|_| {
            Box::pin(async {
                Err(RunError {
                    code: Some(2),
                    message: "ortresd extracts no text.".to_owned(),
                })
            })
        }),
        Box::new(system_now_ms),
    )
}

/// What a rejected document ends the worker with: trying it again would give nothing else.
const REJECTED: i32 = 2;

/// For a server without Node: the extractors in Rust, on threads of this process. There is one for
/// the whole process, as its slots are what keeps slow files from taking every blocking thread.
pub fn without_node() -> DocumentText {
    static SHARED: LazyLock<DocumentText> = LazyLock::new(|| {
        let slots = Arc::new(Semaphore::new(2));
        let runner = on_threads(slots, |input, deadline| match &input.args[..] {
            [_, path, extension] if extension == ".ipynb" => extract_notebook(path),
            [_, path, extension] => extract_document(path, extension, deadline),
            _ => Err(rejected("Unsupported document")),
        });
        make_with(
            String::new(),
            true,
            String::new(),
            BTreeMap::new(),
            runner,
            Box::new(system_now_ms),
        )
    });
    SHARED.clone()
}

/// Each `read` holds one of the `slots` until its thread ends: a request that was cancelled leaves
/// the thread at work.
fn on_threads(
    slots: Arc<Semaphore>,
    read: impl Fn(RunInput, Instant) -> Result<String, RunError> + Send + Sync + 'static,
) -> Runner {
    let read = Arc::new(read);
    Box::new(move |input| {
        let (slots, read) = (Arc::clone(&slots), Arc::clone(&read));
        Box::pin(async move {
            let failed = |message: String| RunError {
                code: None,
                message,
            };
            let slot = slots.acquire_owned().await;
            let slot = slot.map_err(|error| failed(error.to_string()))?;
            let deadline = Instant::now() + Duration::from_millis(input.timeout_ms);
            let read = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                read(input, deadline)
            });
            read.await.map_err(|error| failed(error.to_string()))?
        })
    })
}

fn rejected(reason: &str) -> RunError {
    RunError {
        code: Some(REJECTED),
        message: reason.to_owned(),
    }
}

fn extract_document(path: &str, extension: &str, deadline: Instant) -> Result<String, RunError> {
    let mut document = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut document))
        .map_err(|error| RunError {
            code: None,
            message: error.to_string(),
        })?;
    let extension = extension.trim_start_matches('.');
    extract_text(&document, extension, deadline).map_err(|stop| match stop {
        Stop::Rejected(reason) => rejected(reason),
        Stop::TimedOut | Stop::Truncated => RunError {
            code: None,
            message: "The extraction took too long.".to_owned(),
        },
    })
}

/// `extractDocumentText` of `apps/server/src/provider/documentTextWorker.ts`
fn extract_text(document: &[u8], extension: &str, deadline: Instant) -> Result<String, Stop> {
    let mut out = Output::new(deadline);
    let ended = write_text(document, extension, &mut out);
    out.finish(ended)
}

fn write_text(document: &[u8], extension: &str, out: &mut Output) -> Result<(), Stop> {
    if document.len() as u64 > MAX_INPUT_BYTES {
        return Err(Stop::Truncated);
    }
    let write: fn(&mut package::Package, &mut Output) -> Result<(), Stop> = match extension {
        "rtf" => return rtf::text(document, out),
        "docx" => office::word,
        "xlsx" => office::workbook,
        "pptx" => office::presentation,
        "odt" => office::open_text,
        "ods" => office::open_spreadsheet,
        "odp" => office::open_presentation,
        "epub" => epub::chapters,
        _ => return Err(Stop::Rejected("Unsupported document")),
    };
    let files = package::Files::read(document, out.deadline())?;
    let entities = match extension {
        "epub" => Some(epub::entities()?),
        _ => None,
    };
    let mut package = package::Package {
        files: &files,
        extension,
        entities: entities.as_ref(),
        skipped: Vec::new(),
        noted: 0,
    };
    write(&mut package, out)?;
    package.skipped.iter().try_for_each(|part| out.push(part))
}

fn extract_notebook(path: &str) -> Result<String, RunError> {
    let bytes = std::fs::read(path).map_err(|error| RunError {
        code: None,
        message: error.to_string(),
    })?;
    notebook::extract(&String::from_utf8_lossy(&bytes)).map_err(|reason| RunError {
        code: Some(REJECTED),
        message: reason.to_owned(),
    })
}

/// A `DocumentText` whose worker returns the file as it is: under `cargo test` the real one would
/// run the test binary.
#[cfg(test)]
pub(crate) fn make_echoing() -> DocumentText {
    make_with(
        String::new(),
        true,
        String::new(),
        BTreeMap::new(),
        Box::new(|input| {
            Box::pin(async move {
                std::fs::read_to_string(&input.args[1]).map_err(|error| RunError {
                    code: Some(1),
                    message: error.to_string(),
                })
            })
        }),
        Box::new(system_now_ms),
    )
}

/// A `DocumentText` whose worker always fails, as it does for corrupt documents.
#[cfg(test)]
pub(crate) fn make_failing() -> DocumentText {
    make_with(
        String::new(),
        true,
        String::new(),
        BTreeMap::new(),
        Box::new(|_| {
            Box::pin(async {
                Err(RunError {
                    code: Some(1),
                    message: "invalid document".to_owned(),
                })
            })
        }),
        Box::new(system_now_ms),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn now_at(clock: Arc<Mutex<u64>>) -> NowFn {
        Box::new(move || *clock.lock().expect("clock"))
    }

    fn fake_runner(
        responses: Vec<Result<String, RunError>>,
        calls: Arc<Mutex<Vec<RunInput>>>,
        counter: Arc<AtomicUsize>,
    ) -> Runner {
        Box::new(move |input| {
            calls.lock().expect("calls").push(input);
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let response = responses
                .get(index)
                .cloned()
                .unwrap_or_else(|| responses.last().cloned().unwrap_or(Ok(String::new())));
            Box::pin(async move { response })
        })
    }

    #[test]
    fn document_text_error_message_uses_operation_and_extension() {
        let error = DocumentTextError {
            operation: "extract".to_owned(),
            path: "report.docx".to_owned(),
            extension: "docx".to_owned(),
            cause: "boom".to_owned(),
        };
        assert_eq!(error.message(), "Failed to extract docx document text.");
        assert_eq!(error.to_string(), "Failed to extract docx document text.");
    }

    #[tokio::test]
    async fn resolve_extracted_text_path_checks_extension_and_sidecar() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("Report.DOCX");
        let path_text = path.to_string_lossy().into_owned();
        assert_eq!(resolve_extracted_text_path(&path_text).await, None);
        std::fs::write(format!("{path_text}.txt"), "text").expect("sidecar");
        assert_eq!(
            resolve_extracted_text_path(&path_text).await,
            Some(format!("{path_text}.txt"))
        );

        let unsupported = directory.path().join("notes.md");
        let unsupported_text = unsupported.to_string_lossy().into_owned();
        std::fs::write(format!("{unsupported_text}.txt"), "text").expect("sidecar");
        assert_eq!(resolve_extracted_text_path(&unsupported_text).await, None);
        assert_eq!(resolve_extracted_text_path("noextension").await, None);
    }

    #[tokio::test]
    async fn ensure_skips_unsupported_extensions_and_existing_sidecars() {
        let directory = tempfile::tempdir().expect("tempdir");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(1_000u64));
        let document = make_with(
            "bin".to_owned(),
            true,
            "bin".to_owned(),
            BTreeMap::new(),
            fake_runner(vec![Ok("text".to_owned())], Arc::clone(&calls), counter),
            now_at(clock),
        );
        assert_eq!(document.ensure("notes.md").await, None);
        assert_eq!(document.ensure("noextension").await, None);

        let path = directory.path().join("cached.docx");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(format!("{path_text}.txt"), "cached text").expect("sidecar");
        assert_eq!(
            document.ensure(&path_text).await,
            Some(format!("{path_text}.txt"))
        );
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn ensure_extracts_writes_sidecar_cleans_part_and_builds_child_env() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("report.docx");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, "binary").expect("input");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(1_000u64));
        let mut base_env = BTreeMap::new();
        base_env.insert("NODE_OPTIONS".to_owned(), "--trace-warnings".to_owned());
        base_env.insert("KEEP_ME".to_owned(), "yes".to_owned());
        let document = make_with(
            "ortresd".to_owned(),
            true,
            "bin.mjs".to_owned(),
            base_env,
            fake_runner(
                vec![Ok("extracted text".to_owned())],
                Arc::clone(&calls),
                counter,
            ),
            now_at(clock),
        );
        let result = document.ensure(&path_text).await;
        assert_eq!(result, Some(format!("{path_text}.txt")));
        assert_eq!(
            std::fs::read_to_string(format!("{path_text}.txt")).expect("sidecar"),
            "extracted text"
        );
        let entries: Vec<String> = std::fs::read_dir(directory.path())
            .expect("readdir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".part"))
            .collect();
        assert!(entries.is_empty());
        let calls = calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        let input = &calls[0];
        assert_eq!(input.executable, "ortresd");
        assert_eq!(
            input.args,
            vec![
                "__document-text".to_owned(),
                path_text.clone(),
                ".docx".to_owned()
            ]
        );
        assert_eq!(
            input
                .environment
                .get("ELECTRON_RUN_AS_NODE")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            input.environment.get("NODE_OPTIONS").map(String::as_str),
            Some("--trace-warnings --max-old-space-size=192")
        );
        assert_eq!(
            input.environment.get("KEEP_ME").map(String::as_str),
            Some("yes")
        );
        assert_eq!(input.timeout_ms, 15_000);
        assert_eq!(input.max_buffer, 4 * 1024 * 1024 + 1024);
    }

    #[tokio::test]
    async fn non_executable_runs_entry_before_the_document_text_command() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("slides.pptx");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, "binary").expect("input");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(1_000u64));
        let document = make_with(
            "node".to_owned(),
            false,
            "bin.ts".to_owned(),
            BTreeMap::new(),
            fake_runner(vec![Ok("slides".to_owned())], Arc::clone(&calls), counter),
            now_at(clock),
        );
        assert_eq!(
            document.ensure(&path_text).await,
            Some(format!("{path_text}.txt"))
        );
        let calls = calls.lock().expect("calls");
        assert_eq!(calls[0].executable, "node");
        assert_eq!(
            calls[0].args,
            vec![
                "bin.ts".to_owned(),
                "__document-text".to_owned(),
                path_text.clone(),
                ".pptx".to_owned()
            ]
        );
        assert_eq!(
            calls[0].environment.get("NODE_OPTIONS").map(String::as_str),
            Some(" --max-old-space-size=192")
        );
    }

    #[tokio::test]
    async fn skips_files_larger_than_sixteen_mebibytes_without_spawning() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("huge.docx");
        let path_text = path.to_string_lossy().into_owned();
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(16 * 1024 * 1024 + 1).expect("sparse");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(1_000u64));
        let document = make_with(
            "ortresd".to_owned(),
            true,
            "bin.mjs".to_owned(),
            BTreeMap::new(),
            fake_runner(vec![Ok("unused".to_owned())], Arc::clone(&calls), counter),
            now_at(clock),
        );
        assert_eq!(document.ensure(&path_text).await, None);
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn retries_failed_extractions_after_one_second_and_logs_warning() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("report.docx");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, "binary").expect("input");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(10_000u64));
        let document = make_with(
            "ortresd".to_owned(),
            true,
            "bin.mjs".to_owned(),
            BTreeMap::new(),
            fake_runner(
                vec![
                    Err(RunError {
                        code: Some(1),
                        message: "failed".to_owned(),
                    }),
                    Ok("second try".to_owned()),
                ],
                Arc::clone(&calls),
                counter,
            ),
            now_at(Arc::clone(&clock)),
        );
        assert_eq!(document.ensure(&path_text).await, None);
        *clock.lock().expect("clock") = 10_999;
        assert_eq!(document.ensure(&path_text).await, None);
        assert_eq!(calls.lock().expect("calls").len(), 1);
        *clock.lock().expect("clock") = 11_001;
        assert_eq!(
            document.ensure(&path_text).await,
            Some(format!("{path_text}.txt"))
        );
        assert_eq!(calls.lock().expect("calls").len(), 2);
    }

    #[tokio::test]
    async fn exit_code_two_blocks_retries_forever() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("locked.xlsx");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, "binary").expect("input");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(Mutex::new(1_000u64));
        let document = make_with(
            "ortresd".to_owned(),
            true,
            "bin.mjs".to_owned(),
            BTreeMap::new(),
            fake_runner(
                vec![Err(RunError {
                    code: Some(2),
                    message: "permanent".to_owned(),
                })],
                Arc::clone(&calls),
                counter,
            ),
            now_at(Arc::clone(&clock)),
        );
        assert_eq!(document.ensure(&path_text).await, None);
        *clock.lock().expect("clock") = u64::MAX / 2;
        assert_eq!(document.ensure(&path_text).await, None);
        assert_eq!(calls.lock().expect("calls").len(), 1);
    }

    #[tokio::test]
    async fn without_node_a_document_has_the_text_that_rust_extracts() {
        let directory = tempfile::tempdir().expect("tempdir");
        let documents = without_node();
        let ensure = async |name: &str, content: &str| {
            let path = directory.path().join(name);
            std::fs::write(&path, content).expect("document");
            let sidecar = documents.ensure(&path.to_string_lossy()).await?;
            Some(std::fs::read_to_string(sidecar).expect("sidecar"))
        };
        let notebook = r#"{ "cells": [{ "source": "Vessel: Larkspur" }] }"#;
        assert_eq!(
            ensure("survey.IPYNB", notebook).await.as_deref(),
            Some("## Cell 1 (markdown)\nVessel: Larkspur")
        );
        assert_eq!(
            ensure("note.RTF", r"{\rtf1 Available}").await.as_deref(),
            Some("Available")
        );
        for extension in &*EXTENSIONS {
            let name = format!("broken.{extension}");
            assert_eq!(ensure(&name, "invalid document").await, None, "{name}");
        }
    }

    #[test]
    fn without_node_there_is_one_document_text_for_the_process() {
        assert!(Arc::ptr_eq(&without_node().inner, &without_node().inner));
    }

    #[tokio::test]
    async fn a_slot_stays_taken_until_the_thread_of_a_cancelled_extraction_ends() {
        let directory = tempfile::tempdir().expect("tempdir");
        let slots = Arc::new(Semaphore::new(2));
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let runner = on_threads(Arc::clone(&slots), move |_, _| {
            started.send(()).expect("test");
            // Ends when the test drops the sender.
            let _ = released.lock().expect("released").recv();
            Ok(String::new())
        });
        let documents = make_with(
            String::new(),
            true,
            String::new(),
            BTreeMap::new(),
            runner,
            Box::new(system_now_ms),
        );
        let requests = ["a.docx", "b.docx"].map(|name| {
            let path = directory.path().join(name);
            std::fs::write(&path, "binary").expect("input");
            let documents = documents.clone();
            tokio::spawn(async move { documents.ensure(&path.to_string_lossy()).await })
        });
        for request in &requests {
            starts.recv().await.expect("started");
            assert!(!request.is_finished());
        }
        for request in requests {
            request.abort();
            assert!(request.await.expect_err("cancelled").is_cancelled());
        }
        assert_eq!(slots.available_permits(), 0);
        drop(release);
        let freed = tokio::time::timeout(Duration::from_secs(60), slots.acquire_many(2));
        assert!(freed.await.is_ok());
    }

    #[test]
    fn every_extension_has_an_extractor() {
        let deadline = Instant::now() + Duration::from_secs(60);
        for extension in EXTENSIONS.iter().filter(|extension| **extension != "ipynb") {
            let reason = extract_text(b"invalid document", extension, deadline);
            let expected = match *extension {
                "rtf" => "Invalid RTF document",
                _ => "Invalid archive",
            };
            assert_eq!(reason, Err(Stop::Rejected(expected)), "{extension}");
        }
        let unknown = extract_text(b"", "md", deadline);
        assert_eq!(unknown, Err(Stop::Rejected("Unsupported document")));
    }

    #[test]
    fn a_document_that_grew_beyond_the_limit_is_cut() {
        let deadline = Instant::now() + Duration::from_secs(60);
        let grown = vec![b' '; 16 * 1024 * 1024 + 1];
        assert_eq!(
            extract_text(&grown, "rtf", deadline).as_deref(),
            Ok("\n\n[Extracted text truncated at document extraction limits.]")
        );
    }

    #[test]
    fn stops_when_the_time_is_over() {
        let deadline = Instant::now();
        let archive = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        assert_eq!(extract_text(archive, "docx", deadline), Err(Stop::TimedOut));
    }
}
