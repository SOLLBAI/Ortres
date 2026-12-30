//! Port of `apps/server/src/htmlRender/headlessChrome.ts`: drives a headless Chrome that measures
//! and captures an untrusted page. The caller passes an installed browser and a running
//! `publicProxy`.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::{StreamExt as _, TryStreamExt as _};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use ortres_shared::theme_palettes::ThemeAppearance;

use self::devtools::{DevTools, clip_console_text};
use crate::auth_mtls_pki::base64_encode_bytes;
use crate::spawn_worker::thread_worker::{self, Running};
use crate::terminal_pty::Utf8Stream;
use ortres_forge::process::node_child_process_spawner::end_left_behind;

pub(crate) mod devtools;

const MAX_CAPTURE_HEIGHT: u64 = 4_000;
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);
const MEASURE_CONCURRENCY: usize = 3;
/// How long the browser has to quit when asked, and again when terminated.
const QUIT_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const STDERR_TAIL_UNITS: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlRenderBrowserError {
    pub reason: String,
    pub cause: Option<String>,
    /// The end of the browser's stderr, for `diagnose_launch_failure`.
    pub output: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
}

impl HtmlRenderBrowserError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            cause: None,
            output: None,
            exit_code: None,
            signal: None,
        }
    }

    pub fn message(&self) -> String {
        let exit = match (self.exit_code, &self.signal) {
            (Some(code), _) => format!(" (exit code {code})"),
            (None, Some(signal)) => format!(" (signal {signal})"),
            (None, None) => String::new(),
        };
        format!(
            "Headless Chrome could not render the page: {}{exit}.",
            self.reason
        )
    }
}

