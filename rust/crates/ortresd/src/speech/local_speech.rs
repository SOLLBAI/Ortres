//! `apps/server/src/speech/SpeechService.ts`: recordings that the server's own computer writes
//! down. One thing at a time uses the model, and nobody waits for it: who comes second is told
//! that it is busy.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::body::Bytes;
use futures::future::{BoxFuture, join};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, timeout};

use super::custom_words::{
    CustomWord, correct_speech_text, normalize_custom_words, speech_recognition_words,
};
use super::filler_words::remove_speech_filler_words;
use super::model::{SILERO_VAD, SpeechModel, effective_language, native_language, selected};
use super::model_store::{ModelStore, Progress};
use super::native::{NativeModel, Recognition, StartWorker, list_gpu_devices};
use super::request::{MAX_SPEECH_BYTES, TranscriptionOptions, decode_speech_pcm};
use crate::forge_without_node::UpdateSettings;
use crate::git_without_node::ReadSettings;

/// `SPEECH_STREAM_MAX_CHUNK_BYTES`.
pub const MAX_CHUNK_BYTES: usize = 64_000;
const PREPARE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const RESET_TIMEOUT: Duration = Duration::from_millis(2_500);
/// A model that was prepared stays for as long as a recording can take.
const PREPARED_FOR: Duration = Duration::from_secs(5 * 60);
const DISCOVERY_RETRY: Duration = Duration::from_secs(60);
const SILENCE_RETRY: Duration = Duration::from_secs(10 * 60);

/// `SpeechError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechError {
    InvalidAudio,
    Unsupported,
    Busy,
    ModelNotFound,
    /// What failed, and why.
    Operation(&'static str, String),
}

fn failed(operation: &'static str) -> impl Fn(String) -> SpeechError {
    move |cause| SpeechError::Operation(operation, cause)
}

/// Why this computer has no engine, or `None`.
pub type WhyUnsupported = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

pub struct Inputs {
    /// Asked for when a method needs the list, so that an idle server does not hold it.
    pub models: fn() -> &'static [SpeechModel],
    pub store: Arc<ModelStore>,
    pub settings: ReadSettings,
    pub update_settings: UpdateSettings,
    pub unsupported: WhyUnsupported,
    pub start: StartWorker,
}

/// How a model was loaded.
struct LoadedAs {
    model_id: String,
    acceleration: String,
    is_on_cpu: bool,
}

/// Its process ends when it is dropped.
struct Loaded {
    native: NativeModel,
    /// The state holds a weak one, and so knows whether this is still there.
    loaded_as: Arc<LoadedAs>,
}

type Outcome = Result<(), SpeechError>;

struct Download {
    model_id: String,
    progress: Arc<Progress>,
    abort: Option<AbortHandle>,
    /// Closes without an outcome when the download is cancelled.
    done: watch::Receiver<Option<Outcome>>,
}

struct State {
    loaded: Weak<LoadedAs>,
    is_transcribing: bool,
    download: Option<Download>,
    /// The model that "auto" runs on the CPU, as the GPU could not.
    auto_cpu_model: Option<String>,
    unload_timeout: String,
    unload: Option<AbortHandle>,
    silence_retry_at: Option<Instant>,
}

struct Inner {
    inputs: Inputs,
    slot: Arc<AsyncMutex<Option<Loaded>>>,
    state: Mutex<State>,
    gpu_devices: AsyncMutex<Option<(Instant, Option<Vec<Value>>)>>,
}

#[derive(Clone)]
pub struct LocalSpeech(Arc<Inner>);

/// The one use of the model. The countdown to unload it starts when this ends.
struct Occupied {
    slot: OwnedMutexGuard<Option<Loaded>>,
    // Dropped after the slot.
    release: Release,
}

struct Release {
    speech: LocalSpeech,
    keep: Duration,
}

impl Drop for Release {
    fn drop(&mut self) {
        self.speech.state().is_transcribing = false;
        self.speech.schedule_unload(self.keep);
    }
}

/// Ends a download for those who wait for it, also when it was aborted.
struct Finish {
    speech: LocalSpeech,
    outcome: Option<Outcome>,
    done: watch::Sender<Option<Outcome>>,
}

