//! `apps/server/src/speech/native.ts`: a model in a process of its own, which is
//! `ortres-js-helper.mjs speech` (apps/server/src/jsHelper/speech.ts). It takes and answers one
//! line of JSON at a time.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::auth_utils::base64_url_encode;
use crate::orchestrator_runtime::node_cursor::SdkWorker;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const STOPPED: &str = "Speech process stopped.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// Lists the GPUs, and ends.
    Discover,
    /// Holds a model. `on_cpu` keeps the drivers of the GPUs out of it.
    Model { on_cpu: bool },
}

/// A process, or what a test has in place of one.
pub struct Worker {
    pub input: Box<dyn AsyncWrite + Send + Unpin>,
    pub output: Box<dyn AsyncRead + Send + Unpin>,
    pub child: Option<Child>,
}

pub type StartWorker =
    Arc<dyn Fn(Task) -> BoxFuture<'static, Result<Worker, String>> + Send + Sync>;

impl Worker {
    pub fn spawn(launch: &SdkWorker, task: Task) -> std::io::Result<Self> {
        let mut command = Command::new(&launch.command);
        command.args(&launch.args).envs(&launch.env);
        match task {
            Task::Discover => command.arg("discover"),
            Task::Model { .. } => command.arg("model"),
        };
        if task == (Task::Model { on_cpu: true }) {
            // Registering a backend can start its driver, also when the model is not placed there.
            command.env("TRANSCRIBE_BACKENDS", "cpu");
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let pipe = || std::io::Error::other("a speech process has no pipes");
        Ok(Self {
            input: Box::new(child.stdin.take().ok_or_else(pipe)?),
            output: Box::new(child.stdout.take().ok_or_else(pipe)?),
            child: Some(child),
        })
    }
}

/// How a process ended whose output did.
async fn exit_of(child: Option<&mut Child>) -> String {
    let status = match child {
        Some(child) => child.wait().await.ok(),
        None => None,
    };
    let Some(status) = status else {
        return "unknown".to_owned();
    };
    let code = status.code().map(|code| code.to_string());
    code.unwrap_or_else(|| status.to_string())
}

/// The next line that `wanted` takes. The engine can print lines of its own.
async fn next_line<T>(
    output: &mut BufReader<impl AsyncRead + Unpin>,
    wanted: impl Fn(Value) -> Option<T>,
) -> Option<T> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if output.read_until(b'\n', &mut line).await.ok()? == 0 {
            return None;
        }
        let found = serde_json::from_slice(&line).ok().and_then(&wanted);
        if found.is_some() {
            return found;
        }
    }
}

/// `listNativeSpeechGpuDevices`: the `id` and `name` of each.
pub async fn list_gpu_devices(start: &StartWorker) -> Result<Vec<Value>, String> {
    // The input stays open until the end.
    let Worker {
        input: _input,
        output,
        mut child,
    } = start(Task::Discover).await?;
    let is_device = |device: &Value| device["id"].is_string() && device["name"].is_string();
    let listed = async {
        let mut output = BufReader::new(output);
        let devices = next_line(&mut output, |line| match line {
            Value::Array(devices) if devices.iter().all(is_device) => Some(devices),
            _ => None,
        });
        if let Some(devices) = devices.await {
            return Ok(devices);
        }
        let exit = exit_of(child.as_mut()).await;
        Err(format!("Speech device discovery exited ({exit})."))
    };
    let listed = timeout(DISCOVERY_TIMEOUT, listed).await;
    listed.unwrap_or_else(|_| Err("Speech device discovery timed out.".to_owned()))
}

type Reply = Result<Value, String>;

/// Answers one request after the other, until the process ends or `stop` does.
async fn host(
    worker: Worker,
    mut requests: mpsc::UnboundedReceiver<(Value, oneshot::Sender<Reply>)>,
    stop: oneshot::Receiver<()>,
) {
    let Worker {
        mut input,
        output,
        mut child,
    } = worker;
    let work = async {
        let mut output = BufReader::new(output);
        while let Some((request, reply)) = requests.recv().await {
            let line = format!("{request}\n");
            let sent = input.write_all(line.as_bytes()).await;
            let sent = sent.and(input.flush().await);
            let answer = match sent {
                Ok(()) => {
                    let is_reply =
                        |line: Value| (line["type"] == "t3-speech-reply").then_some(line);
                    next_line(&mut output, is_reply).await
                }
                Err(_) => None,
            };
            let Some(answer) = answer else {
                let exit = exit_of(child.as_mut()).await;
                let _ = reply.send(Err(format!("Speech process exited ({exit}).")));
                return;
            };
            let answer = if answer["ok"] == true {
                Ok(answer)
            } else {
                let error = answer["error"].as_str().unwrap_or("Native speech failed.");
                Err(error.to_owned())
            };
            let _ = reply.send(answer);
        }
    };
    tokio::select! {
        () = work => {}
        _ = stop => {}
    }
    // The process ends without the engine's own teardown, which crashes while it works.
    if let Some(child) = &mut child {
        let _ = child.kill().await;
    }
}