impl fmt::Display for HtmlRenderBrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for HtmlRenderBrowserError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsoleLevel {
    Log,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleMessage {
    pub level: ConsoleLevel,
    pub text: String,
}

/// What a running `publicProxy` gives the browser.
pub struct PublicProxy {
    pub port: u16,
    /// Host to address, filled while the page loads.
    pub fake_ip_hosts: Arc<Mutex<IndexMap<String, String>>>,
    /// Dropped only when the browser has ended and its profile is removed, also after the call
    /// itself was dropped: the proxy's server, and anything else one browser holds.
    pub server: Box<dyn Send>,
}

pub struct CaptureHtmlScreenshotInput {
    pub executable: PathBuf,
    pub no_sandbox: bool,
    pub html: String,
    pub width: u32,
    pub url_fragment: String,
    pub appearance: ThemeAppearance,
    pub proxy: PublicProxy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlScreenshot {
    pub png: String,
    pub content_height: u64,
    pub captured_height: u64,
    pub console_messages: Vec<ConsoleMessage>,
}

pub struct MeasureHtmlHeightsInput {
    pub executable: PathBuf,
    pub no_sandbox: bool,
    pub html: String,
    pub widths: Vec<u32>,
    pub url_fragment: String,
    pub proxy: PublicProxy,
}

pub async fn capture_html_screenshot(
    input: CaptureHtmlScreenshotInput,
) -> Result<HtmlScreenshot, HtmlRenderBrowserError> {
    let program = Program::installed(&input.executable);
    capture_with(program, input).await
}

/// Fresh load per width, since pages may lay out only at load. Returns `(width, height)` in the
/// order of `widths`. The caller sets the time limit: dropping this ends the browser.
pub async fn measure_html_heights(
    input: MeasureHtmlHeightsInput,
) -> Result<Vec<(u32, u64)>, HtmlRenderBrowserError> {
    let program = Program::installed(&input.executable);
    let (ready, closer) = launch_browser(
        html_browser(program, input.no_sandbox, input.proxy.port),
        input.proxy.server,
    );
    let result = async {
        let devtools = ready.devtools().await?;
        let context = devtools.create_browser_context().await?;
        let body = page_body(input.html).await?;
        measure(
            &devtools,
            &context,
            body,
            &input.widths,
            &input.url_fragment,
        )
        .await
    }
    .await;
    closer.close().await;
    result
}

async fn capture_with(
    program: Program,
    input: CaptureHtmlScreenshotInput,
) -> Result<HtmlScreenshot, HtmlRenderBrowserError> {
    let PublicProxy {
        port,
        fake_ip_hosts,
        server,
    } = input.proxy;
    let (ready, closer) = launch_browser(html_browser(program, input.no_sandbox, port), server);
    let result = timeout(CAPTURE_TIMEOUT, async {
        let devtools = ready.devtools().await?;
        let context = devtools.create_browser_context().await?;
        let page = devtools
            .open_page(&context, input.width, input.appearance)
            .await?;
        let body = page_body(input.html).await?;
        let content_height = page.load(body, &input.url_fragment).await?;
        let captured_height = content_height.clamp(1, MAX_CAPTURE_HEIGHT);
        let png = page.screenshot(captured_height).await?;
        let mut console_messages = page.console_messages();
        console_messages.extend(fake_ip_note(&fake_ip_hosts));
        Ok(HtmlScreenshot {
            png,
            content_height,
            captured_height,
            console_messages,
        })
    })
    .await;
    closer.close().await;
    result.unwrap_or_else(|_| {
        Err(HtmlRenderBrowserError::new(format!(
            "the page did not finish loading within {} seconds",
            CAPTURE_TIMEOUT.as_secs()
        )))
    })
}

async fn measure(
    devtools: &DevTools,
    browser_context_id: &str,
    body: Arc<str>,
    widths: &[u32],
    url_fragment: &str,
) -> Result<Vec<(u32, u64)>, HtmlRenderBrowserError> {
    let pages = widths.iter().copied().enumerate().map(|(at, width)| {
        let body = Arc::clone(&body);
        async move {
            let page = devtools
                .open_page(browser_context_id, width, ThemeAppearance::Dark)
                .await?;
            let height = page.load(body, url_fragment).await;
            page.close().await;
            Ok::<_, HtmlRenderBrowserError>((at, (width, height?)))
        }
    });
    let mut heights: Vec<_> = futures::stream::iter(pages)
        .buffer_unordered(MEASURE_CONCURRENCY)
        .try_collect()
        .await?;
    heights.sort_unstable_by_key(|(at, _)| *at);
    Ok(heights.into_iter().map(|(_, height)| height).collect())
}

/// Each capture opens one page per browser, so this note belongs to that page alone.
fn fake_ip_note(fake_ip_hosts: &Mutex<IndexMap<String, String>>) -> Vec<ConsoleMessage> {
    fake_ip_hosts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(host, address)| ConsoleMessage {
            level: ConsoleLevel::Warning,
            text: clip_console_text(&format!(
                "DNS returned blocked 198.18.0.0/15 addresses, which may come from Clash or Mihomo fake-IP DNS. Inline the resource, add its host to fake-ip-filter, or switch DNS to redir-host. Affected host: {host} ({address})"
            )),
        })
        .collect()
}

/// Pages reach 25 MiB, so they are encoded off the runtime's thread.
async fn page_body(html: String) -> Result<Arc<str>, HtmlRenderBrowserError> {
    tokio::task::spawn_blocking(move || Arc::from(base64_encode_bytes(html.as_bytes())))
        .await
        .map_err(|error| HtmlRenderBrowserError {
            cause: Some(error.to_string()),
            ..HtmlRenderBrowserError::new("the page could not be opened")
        })
}

struct Program {
    executable: String,
    /// Arguments before the browser's own, for a stand-in that an interpreter runs.
    leading_args: Vec<String>,
}

impl Program {
    fn installed(executable: &std::path::Path) -> Self {
        Self {
            executable: executable.to_string_lossy().into_owned(),
            leading_args: Vec::new(),
        }
    }
}

fn browser_args(no_sandbox: bool, proxy_port: u16, profile_directory: &str) -> Vec<String> {
    let proxy = format!("--proxy-server=socks5://127.0.0.1:{proxy_port}");
    let user_data = format!("--user-data-dir={profile_directory}");
    [
        Some("--headless=new"),
        Some("--remote-debugging-pipe"),
        Some("--no-first-run"),
        Some("--no-default-browser-check"),
        Some("--disable-gpu"),
        Some("--hide-scrollbars"),
        Some("--mute-audio"),
        Some("--block-new-web-contents"),
        Some(proxy.as_str()),
        // Loopback would otherwise skip the proxy.
        Some("--proxy-bypass-list=<-loopback>"),
        // WebRTC would otherwise send UDP, which no proxy carries.
        Some("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"),
        no_sandbox.then_some("--no-sandbox"),
        Some(user_data.as_str()),
        Some("about:blank"),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .collect()
}

/// The arguments of a browser with this profile directory.
type Arguments = Box<dyn FnOnce(&str) -> Vec<String> + Send>;

/// How to start one browser.
pub(crate) struct BrowserCommand {
    pub executable: String,
    pub args: Arguments,
    /// `None` inherits this process's.
    pub env: Option<HashMap<String, String>>,
    /// A profile to keep; without one the browser gets a directory that is removed after it.
    pub profile: Option<String>,
    /// How long the browser has to quit when asked, before it is terminated.
    pub quit_timeout: Duration,
}

fn html_browser(program: Program, no_sandbox: bool, proxy_port: u16) -> BrowserCommand {
    let Program {
        executable,
        leading_args,
    } = program;
    BrowserCommand {
        executable,
        args: Box::new(move |profile| {
            let mut args = leading_args;
            args.extend(browser_args(no_sandbox, proxy_port, profile));
            args
        }),
        env: None,
        profile: None,
        quit_timeout: QUIT_TIMEOUT,
    }
}

pub(crate) struct Ready(oneshot::Receiver<Result<DevTools, HtmlRenderBrowserError>>);

impl Ready {
    pub(crate) async fn devtools(self) -> Result<DevTools, HtmlRenderBrowserError> {
        self.0.await.unwrap_or_else(|_| {
            Err(HtmlRenderBrowserError::new(
                "the browser could not be started",
            ))
        })
    }
}

/// Dropping it ends the browser too, without waiting for that.
pub(crate) struct Closer {
    done: oneshot::Sender<()>,
    owner: JoinHandle<()>,
}

impl Closer {
    pub(crate) async fn close(self) {
        drop(self.done);
        let _ = self.owner.await;
    }
}

/// The browser lives in a task of its own, so that a caller dropped at any point, even while the
/// process starts, still gets it ended and its profile removed.
pub(crate) fn launch_browser(command: BrowserCommand, server: Box<dyn Send>) -> (Ready, Closer) {
    let (ready, on_ready) = oneshot::channel();
    let (done, on_done) = oneshot::channel();
    let owner = tokio::spawn(async move {
        own_browser(command, ready, on_done).await;
        drop(server);
    });
    (Ready(on_ready), Closer { done, owner })
}

struct Browser {
    child: Running,
    /// Names the group until [`Browser::end_group`] takes it.
    group: Option<u32>,
    exited: bool,
    /// Removed after the process has ended.
    directory: Option<tempfile::TempDir>,
    quit_timeout: Duration,
}

impl Drop for Browser {
    /// Reached without `end` only when the runtime itself is torn down.
    fn drop(&mut self) {
        if !self.exited {
            self.kill();
        }
    }
}

impl Browser {
    async fn exits_within(&mut self, limit: Duration) -> bool {
        if !self.exited {
            self.exited = timeout(limit, self.child.wait()).await.is_ok();
        }
        self.exited
    }

    fn terminate(&mut self) {
        // Windows has no signal to ask with, so there it is the kill that follows.
        #[cfg(unix)]
        self.signal_group(rustix::process::Signal::TERM);
        #[cfg(windows)]
        let _ = self.child.start_kill();
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        self.signal_group(rustix::process::Signal::KILL);
        let _ = self.child.start_kill();
    }

    /// The browser leads a group of its own, `detached` as in Node, which holds its helpers. It
    /// has an id only until it is reaped, so this never reaches a group that reuses the number.
    #[cfg(unix)]
    fn signal_group(&self, signal: rustix::process::Signal) {
        if let Some(group) = self
            .child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, signal);
        }
    }

