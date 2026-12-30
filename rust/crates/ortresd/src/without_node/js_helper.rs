//! The Node of the user's own, for what is JavaScript: two SDKs, the engine for speech and the code
//! of the workflows. It runs `ortres-js-helper.mjs` (apps/server/src/jsHelper.ts) while a session, a
//! text or a status check of Cursor or Muse needs it, while a speech model is loaded and while a
//! workflow's code runs. Where their Node cannot, the desktop app's own runtime does.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use futures::FutureExt as _;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::provider_cursor::server_adapter::CURSOR_DRIVER_KIND;
use ortres_provider::provider_muse::server_adapter::MUSE_PROVIDER;
use ortres_provider::server_status::is_command_missing_error;

use crate::orchestrator_runtime::node_cursor::{ResolveSdkWorker, SdkWorker};
use crate::provider::session_members::MissingNode;

const FILE: &str = "ortres-js-helper.mjs";
/// `engines` of `@cursor/sdk`, which needs the newer one of the two.
const MINIMUM: (u32, u32) = (22, 13);
/// The first to run TypeScript as it is, which the definition files are.
const MINIMUM_FOR_WORKFLOWS: (u32, u32) = (22, 18);
/// The program behind a shim too. No spaces or quotes: a shim on Windows runs in a shell.
const WHICH_NODE: &str = "JSON.stringify([process.version,process.execPath])";
/// Set by the desktop app: its Electron, which is a Node when `AS_NODE` is set.
const FALLBACK_NODE: &str = "ORTRES_FALLBACK_NODE_PATH";
/// Without it Electron opens a window instead.
const AS_NODE: (&str, &str) = ("ELECTRON_RUN_AS_NODE", "1");
/// Less than the threads wait for the answer.
const TIMEOUT_MS: u64 = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sdk {
    Cursor,
    Muse,
    /// Not an SDK: the code of the definition files.
    Workflows,
    /// Not an SDK: recordings that this computer writes down.
    Speech,
}

impl Sdk {
    /// Of the driver, which is also what the helper calls it.
    pub fn named(name: &str) -> Option<Self> {
        [Self::Cursor, Self::Muse]
            .into_iter()
            .find(|sdk| sdk.argument() == name)
    }

    fn argument(self) -> &'static str {
        match self {
            Self::Cursor => CURSOR_DRIVER_KIND,
            Self::Muse => MUSE_PROVIDER,
            Self::Workflows => "workflows",
            Self::Speech => "speech",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cursor => "Cursor",
            Self::Muse => "Muse Code",
            Self::Workflows => "Workflow code",
            Self::Speech => "Voice transcription",
        }
    }

    fn minimum(self) -> (u32, u32) {
        match self {
            Self::Cursor | Self::Muse | Self::Speech => MINIMUM,
            Self::Workflows => MINIMUM_FOR_WORKFLOWS,
        }
    }
}

#[derive(Clone)]
struct FoundNode {
    path: String,
    version: String,
    /// Another Node can take its place, or none.
    modified: SystemTime,
}

fn modified(path: &str) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// What a `node` said when it was asked for its version.
enum Asked {
    Missing,
    Broken,
    Told { version: String, path: String },
}

/// `slot` for as long as its file is the same.
fn kept(slot: &Mutex<Option<FoundNode>>) -> Option<FoundNode> {
    let found = slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
    found.filter(|found| modified(&found.path) == Some(found.modified))
}

fn keep(slot: &Mutex<Option<FoundNode>>, path: &str, version: &str) {
    if let Some(modified) = modified(path) {
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(FoundNode {
            path: path.to_owned(),
            version: version.to_owned(),
            modified,
        });
    }
}

fn is_new_enough(version: &str, minimum: (u32, u32)) -> bool {
    let mut parts = version.trim_start_matches('v').split('.');
    let mut part = || parts.next().and_then(|part| part.parse().ok());
    part()
        .zip(part())
        .is_some_and(|version: (u32, u32)| version >= minimum)
}

/// Where the packages put the helper: beside this program.
fn installed_helper() -> PathBuf {
    let program = std::env::current_exe().ok();
    let folder = program.as_deref().and_then(Path::parent);
    folder.map_or_else(|| FILE.into(), |folder| folder.join(FILE))
}

pub struct JsHelper {
    file: PathBuf,
    /// What the providers start from, as it is now.
    environment: Arc<Mutex<HashMap<String, String>>>,
    commands: ProbeCommands,
    found: Mutex<Option<FoundNode>>,
    /// The runtime of the desktop app that started this server.
    fallback: Option<String>,
    fallback_found: Mutex<Option<FoundNode>>,
}

impl JsHelper {
    /// `ORTRES_JS_HELPER_PATH` names the helper of a build that is not installed.
    pub fn new(environment: Arc<Mutex<HashMap<String, String>>>, commands: ProbeCommands) -> Self {
        let named = std::env::var_os("ORTRES_JS_HELPER_PATH").filter(|path| !path.is_empty());
        let file = named.map_or_else(installed_helper, PathBuf::from);
        let fallback = std::env::var(FALLBACK_NODE).ok();
        Self {
            fallback: fallback.filter(|path| !path.is_empty()),
            ..Self::with_file(file, environment, commands)
        }
    }

