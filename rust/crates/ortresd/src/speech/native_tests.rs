//! `native.test.ts`: what the server's side of the process does. The side with the engine is
//! tested in apps/server/scripts/build-js-helper.test.ts.

use std::sync::Mutex;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::*;

/// What a scripted process does with a request.
pub(crate) enum Said {
    Line(Value),
    Nothing,
    Exit,
}

/// The processes that a test started, and what each was asked.
#[derive(Clone)]
pub(crate) struct Processes {
    pub started: Arc<Mutex<Vec<Task>>>,
    /// With the number of the process, from 0.
    pub asked: Arc<Mutex<Vec<(usize, Value)>>>,
    alive: watch::Sender<usize>,
}

impl Processes {
    pub fn of_kind(&self, kind: &str) -> Vec<Value> {
        let asked = self.asked.lock().unwrap();
        let asked = asked.iter().map(|(_, message)| message.clone());
        asked.filter(|message| message["kind"] == kind).collect()
    }

    pub fn alive(&self) -> usize {
        *self.alive.borrow()
    }

    pub async fn until_alive(&self, count: usize) {
        let mut alive = self.alive.subscribe();
        alive.wait_for(|alive| *alive == count).await.unwrap();
    }

    pub async fn until_asked(&self, kind: &str) {
        while self.of_kind(kind).is_empty() {
            tokio::task::yield_now().await;
        }
    }
}