impl Drop for Finish {
    fn drop(&mut self) {
        self.speech.state().download = None;
        self.speech.schedule_unload(Duration::ZERO);
        if let Some(outcome) = self.outcome.take() {
            self.done.send_replace(Some(outcome));
        }
    }
}

/// `UNLOAD_MILLISECONDS`. `None` never unloads.
fn unload_delay(timeout: &str) -> Option<Duration> {
    let minutes = match timeout {
        "never" => return None,
        "immediately" => 0,
        "min_2" => 2,
        "min_5" => 5,
        "min_10" => 10,
        "hour_1" => 60,
        _ => 15,
    };
    Some(Duration::from_secs(minutes * 60))
}

fn text_setting<'a>(settings: &'a Value, name: &str, usual: &'a str) -> &'a str {
    settings[name].as_str().unwrap_or(usual)
}

fn acceleration_of(settings: &Value) -> &str {
    text_setting(settings, "speechAcceleration", "auto")
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What the user asked for, for one recording.
struct Plan {
    language: String,
    options: TranscriptionOptions,
    dictionary: Vec<CustomWord>,
    /// Only a model that can is asked to.
    translates: bool,
}

impl Plan {
    fn new(definition: &SpeechModel, options: TranscriptionOptions) -> Self {
        Self {
            language: effective_language(definition, &options.language),
            dictionary: normalize_custom_words(&options.custom_words),
            translates: false,
            options,
        }
    }

    /// The words that `model` can be told. It takes none for a translation.
    fn vocabulary(&self, model: &NativeModel) -> Vec<&str> {
        if model.supports_vocabulary && !self.translates {
            speech_recognition_words(&self.options.hints, &self.dictionary)
        } else {
            Vec::new()
        }
    }

    fn recognition<'a>(&self, model: &NativeModel, vad: Option<&'a str>) -> Recognition<'a> {
        let mut options = json!({ "timestamps": "none" });
        if let Some(language) = native_language(&model.languages, &self.language) {
            options["language"] = json!(language);
        }
        if self.translates {
            options["task"] = json!("translate");
            options["targetLanguage"] = json!("en");
        }
        let vocabulary = self.vocabulary(model);
        if !vocabulary.is_empty() {
            options["vocabulary"] = json!(vocabulary);
        }
        Recognition {
            options,
            filter_silence: self.options.silence_filtering,
            vad_path: vad,
        }
    }

    fn correct(&self, model: &NativeModel, text: &str) -> String {
        let terms: Vec<&str> = if self.vocabulary(model).is_empty() {
            self.dictionary
                .iter()
                .map(|word| word.term.as_str())
                .collect()
        } else {
            Vec::new()
        };
        correct_speech_text(text, &terms, &self.dictionary)
    }

    /// `finalizeTranscript`.
    fn finalize(&self, text: &str) -> String {
        if !self.options.remove_filler_words {
            return text.trim().to_owned();
        }
        let language = if self.translates {
            "en"
        } else {
            &self.language
        };
        let cue = self.options.correction_word.as_deref();
        remove_speech_filler_words(text, language, cue)
    }
}