    fn with_file(
        file: PathBuf,
        environment: Arc<Mutex<HashMap<String, String>>>,
        commands: ProbeCommands,
    ) -> Self {
        Self {
            file,
            environment,
            commands,
            found: Mutex::default(),
            fallback: None,
            fallback_found: Mutex::default(),
        }
    }

    /// What a program of the user's starts from.
    pub fn environment(&self) -> HashMap<String, String> {
        let environment = self.environment.lock();
        environment.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How to start the host of `sdk`, or in words why this computer cannot.
    pub async fn worker(&self, sdk: Sdk) -> Result<SdkWorker, String> {
        let (command, env) = match self.node(sdk).await {
            Ok(node) => (node, BTreeMap::new()),
            Err(refusal) => {
                let own = self.fallback_node(sdk).await.ok_or(refusal)?;
                let env = BTreeMap::from([(AS_NODE.0.to_owned(), AS_NODE.1.to_owned())]);
                (own, env)
            }
        };
        if !self.file.is_file() {
            return Err(format!(
                "This installation of Ortres lacks {FILE}, which runs {}. Install Ortres again.",
                sdk.label()
            ));
        }
        Ok(SdkWorker {
            command,
            args: vec![
                self.file.to_string_lossy().into_owned(),
                sdk.argument().to_owned(),
            ],
            env,
        })
    }

    pub fn resolver(self: &Arc<Self>, sdk: Sdk) -> ResolveSdkWorker {
        let helper = Arc::clone(self);
        Arc::new(move || {
            let helper = Arc::clone(&helper);
            async move { helper.worker(sdk).await }.boxed()
        })
    }

    pub fn missing_node(self: &Arc<Self>, sdk: Sdk) -> MissingNode {
        let helper = Arc::clone(self);
        Arc::new(move || {
            let helper = Arc::clone(&helper);
            async move { helper.worker(sdk).await.err() }.boxed()
        })
    }

    /// The `node` on PATH, or in words why it will not do.
    async fn node(&self, sdk: Sdk) -> Result<String, String> {
        let label = sdk.label();
        let (major, minor) = sdk.minimum();
        let too_old = |version: &str| {
            format!(
                "{label} needs Node.js {major}.{minor} or newer, and node on PATH is {version}. Update Node.js, then retry."
            )
        };
        if let Some(found) = kept(&self.found) {
            return if is_new_enough(&found.version, sdk.minimum()) {
                Ok(found.path)
            } else {
                Err(too_old(&found.version))
            };
        }
        match self.ask("node", &self.environment()).await {
            Asked::Missing => Err(format!(
                "{label} runs in Node.js, and node is not on PATH. Install Node.js {major}.{minor} or newer, then retry."
            )),
            Asked::Broken => Err(format!(
                "{label} runs in Node.js, and the node on PATH does not start. Install Node.js {major}.{minor} or newer, then retry."
            )),
            Asked::Told { version, path } => {
                keep(&self.found, &path, &version);
                if !is_new_enough(&version, sdk.minimum()) {
                    return Err(too_old(&version));
                }
                Ok(path)
            }
        }
    }

    /// The desktop app's runtime, if there is one and it will do.
    async fn fallback_node(&self, sdk: Sdk) -> Option<String> {
        let named = self.fallback.as_deref()?;
        let found = if let Some(found) = kept(&self.fallback_found) {
            found.version
        } else {
            modified(named)?;
            let mut environment = self.environment();
            environment.insert(AS_NODE.0.to_owned(), AS_NODE.1.to_owned());
            let Asked::Told { version, .. } = self.ask(named, &environment).await else {
                return None;
            };
            // By the name it was given: that is what starts it.
            keep(&self.fallback_found, named, &version);
            version
        };
        is_new_enough(&found, sdk.minimum()).then(|| named.to_owned())
    }

    async fn ask(&self, node: &str, environment: &HashMap<String, String>) -> Asked {
        let answer = self
            .commands
            .run(node, &["-p", WHICH_NODE], environment, None, TIMEOUT_MS)
            .await;
        if let Some(Err(error)) = &answer
            && is_command_missing_error(error)
        {
            return Asked::Missing;
        }
        let answer = answer.and_then(Result::ok);
        let told = answer.and_then(|answer| {
            // A shim can say something of its own first.
            let last = answer
                .stdout
                .lines()
                .rfind(|line| !line.trim().is_empty())?;
            serde_json::from_str::<(String, String)>(last).ok()
        });
        match told {
            Some((version, path)) => Asked::Told { version, path },
            None => Asked::Broken,
        }
    }
}

#[cfg(test)]
#[path = "js_helper_tests.rs"]
pub(super) mod tests;