    /// The helpers outlive a browser that quit or crashed. Called as soon as it is reaped, while
    /// its number still means this group.
    async fn end_group(&mut self) {
        if let Some(group) = self.group.take() {
            end_left_behind(Some(group), QUIT_TIMEOUT).await;
        }
    }

    async fn end(mut self, devtools: &DevTools) {
        // Signals can miss a confined browser (AppArmor in LXC), so ask it to quit first.
        if !self.exited && !devtools.disconnected() {
            devtools.post("Browser.close", json!({}), None);
            self.exits_within(self.quit_timeout).await;
        }
        if !self.exited {
            self.terminate();
            if !self.exits_within(QUIT_TIMEOUT).await {
                self.kill();
                self.exited = self.child.wait().await.is_ok();
            }
        }
        if self.exited {
            self.end_group().await;
        }
        remove_directory(self.directory.take()).await;
    }
}

async fn remove_directory(directory: Option<tempfile::TempDir>) {
    if let Some(directory) = directory {
        let _ = tokio::task::spawn_blocking(move || directory.close()).await;
    }
}

fn scratch_directory() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("t3-html-preview-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// The browser's process, pipes and profile, or why it could not be started.
struct Spawned {
    browser: Browser,
    stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pipes: Vec<thread_worker::ExtraPipe>,
}

// CDP pipe uses fd 3 in, fd 4 out and NUL-delimited JSON.
async fn spawn_browser(command: BrowserCommand) -> Result<Spawned, HtmlRenderBrowserError> {
    let failed = |reason: &str, cause: String| HtmlRenderBrowserError {
        cause: Some(cause),
        ..HtmlRenderBrowserError::new(reason)
    };
    let no_directory = "a temporary directory could not be created";
    let (directory, profile) = match command.profile {
        Some(profile) => (None, profile),
        None => {
            let directory = tokio::task::spawn_blocking(scratch_directory)
                .await
                .map_err(|error| failed(no_directory, error.to_string()))?
                .map_err(|error| failed(no_directory, error.to_string()))?;
            let profile = directory.path().join("profile");
            let profile = profile.to_string_lossy().into_owned();
            (Some(directory), profile)
        }
    };
    let args = (command.args)(&profile);
    let executable = command.executable;
    let env = command.env;
    let quit_timeout = command.quit_timeout;
    let started = tokio::task::spawn_blocking(move || {
        let mut options = Map::new();
        options.insert(
            "stdio".to_owned(),
            json!(["ignore", "ignore", "pipe", "pipe", "pipe"]),
        );
        options.insert("detached".to_owned(), Value::Bool(cfg!(unix)));
        if let Some(env) = env {
            options.insert("env".to_owned(), json!(env));
        }
        thread_worker::start(&executable, &args, &options)
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|started| started.map_err(|error| error.message));
    match started {
        Ok(started) => Ok(Spawned {
            browser: Browser {
                group: started.child.id(),
                child: started.child,
                exited: false,
                directory,
                quit_timeout,
            },
            stderr: started.stderr,
            pipes: started.extra,
        }),
        Err(cause) => {
            remove_directory(directory).await;
            Err(failed("the browser could not be started", cause))
        }
    }
}

async fn own_browser(
    command: BrowserCommand,
    ready: oneshot::Sender<Result<DevTools, HtmlRenderBrowserError>>,
    mut done: oneshot::Receiver<()>,
) {
    let Spawned {
        mut browser,
        stderr,
        pipes,
    } = match spawn_browser(command).await {
        Ok(spawned) => spawned,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut pipes = pipes.into_iter();
    let (Some(input), Some(output)) = (pipes.next(), pipes.next()) else {
        let _ = ready.send(Err(HtmlRenderBrowserError::new(
            "the browser could not be started",
        )));
        browser.kill();
        browser.exited = browser.child.wait().await.is_ok();
        browser.end_group().await;
        remove_directory(browser.directory.take()).await;
        return;
    };

    let tail = Arc::new(Mutex::new(String::new()));
    let (stderr_done, on_stderr_done) = watch::channel(false);
    let mut stderr_reader = JoinSet::new();
    if let Some(stderr) = stderr {
        stderr_reader.spawn(read_tail(stderr, Arc::clone(&tail), stderr_done));
    }
    let (exit, on_exit) = watch::channel(None);
    let ended = browser_exited(tail, on_stderr_done, on_exit);
    let (devtools, tasks) = devtools::connect(output.reader, input.writer, ended);
    // The other half of each pipe must stay open while the browser runs.
    let unused = (input.reader, output.writer);

    let _ = ready.send(Ok(devtools.clone()));
    tokio::select! {
        biased;
        status = browser.child.wait() => {
            browser.exited = true;
            exit.send_replace(Some(status.map_err(|error| error.to_string())));
            browser.end_group().await;
            let _ = (&mut done).await;
        }
        _ = &mut done => {}
    }
    browser.end(&devtools).await;
    // The reading task may not get to the end of the pipe before it is dropped.
    devtools.disconnect(HtmlRenderBrowserError::new(
        "the browser exited unexpectedly",
    ));
    // Ends the tasks: a grandchild of the browser can hold a pipe open after it.
    drop((tasks, stderr_reader, unused));
}

async fn read_tail(
    mut stderr: Box<dyn AsyncRead + Send + Unpin>,
    tail: Arc<Mutex<String>>,
    done: watch::Sender<bool>,
) {
    let mut decoder = Utf8Stream::default();
    let mut chunk = [0; 4096];
    while let Ok(length @ 1..) = stderr.read(&mut chunk).await {
        let text = decoder.decode(&chunk[..length]);
        let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
        tail.push_str(&text);
        let units: Vec<u16> = tail.encode_utf16().collect();
        if let Some(start @ 1..) = units.len().checked_sub(STDERR_TAIL_UNITS) {
            *tail = String::from_utf16_lossy(&units[start..]);
        }
    }
    done.send_replace(true);
}

/// Startup aborts close the pipe; let stderr drain to recover the reason.
async fn browser_exited(
    tail: Arc<Mutex<String>>,
    mut stderr_done: watch::Receiver<bool>,
    mut exit: watch::Receiver<Option<Result<ExitStatus, String>>>,
) -> HtmlRenderBrowserError {
    let limit = Duration::from_secs(1);
    let _ = timeout(limit, stderr_done.wait_for(|done| *done)).await;
    let status = timeout(limit, exit.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|status| status.clone());
    let mut error = HtmlRenderBrowserError::new("the browser exited unexpectedly");
    error.output = Some(tail.lock().unwrap_or_else(PoisonError::into_inner).clone());
    match status {
        Some(Ok(status)) => describe_exit(status, &mut error),
        Some(Err(cause)) => error.cause = Some(cause),
        None => {}
    }
    error
}

fn describe_exit(status: ExitStatus, error: &mut HtmlRenderBrowserError) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        error.exit_code = status.code().map(i64::from);
        // A signal without a name here has none in Node's message either.
        error.signal = status
            .signal()
            .map(ortres_forge::process::node_child_process_spawner::signal_name)
            .filter(|name| name.starts_with("SIG"));
    }
    // Windows exit codes are unsigned.
    #[cfg(windows)]
    {
        error.exit_code = status.code().map(|code| i64::from(code.cast_unsigned()));
    }
}

#[cfg(test)]
mod tests;