/// What a recording is written down with.
pub struct Recognition<'a> {
    /// `NativeSpeechOptions`.
    pub options: Value,
    pub filter_silence: bool,
    pub vad_path: Option<&'a str>,
}

impl Recognition<'_> {
    fn message(self, kind: &str) -> Value {
        let mut message = json!({
            "kind": kind,
            "options": self.options,
            "filterSilence": self.filter_silence,
        });
        if let Some(path) = self.vad_path {
            message["vadPath"] = json!(path);
        }
        message
    }
}

/// The samples as they came: 32 bits each, the lowest byte first.
fn encoded(pcm: &[u8]) -> Value {
    let mut text = base64_url_encode(pcm).replace('-', "+").replace('_', "/");
    text.extend(std::iter::repeat_n('=', (4 - text.len() % 4) % 4));
    Value::String(text)
}

/// A loaded model. Its process ends when it is dropped, also in the middle of a request.
pub struct NativeModel {
    pub backend: String,
    pub languages: Vec<String>,
    pub supports_streaming: bool,
    pub supports_long_form: bool,
    pub supports_translation: bool,
    pub supports_vocabulary: bool,
    requests: mpsc::UnboundedSender<(Value, oneshot::Sender<Reply>)>,
    stop: oneshot::Sender<()>,
    host: JoinHandle<()>,
}

impl NativeModel {
    /// `loadNativeSpeechModel`: "auto" tries the CPU when a GPU cannot be set up.
    pub async fn load(start: &StartWorker, path: &str, acceleration: &str) -> Result<Self, String> {
        match Self::load_once(start, path, acceleration).await {
            Err(_) if acceleration == "auto" => Self::load_once(start, path, "cpu").await,
            loaded => loaded,
        }
    }

    async fn load_once(
        start: &StartWorker,
        path: &str,
        acceleration: &str,
    ) -> Result<Self, String> {
        let on_cpu = acceleration == "cpu";
        let worker = start(Task::Model { on_cpu }).await?;
        let (requests, received) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let mut model = Self {
            backend: String::new(),
            languages: Vec::new(),
            supports_streaming: false,
            supports_long_form: false,
            supports_translation: false,
            supports_vocabulary: false,
            requests,
            stop,
            host: tokio::spawn(host(worker, received, stopped)),
        };
        let load = json!({ "kind": "load", "path": path, "acceleration": acceleration });
        let loaded = match model.send(load).await {
            Ok(loaded) => loaded,
            Err(error) => {
                model.dispose().await;
                return Err(error);
            }
        };
        let supports = |name: &str| loaded[name] == true;
        model.backend = loaded["backend"].as_str().unwrap_or("unknown").to_owned();
        let languages = loaded["languages"].as_array().into_iter().flatten();
        let languages = languages.filter_map(|language| language.as_str().map(str::to_owned));
        model.languages = languages.collect();
        model.supports_streaming = supports("supportsStreaming");
        model.supports_long_form = supports("supportsLongForm");
        model.supports_translation = supports("supportsTranslation");
        model.supports_vocabulary = supports("supportsVocabulary");
        Ok(model)
    }

    /// One whose caller left is still answered before the next is sent.
    async fn send(&self, message: Value) -> Reply {
        let (reply, answer) = oneshot::channel();
        let sent = self.requests.send((message, reply));
        sent.map_err(|_| STOPPED.to_owned())?;
        answer.await.unwrap_or_else(|_| Err(STOPPED.to_owned()))
    }

    pub async fn begin(&self, recognition: Recognition<'_>) -> Result<(), String> {
        self.send(recognition.message("begin")).await.map(drop)
    }

    /// The `revision` of the text so far, and the text or null when it is the same.
    pub async fn feed(&self, pcm: &[u8]) -> Result<(u64, Value), String> {
        let message = json!({ "kind": "feed", "pcm": encoded(pcm) });
        let mut reply = self.send(message).await?;
        let revision = reply["revision"].as_u64();
        let preview = reply.get_mut("preview").map(Value::take);
        let answer = revision.zip(preview);
        answer.ok_or_else(|| "Invalid speech stream response.".to_owned())
    }

    pub async fn finish(&self) -> Result<String, String> {
        let reply = self.send(json!({ "kind": "finish" })).await?;
        let text = reply["text"].as_str().map(str::to_owned);
        text.ok_or_else(|| "Invalid speech stream response.".to_owned())
    }

    /// Forgets the recording and keeps the model.
    pub async fn reset(&self) -> Result<(), String> {
        self.send(json!({ "kind": "reset" })).await.map(drop)
    }

    pub async fn transcribe(
        &self,
        pcm: &[u8],
        recognition: Recognition<'_>,
    ) -> Result<String, String> {
        let mut message = recognition.message("transcribe");
        message["pcm"] = encoded(pcm);
        let reply = self.send(message).await?;
        let text = reply["text"].as_str().map(str::to_owned);
        text.ok_or_else(|| "Invalid speech process response.".to_owned())
    }

    /// Returns once the process has ended.
    pub async fn dispose(self) {
        drop(self.stop);
        let _ = self.host.await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "native_tests.rs"]
pub(crate) mod tests;