impl LocalSpeech {
    pub fn new(inputs: Inputs) -> Self {
        let state = State {
            loaded: Weak::new(),
            is_transcribing: false,
            download: None,
            auto_cpu_model: None,
            unload_timeout: "min_15".to_owned(),
            unload: None,
            silence_retry_at: None,
        };
        Self(Arc::new(Inner {
            inputs,
            slot: Arc::default(),
            state: Mutex::new(state),
            gpu_devices: AsyncMutex::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `exclusive`.
    fn occupy(&self) -> Result<Occupied, SpeechError> {
        let state = self.state();
        if state.download.is_some() {
            return Err(SpeechError::Busy);
        }
        let slot = Arc::clone(&self.0.slot).try_lock_owned();
        drop(state);
        Ok(Occupied {
            slot: slot.map_err(|_| SpeechError::Busy)?,
            release: Release {
                speech: self.clone(),
                keep: Duration::ZERO,
            },
        })
    }

    fn schedule_unload(&self, keep: Duration) {
        let mut state = self.state();
        if let Some(before) = state.unload.take() {
            before.abort();
        }
        if state.loaded.strong_count() == 0 {
            return;
        }
        let Some(delay) = unload_delay(&state.unload_timeout) else {
            return;
        };
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let speech = self.clone();
        let unload = runtime.spawn(async move {
            sleep(delay.max(keep)).await;
            // What uses the model now schedules again when it ends. A download does not use it.
            let Ok(mut occupied) = speech.occupy() else {
                speech.schedule_unload(Duration::from_secs(1));
                return;
            };
            if let Some(loaded) = occupied.slot.take() {
                loaded.native.dispose().await;
            }
        });
        state.unload = Some(unload.abort_handle());
    }

    async fn settings(&self, operation: &'static str) -> Result<Arc<Value>, SpeechError> {
        let settings = (self.0.inputs.settings)().await;
        let settings = settings
            .ok_or_else(|| failed(operation)("the settings could not be read".to_owned()))?;
        let timeout = text_setting(&settings, "speechModelUnloadTimeout", "min_15");
        let mut state = self.state();
        if state.auto_cpu_model.as_deref() != settings["speechModelId"].as_str()
            || acceleration_of(&settings) != "auto"
        {
            state.auto_cpu_model = None;
        }
        let is_new = state.unload_timeout != timeout;
        if is_new {
            timeout.clone_into(&mut state.unload_timeout);
        }
        drop(state);
        if is_new {
            self.schedule_unload(Duration::ZERO);
        }
        Ok(settings)
    }

    async fn write(&self, operation: &'static str, patch: Value) -> Result<(), SpeechError> {
        let written = (self.0.inputs.update_settings)(patch).await;
        written.map_err(failed(operation))
    }

    fn selected(&self, settings: &Value) -> Result<&'static SpeechModel, SpeechError> {
        let id = text_setting(settings, "speechModelId", "");
        selected((self.0.inputs.models)(), id).ok_or(SpeechError::ModelNotFound)
    }

    fn model(&self, id: &str) -> Result<&'static SpeechModel, SpeechError> {
        let mut models = (self.0.inputs.models)().iter();
        let model = models.find(|model| model.file.id == id);
        model.ok_or(SpeechError::ModelNotFound)
    }

    async fn require_supported(&self) -> Result<(), SpeechError> {
        match (self.0.inputs.unsupported)().await {
            Some(_) => Err(SpeechError::Unsupported),
            None => Ok(()),
        }
    }

    /// Found once. A failure is asked again after a minute.
    async fn gpu_devices(&self) -> Vec<Value> {
        let mut known = self.0.gpu_devices.lock().await;
        let is_known = known
            .as_ref()
            .is_some_and(|(asked, devices)| devices.is_some() || asked.elapsed() < DISCOVERY_RETRY);
        if !is_known {
            let devices = list_gpu_devices(&self.0.inputs.start).await;
            let devices = devices.inspect_err(|error| {
                tracing::debug!(error, "could not discover the GPUs for speech");
            });
            *known = Some((Instant::now(), devices.ok()));
        }
        let devices = known.as_ref().and_then(|(_, devices)| devices.clone());
        devices.unwrap_or_default()
    }

    async fn installed(&self, model: &SpeechModel) -> Result<PathBuf, SpeechError> {
        let installed = self.0.inputs.store.installed_path(&model.file).await;
        installed.ok_or(SpeechError::ModelNotFound)
    }

    /// The model in `slot` if it is the right one, else a new process with it. The caller puts it
    /// back once it has done its work, and so a model that fails or is left alone ends.
    async fn load(
        &self,
        slot: &mut Option<Loaded>,
        model: &SpeechModel,
        path: &Path,
        acceleration: &str,
        operation: &'static str,
    ) -> Result<Loaded, SpeechError> {
        let id = &model.file.id;
        let uses_cpu = acceleration == "auto" && self.state().auto_cpu_model.as_ref() == Some(id);
        let acceleration = if uses_cpu { "cpu" } else { acceleration };
        if let Some(loaded) = slot.take() {
            let loaded_as = &loaded.loaded_as;
            if loaded_as.model_id == *id && loaded_as.acceleration == acceleration {
                return Ok(loaded);
            }
            loaded.native.dispose().await;
        }
        let start = &self.0.inputs.start;
        let native = NativeModel::load(start, &path_text(path), acceleration).await;
        let native = native.map_err(failed(operation))?;
        let loaded_as = Arc::new(LoadedAs {
            model_id: id.clone(),
            acceleration: acceleration.to_owned(),
            is_on_cpu: native.backend.eq_ignore_ascii_case("cpu"),
        });
        self.state().loaded = Arc::downgrade(&loaded_as);
        Ok(Loaded { native, loaded_as })
    }

    /// Finds the pauses for the engine, which works without it too.
    async fn acquire_silence_model(&self, wait: Duration) -> Option<String> {
        let store = &self.0.inputs.store;
        let progress = Arc::default();
        let path = timeout(wait, store.download(&SILERO_VAD, &progress)).await;
        let path = path.ok().and_then(Result::ok);
        let retry_at = path.is_none().then(|| Instant::now() + SILENCE_RETRY);
        if retry_at.is_some() {
            tracing::warn!("Silero unavailable; using raw audio with bounded ASR processing.");
        }
        self.state().silence_retry_at = retry_at;
        path.map(|path| path_text(&path))
    }

    async fn silence_model(
        &self,
        model: &NativeModel,
        options: &TranscriptionOptions,
        is_native_stream: bool,
    ) -> Option<String> {
        if !options.silence_filtering && (is_native_stream || model.supports_long_form) {
            return None;
        }
        let retry_at = self.state().silence_retry_at;
        if retry_at.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        self.acquire_silence_model(Duration::from_secs(15)).await
    }

    async fn status_of(&self, settings: &Value) -> Result<Value, SpeechError> {
        if let Some(reason) = (self.0.inputs.unsupported)().await {
            return Ok(json!({ "supported": false, "reason": reason }));
        }
        let model = self.selected(settings)?;
        let is_ready = self.0.inputs.store.is_ready(&model.file);
        let devices = self.gpu_devices().await;
        let acceleration = acceleration_of(settings);
        let id = Some(model.file.id.as_str());
        let (is_transcribing, auto_uses_cpu) = {
            let state = self.state();
            let is_loaded_on_cpu = state.loaded.upgrade().is_some_and(|loaded| {
                Some(loaded.model_id.as_str()) == id
                    && loaded.acceleration == "auto"
                    && loaded.is_on_cpu
            });
            let uses_cpu = devices.is_empty() || state.auto_cpu_model.as_deref() == id;
            (state.is_transcribing, uses_cpu || is_loaded_on_cpu)
        };
        let uses_cpu = acceleration == "cpu" || (acceleration == "auto" && auto_uses_cpu);
        let unload_timeout = text_setting(settings, "speechModelUnloadTimeout", "min_15");
        Ok(json!({
            "supported": true,
            "state": if is_transcribing {
                "transcribing"
            } else if is_ready {
                "ready"
            } else {
                "missing-model"
            },
            "modelId": model.file.id,
            "model": model.name,
            "size": model.file.size,
            "supportsStreaming": model.supports_streaming,
            "supportsBufferedStreaming": true,
            "supportsModelLinking": true,
            "supportsTranslation": model.supports_translation,
            "languages": model.languages,
            "supportsLanguageDetection": model.supports_language_detection,
            "acceleration": acceleration,
            "benchmarkTier": if uses_cpu { "cpu" } else { "accelerated" },
            "modelUnloadTimeout": unload_timeout,
            "gpuDevices": devices,
        }))
    }

    pub async fn status(&self) -> Result<Value, SpeechError> {
        let settings = self.settings("status").await?;
        self.status_of(&settings).await
    }

    /// `EnvironmentSpeechModels`.
    pub async fn models(&self, with_benchmarks: bool) -> Result<Value, SpeechError> {
        let settings = self.settings("model listing").await?;
        let selected = &self.selected(&settings)?.file.id;
        let store = &self.0.inputs.store;
        let download = {
            let state = self.state();
            state.download.as_ref().map(|download| {
                let progress = &download.progress;
                let downloaded = progress.downloaded.load(Ordering::Relaxed);
                let is_verifying = progress.verifying.load(Ordering::Relaxed);
                (download.model_id.clone(), downloaded, is_verifying)
            })
        };
        let models = (self.0.inputs.models)().iter().map(|model| {
            let file = &model.file;
            let is_ready = store.is_ready(file);
            let download = download.as_ref().filter(|(id, ..)| *id == file.id);
            let mut listed = json!({
                "id": file.id,
                "name": model.name,
                "description": model.description,
                "size": file.size,
                "languages": model.languages,
                // The contract needs these, and nothing shows them.
                "accuracy": 0,
                "speed": 0,
                "recommended": model.recommended,
                "supportsStreaming": model.supports_streaming,
                "supportsLanguageDetection": model.supports_language_detection,
                "supportsTranslation": model.supports_translation,
                "active": is_ready && *selected == file.id,
                "state": match download {
                    Some((.., true)) => "verifying",
                    Some(_) => "downloading",
                    None if is_ready => "installed",
                    None => "downloadable",
                },
            });
            if with_benchmarks {
                listed["benchmark"] = model.benchmark.clone();
            }
            if let Some((_, downloaded, _)) = download {
                listed["downloaded"] = json!(downloaded);
            }
            if is_ready && let Some(source) = store.linked_from(file) {
                listed["linkedFrom"] = json!(source);
            }
            listed
        });
        Ok(json!({ "models": models.collect::<Vec<_>>() }))
    }

    /// The end of the download of `model_id`, which starts unless it already did.
    fn start_download(
        &self,
        model_id: &str,
    ) -> Result<watch::Receiver<Option<Outcome>>, SpeechError> {
        let model = self.model(model_id)?;
        let mut state = self.state();
        if let Some(download) = &state.download {
            if download.model_id == model_id {
                return Ok(download.done.clone());
            }
            return Err(SpeechError::Busy);
        }
        if self.0.slot.try_lock().is_err() {
            return Err(SpeechError::Busy);
        }
        let (sender, done) = watch::channel(None);
        let progress = Arc::<Progress>::default();
        let finish = Finish {
            speech: self.clone(),
            outcome: None,
            done: sender,
        };
        state.download = Some(Download {
            model_id: model_id.to_owned(),
            progress: Arc::clone(&progress),
            abort: None,
            done: done.clone(),
        });
        // It goes on when the client that asked leaves.
        let task = tokio::spawn(async move {
            let mut finish = finish;
            let speech = finish.speech.clone();
            let file = speech.0.inputs.store.download(&model.file, &progress);
            let silence = speech.acquire_silence_model(Duration::from_secs(2 * 60));
            let (file, _) = join(file, silence).await;
            let outcome = file.map(drop).map_err(failed("model download"));
            let _ = finish.outcome.insert(outcome);
        });
        if let Some(download) = &mut state.download {
            download.abort = Some(task.abort_handle());
        }
        Ok(done)
    }

    /// `EnvironmentSpeechModelDownload`.
    pub async fn download_model(&self, model_id: &str) -> Result<Value, SpeechError> {
        self.require_supported().await?;
        let mut done = self.start_download(model_id)?;
        let outcome = done.wait_for(Option::is_some).await;
        let outcome = outcome.map(|outcome| outcome.clone()).ok().flatten();
        let is_cancelled = outcome.is_none();
        outcome.unwrap_or(Ok(()))?;
        let mut models = self.models(false).await?;
        models["cancelled"] = json!(is_cancelled);
        Ok(models)
    }

    pub async fn cancel_download(&self, model_id: &str) -> Result<Value, SpeechError> {
        let done = {
            let state = self.state();
            let download = state.download.as_ref();
            let download = download.filter(|download| download.model_id == model_id);
            download.map(|download| {
                if let Some(task) = &download.abort {
                    task.abort();
                }
                download.done.clone()
            })
        };
        if let Some(mut done) = done {
            let _ = done.wait_for(Option::is_some).await;
        }
        self.models(false).await
    }

    pub async fn select_model(&self, model_id: &str) -> Result<Value, SpeechError> {
        const SELECTION: &str = "model selection";
        let mut occupied = self.occupy()?;
        let model = self.model(model_id)?;
        if !self.0.inputs.store.is_ready(&model.file) {
            return Err(SpeechError::ModelNotFound);
        }
        if let Some(loaded) = occupied.slot.take() {
            loaded.native.dispose().await;
        }
        let patch = json!({ "speechModelId": model_id });
        self.write(SELECTION, patch).await?;
        drop(occupied);
        self.models(false).await
    }

    pub async fn remove_model(&self, model_id: &str) -> Result<Value, SpeechError> {
        const REMOVAL: &str = "model removal";
        let mut occupied = self.occupy()?;
        let settings = self.settings(REMOVAL).await?;
        let model = self.model(model_id)?;
        let is_loaded = |loaded: &mut Loaded| loaded.loaded_as.model_id == model_id;
        if let Some(loaded) = occupied.slot.take_if(is_loaded) {
            loaded.native.dispose().await;
        }
        let store = &self.0.inputs.store;
        let removed = store.remove(&model.file);
        removed.map_err(|error| failed(REMOVAL)(error.to_string()))?;
        if self.selected(&settings)?.file.id == model_id {
            let mut others = (self.0.inputs.models)().iter();
            let other =
                others.find(|other| other.file.id != model_id && store.is_ready(&other.file));
            if let Some(other) = other {
                let patch = json!({ "speechModelId": other.file.id });
                self.write(REMOVAL, patch).await?;
            }
        }
        drop(occupied);
        self.models(false).await
    }

    /// Uses the files of the catalog that are at `source`, a file or a folder of this computer.
    pub async fn link_models(&self, source: &str) -> Result<Value, SpeechError> {
        const LINKING: &str = "model linking";
        self.require_supported().await?;
        let settings = self.settings(LINKING).await?;
        let store = &self.0.inputs.store;
        let linked = {
            let _occupied = self.occupy()?;
            let models = (self.0.inputs.models)().iter();
            let models = models.map(|model| model.file.clone()).collect();
            let linked = store.link(models, source.to_owned()).await;
            linked.map_err(failed(LINKING))?
        };
        let first = linked.first().ok_or(SpeechError::ModelNotFound)?;
        if !store.is_ready(&self.selected(&settings)?.file) {
            let patch = json!({ "speechModelId": first });
            self.write(LINKING, patch).await?;
        }
        self.models(false).await
    }

    pub async fn update_acceleration(&self, acceleration: &str) -> Result<Value, SpeechError> {
        const UPDATE: &str = "acceleration update";
        let patch = json!({ "speechAcceleration": acceleration });
        self.write(UPDATE, patch).await?;
        let settings = self.settings(UPDATE).await?;
        self.status_of(&settings).await
    }

    pub async fn update_unload_timeout(&self, timeout: &str) -> Result<Value, SpeechError> {
        const UPDATE: &str = "model unload timeout update";
        let patch = json!({ "speechModelUnloadTimeout": timeout });
        self.write(UPDATE, patch).await?;
        let settings = self.settings(UPDATE).await?;
        self.status_of(&settings).await
    }

    pub async fn prepare_model(&self) -> Result<(), SpeechError> {
        const PREPARATION: &str = "model preparation";
        let settings = self.settings(PREPARATION).await?;
        let mut occupied = self.occupy()?;
        occupied.release.keep = PREPARED_FOR;
        self.require_supported().await?;
        let model = self.selected(&settings)?;
        let path = self.installed(model).await?;
        let acceleration = acceleration_of(&settings);
        let loaded = self.load(&mut occupied.slot, model, &path, acceleration, PREPARATION);
        let loaded = timeout(PREPARE_TIMEOUT, loaded).await;
        let loaded = loaded.map_err(|_| failed(PREPARATION)("it took too long".to_owned()))??;
        *occupied.slot = Some(loaded);
        Ok(())
    }

    pub async fn transcribe(
        &self,
        pcm: &[u8],
        options: TranscriptionOptions,
    ) -> Result<String, SpeechError> {
        const PREPARATION: &str = "model preparation";
        let settings = self.settings("transcription").await?;
        let mut occupied = self.occupy()?;
        self.require_supported().await?;
        if decode_speech_pcm(pcm).is_none() {
            return Err(SpeechError::InvalidAudio);
        }
        self.state().is_transcribing = true;
        let model = self.selected(&settings)?;
        let mut plan = Plan::new(model, options);
        plan.translates = plan.options.translate_to_english
            && model.supports_translation
            && plan.language != "en";
        let path = self.installed(model).await?;
        let acceleration = acceleration_of(&settings);
        let slot = &mut *occupied.slot;
        let mut loaded = self
            .load(slot, model, &path, acceleration, PREPARATION)
            .await?;
        let vad = self.silence_model(&loaded.native, &plan.options, false);
        let vad = vad.await;
        let recognition = plan.recognition(&loaded.native, vad.as_deref());
        let text = match loaded.native.transcribe(pcm, recognition).await {
            Err(_) if can_retry_on_cpu(acceleration, &loaded) => {
                loaded.native.dispose().await;
                loaded = self.load(slot, model, &path, "cpu", PREPARATION).await?;
                self.state().auto_cpu_model = Some(model.file.id.clone());
                let recognition = plan.recognition(&loaded.native, vad.as_deref());
                loaded.native.transcribe(pcm, recognition).await
            }
            text => text,
        };
        let text = text.map_err(failed("inference"))?;
        let text = plan.finalize(&plan.correct(&loaded.native, &text));
        *slot = Some(loaded);
        Ok(text)
    }

    pub async fn start_stream(
        &self,
        options: TranscriptionOptions,
    ) -> Result<SpeechStream, SpeechError> {
        self.require_supported().await?;
        let mut occupied = self.occupy()?;
        self.state().is_transcribing = true;
        let settings = self.settings(STREAMING).await?;
        let model = self.selected(&settings)?;
        let path = self.installed(model).await?;
        let acceleration = acceleration_of(&settings).to_owned();
        let slot = &mut occupied.slot;
        let loaded = self.load(slot, model, &path, &acceleration, STREAMING);
        let loaded = loaded.await?;
        let is_native = loaded.native.supports_streaming;
        let vad = self.silence_model(&loaded.native, &options, is_native);
        let vad = vad.await;
        let mut stream = SpeechStream {
            speech: self.clone(),
            occupied: Some(occupied),
            loaded: Some(loaded),
            is_started: false,
            plan: Plan::new(model, options),
            model,
            path,
            acceleration,
            vad,
            received: Vec::new(),
            byte_length: 0,
            is_retried: false,
            revision_base: 0,
            last_revision: 0,
        };
        if let Err(cause) = stream.begin().await {
            stream.recover_on_cpu(cause).await?;
        }
        Ok(stream)
    }
}

/// "auto" can land on a GPU that the engine cannot run. A GPU that the user chose, and the CPU,
/// report their error.
fn can_retry_on_cpu(acceleration: &str, loaded: &Loaded) -> bool {
    acceleration == "auto" && !loaded.loaded_as.is_on_cpu
}

const STREAMING: &str = "streaming transcription";
type Update = (u64, Value);

/// A recording that is written down while it goes on. Dropped before its end, it leaves the model
/// ready for the next one.
pub struct SpeechStream {
    speech: LocalSpeech,
    occupied: Option<Occupied>,
    loaded: Option<Loaded>,
    is_started: bool,
    plan: Plan,
    model: &'static SpeechModel,
    path: PathBuf,
    acceleration: String,
    vad: Option<String>,
    /// For the CPU, should the GPU fail.
    received: Vec<Bytes>,
    byte_length: usize,
    is_retried: bool,
    /// The client's revisions go on when a new process counts from the start.
    revision_base: u64,
    last_revision: u64,
}

impl SpeechStream {
    fn native(&self) -> Result<&NativeModel, String> {
        let loaded = self.loaded.as_ref().filter(|_| self.is_started);
        let loaded = loaded.ok_or("Speech stream is not ready.")?;
        Ok(&loaded.native)
    }

    async fn begin(&mut self) -> Result<(), String> {
        let loaded = self.loaded.as_ref().ok_or("Speech stream is closed.")?;
        let native = &loaded.native;
        self.plan.translates = self.plan.options.translate_to_english
            && !native.supports_streaming
            && native.supports_translation
            && self.plan.language != "en";
        let recognition = self.plan.recognition(native, self.vad.as_deref());
        native.begin(recognition).await?;
        self.is_started = true;
        Ok(())
    }

    /// Plays what was received to a new process. Returns its last update.
    async fn recover_on_cpu(&mut self, cause: String) -> Result<Option<Update>, SpeechError> {
        let failed = failed(STREAMING);
        self.is_started = false;
        let loaded = self.loaded.take();
        let (Some(loaded), Some(occupied)) = (loaded, &mut self.occupied) else {
            return Err(failed(cause));
        };
        if self.is_retried || !can_retry_on_cpu(&self.acceleration, &loaded) {
            return Err(failed(cause));
        }
        self.is_retried = true;
        loaded.native.dispose().await;
        let slot = &mut occupied.slot;
        let loaded = self
            .speech
            .load(slot, self.model, &self.path, "cpu", STREAMING);
        self.loaded = Some(loaded.await?);
        self.speech.state().auto_cpu_model = Some(self.model.file.id.clone());
        self.begin().await.map_err(&failed)?;
        let mut update = None;
        for chunk in &self.received {
            let fed = self.native().map_err(&failed)?.feed(chunk).await;
            update = Some(fed.map_err(&failed)?);
        }
        Ok(update)
    }

    /// The `revision` and the `text` of the update that answers these samples.
    pub async fn feed(&mut self, samples: Bytes) -> Result<Update, SpeechError> {
        self.native().map_err(failed(STREAMING))?;
        let length = samples.len();
        if length > MAX_CHUNK_BYTES
            || self.byte_length + length > MAX_SPEECH_BYTES
            || decode_speech_pcm(&samples).is_none()
        {
            return Err(SpeechError::InvalidAudio);
        }
        self.byte_length += length;
        self.received.push(samples.clone());
        let fed = self.native().map_err(failed(STREAMING))?.feed(&samples);
        let update = match fed.await {
            Ok(update) => Some(update),
            Err(cause) => {
                let update = self.recover_on_cpu(cause).await?;
                self.revision_base += self.last_revision;
                self.last_revision = 0;
                update
            }
        };
        let native = self.native().map_err(failed(STREAMING))?;
        let (revision, text) = update.unwrap_or((self.last_revision, Value::Null));
        let correct = |name: &str| {
            let text = text[name].as_str().unwrap_or_default();
            self.plan.correct(native, text)
        };
        let text = if text.is_null() {
            Value::Null
        } else {
            json!({ "committed": correct("committed"), "tentative": correct("tentative") })
        };
        self.last_revision = revision;
        Ok((self.revision_base + revision, text))
    }

    pub async fn finish(&mut self) -> Result<String, SpeechError> {
        let finished = self.native().map_err(failed(STREAMING))?.finish().await;
        let text = match finished {
            Ok(text) => text,
            Err(cause) => {
                self.recover_on_cpu(cause).await?;
                let native = self.native().map_err(failed(STREAMING))?;
                let finished = native.finish().await;
                finished.map_err(|cause| {
                    self.is_started = false;
                    failed(STREAMING)(cause)
                })?
            }
        };
        let native = self.native().map_err(failed(STREAMING))?;
        let text = self.plan.finalize(&self.plan.correct(native, &text));
        if let Some(mut occupied) = self.occupied.take() {
            *occupied.slot = self.loaded.take();
        }
        Ok(text)
    }
}

impl Drop for SpeechStream {
    fn drop(&mut self) {
        let (Some(mut occupied), Some(loaded)) = (self.occupied.take(), self.loaded.take()) else {
            return;
        };
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let is_started = self.is_started;
        runtime.spawn(async move {
            let is_reset = is_started
                && matches!(
                    timeout(RESET_TIMEOUT, loaded.native.reset()).await,
                    Ok(Ok(()))
                );
            if is_reset {
                *occupied.slot = Some(loaded);
            } else {
                loaded.native.dispose().await;
            }
        });
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "local_speech_tests.rs"]
pub(crate) mod tests;
