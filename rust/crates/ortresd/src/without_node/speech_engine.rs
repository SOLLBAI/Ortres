//! What [`LocalSpeech`] is made of on this computer.

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use ortres_shared::host_process;

use super::js_helper::Sdk;
use super::provider_answers::{Registered, registered};
use crate::forge_without_node::UpdateSettings;
use crate::git_without_node::ReadSettings;
use crate::orchestrator_runtime::node_cursor::SdkWorker;
use crate::speech::local_speech::{Inputs, LocalSpeech};
use crate::speech::model;
use crate::speech::model_store::ModelStore;
use crate::speech::native::Worker;
use crate::speech::platform::is_speech_platform_supported;

/// The engine has no library for some computers.
fn missing_library() -> Option<String> {
    let (platform, architecture) = (host_process::platform(), host_process::architecture());
    let libc = match host_process::linux_libc() {
        host_process::LinuxLibc::Gnu => "gnu",
        host_process::LinuxLibc::Musl => "musl",
    };
    let is_supported = is_speech_platform_supported(platform, architecture, Some(libc));
    let reason = || format!("voice transcription is not available on {platform}-{architecture}");
    (!is_supported).then(reason)
}

async fn worker(providers: Registered) -> Result<SdkWorker, String> {
    let providers = registered(providers).await.ok_or("The server stops")?;
    providers.js_helper.worker(Sdk::Speech).await
}

pub fn open(
    providers: Registered,
    state_dir: &Path,
    settings: ReadSettings,
    update_settings: UpdateSettings,
) -> LocalSpeech {
    let asked = providers.clone();
    LocalSpeech::new(Inputs {
        models: model::catalog(),
        store: Arc::new(ModelStore::open(state_dir, host_process::home_directory())),
        settings,
        update_settings,
        unsupported: Arc::new(move || {
            let providers = asked.clone();
            async move {
                match missing_library() {
                    Some(reason) => Some(reason),
                    None => worker(providers).await.err(),
                }
            }
            .boxed()
        }),
        start: Arc::new(move |task| {
            let providers = providers.clone();
            async move {
                let launch = worker(providers).await?;
                Worker::spawn(&launch, task).map_err(|error| error.to_string())
            }
            .boxed()
        }),
    })
}