/// Processes that answer as `script` says. The one that lists GPUs is asked `null`.
pub(crate) fn scripted(
    script: impl Fn(Task, usize, &Value) -> Said + Send + Sync + 'static,
) -> (StartWorker, Processes) {
    let processes = Processes {
        started: Arc::default(),
        asked: Arc::default(),
        alive: watch::channel(0).0,
    };
    let script = Arc::new(script);
    let of_test = processes.clone();
    let start: StartWorker = Arc::new(move |task| {
        let (input, requests) = tokio::io::duplex(1 << 20);
        let (mut replies, output) = tokio::io::duplex(1 << 20);
        let (script, processes) = (Arc::clone(&script), processes.clone());
        let number = {
            let mut started = processes.started.lock().unwrap();
            started.push(task);
            started.len() - 1
        };
        processes.alive.send_modify(|alive| *alive += 1);
        tokio::spawn(async move {
            let mut requests = BufReader::new(requests).lines();
            loop {
                let request = if task == Task::Discover {
                    Value::Null
                } else {
                    let Ok(Some(line)) = requests.next_line().await else {
                        break;
                    };
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let mut asked = processes.asked.lock().unwrap();
                    asked.push((number, request.clone()));
                    request
                };
                match script(task, number, &request) {
                    Said::Line(reply) => {
                        // The engine prints beside the protocol.
                        let line = format!("ggml: ready\n{{\"kind\":1}}\n{reply}\n");
                        if replies.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Said::Nothing => {}
                    Said::Exit => break,
                }
                if task == Task::Discover {
                    break;
                }
            }
            processes.alive.send_modify(|alive| *alive -= 1);
        });
        let worker = Worker {
            input: Box::new(input),
            output: Box::new(output),
            child: None,
        };
        std::future::ready(Ok(worker)).boxed()
    });
    (start, of_test)
}

pub(crate) fn reply(members: Value) -> Said {
    let mut reply = json!({ "type": "t3-speech-reply", "ok": true });
    for (name, value) in members.as_object().unwrap() {
        reply[name] = value.clone();
    }
    Said::Line(reply)
}

pub(crate) fn failure(error: &str) -> Said {
    Said::Line(json!({ "type": "t3-speech-reply", "ok": false, "error": error }))
}

pub(crate) fn loaded(backend: &str) -> Value {
    json!({
        "backend": backend,
        "languages": ["en", "fr"],
        "supportsStreaming": true,
        "supportsLongForm": false,
        "supportsTranslation": true,
        "supportsVocabulary": false,
    })
}

#[tokio::test]
async fn auto_loads_on_the_cpu_when_a_gpu_cannot_be_set_up() {
    let (start, processes) = scripted(|task, _, _| match task {
        Task::Model { on_cpu: true } => reply(loaded("CPU")),
        _ => failure("no device"),
    });
    let model = NativeModel::load(&start, "a.gguf", "auto").await.unwrap();
    assert_eq!(model.backend, "CPU");
    assert_eq!(model.languages, ["en", "fr"]);
    assert!(model.supports_streaming && !model.supports_long_form);
    let load = |acceleration: &str| json!({ "kind": "load", "path": "a.gguf", "acceleration": acceleration });
    assert_eq!(processes.of_kind("load"), [load("auto"), load("cpu")]);
    processes.until_alive(1).await;
    model.dispose().await;
    processes.until_alive(0).await;

    let chosen = NativeModel::load(&start, "a.gguf", "gpu:1").await;
    assert_eq!(chosen.err().as_deref(), Some("no device"));
}

#[tokio::test]
async fn sends_the_samples_as_they_came_and_reads_the_answers() {
    let (start, processes) = scripted(|_, _, message| match message["kind"].as_str().unwrap() {
        "load" => reply(loaded("CPU")),
        "feed" => reply(json!({ "revision": 2, "preview": null })),
        "finish" => reply(json!({})),
        "transcribe" => Said::Exit,
        _ => reply(json!({})),
    });
    let model = NativeModel::load(&start, "a.gguf", "cpu").await.unwrap();
    let recognition = || Recognition {
        options: json!({ "timestamps": "none" }),
        filter_silence: true,
        vad_path: Some("vad.gguf"),
    };
    model.begin(recognition()).await.unwrap();
    let begin = json!({
        "kind": "begin",
        "options": { "timestamps": "none" },
        "filterSilence": true,
        "vadPath": "vad.gguf",
    });
    assert_eq!(processes.of_kind("begin"), [begin]);
    // 0.5 is 00 00 00 3f.
    let fed = model.feed(&0.5_f32.to_le_bytes()).await;
    assert_eq!(fed, Ok((2, Value::Null)));
    assert_eq!(processes.of_kind("feed")[0]["pcm"], "AAAAPw==");
    let unreadable = Err("Invalid speech stream response.".to_owned());
    assert_eq!(model.finish().await, unreadable);
    let ended = Err("Speech process exited (unknown).".to_owned());
    assert_eq!(model.transcribe(&[], recognition()).await, ended);
    assert_eq!(model.finish().await, Err(STOPPED.to_owned()));
}

#[tokio::test(start_paused = true)]
async fn lists_the_gpus_in_a_process_that_ends() {
    let devices = json!([{ "id": "gpu:1", "name": "GPU" }]);
    let listed = devices.clone();
    let (start, processes) = scripted(move |_, _, _| Said::Line(listed.clone()));
    let found = list_gpu_devices(&start).await;
    assert_eq!(found.map(Value::Array), Ok(devices));
    processes.until_alive(0).await;

    let (start, _) = scripted(|_, _, _| Said::Exit);
    let ended = Err("Speech device discovery exited (unknown).".to_owned());
    assert_eq!(list_gpu_devices(&start).await, ended);
}

/// No process is left once the model is unloaded, also in the middle of a request.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn ends_the_process() {
    let script = r#"read line
        echo "{\"type\":\"t3-speech-reply\",\"ok\":true,\"backend\":\"$$\"}"
        while read line; do :; done
        sleep 60"#;
    let launch = SdkWorker {
        command: "sh".to_owned(),
        args: vec!["-c".to_owned(), script.to_owned()],
        env: std::collections::BTreeMap::new(),
    };
    let start: StartWorker = Arc::new(move |task| {
        let worker = Worker::spawn(&launch, task).map_err(|error| error.to_string());
        std::future::ready(worker).boxed()
    });
    let model = NativeModel::load(&start, "a.gguf", "cpu").await.unwrap();
    let process = std::path::PathBuf::from(format!("/proc/{}", model.backend));
    assert!(process.exists());
    let waits = timeout(Duration::from_millis(50), model.finish()).await;
    assert!(waits.is_err());
    model.dispose().await;
    assert!(!process.exists());
}
