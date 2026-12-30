//! The plugin host (`m3/plugin-host/server/PluginHostManager.ts`), for a server without Node: the
//! plugins in `plugins` of the Ortres home, and the programs that they start.
//!
//! Node tells listeners in its own process of a change, and has none; so nothing is told here.

mod files;
mod manifest;
mod programs;
mod sdk;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use futures::future::join_all;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;

use self::files::{Asset, Found};
use self::manifest::{Manifest, Runtime, sanitize_plugin_id};
use self::programs::Programs;
use crate::owned_tables::now_iso;

pub use self::sdk::SDK;

static HOST: OnceLock<Arc<PluginHost>> = OnceLock::new();

/// Has this process serve the plugins of `base_dir`.
pub fn own(base_dir: &Path) -> reqwest::Result<()> {
    let host = PluginHost::new(base_dir)?;
    let _ = HOST.set(Arc::new(host));
    Ok(())
}

/// `None` where Node has the plugins.
pub fn host() -> Option<Arc<PluginHost>> {
    HOST.get().cloned()
}

/// Called as soon as this process was asked to end.
pub fn begin_stop() {
    if let Some(host) = HOST.get() {
        host.programs.begin_stop();
    }
}

/// Ends the programs of all plugins.
pub async fn close() {
    if let Some(host) = HOST.get() {
        host.programs.close().await;
    }
}

/// The same for a process that ends at once.
pub async fn stop_now() {
    if let Some(host) = HOST.get() {
        host.programs.stop_now().await;
    }
}

/// `M3PluginRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    pub manifest: Manifest,
    pub root_dir: String,
    pub enabled: bool,
    pub status: &'static str,
    pub is_symlink: bool,
    pub entry_url: Option<String>,
    pub sidecar_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugins {
    pub plugins_dir: String,
    pub plugins: Vec<Plugin>,
}

impl Plugins {
    fn take(self, id: &str) -> Option<Plugin> {
        let mut plugins = self.plugins.into_iter();
        plugins.find(|plugin| plugin.manifest.id == id)
    }
}

/// `createBridgeEvent`.
pub fn bridge_event(event: &str, payload: Map<String, Value>) -> Value {
    json!({
        "version": 1,
        "type": "m3:event",
        "event": event,
        "payload": payload,
        "timestamp": now_iso(),
    })
}

/// Never what git could read as an option.
fn is_git_source(source: &str) -> bool {
    let starts = ["github:", "https://", "http://", "git@", "ssh://"];
    starts.iter().any(|start| source.starts_with(start))
}

fn git_url(source: &str) -> String {
    match source.strip_prefix("github:") {
        Some(name) => format!("https://github.com/{}.git", name.trim_matches('/')),
        None => source.to_owned(),
    }
}

fn id_of_source(source: &str) -> String {
    let source = source.trim_end_matches('/');
    let end = source.len().saturating_sub(4);
    let is_git = source
        .get(end..)
        .is_some_and(|end| end.eq_ignore_ascii_case(".git"));
    let source = if is_git { &source[..end] } else { source };
    let mut names = source.rsplit(['/', ':', '\\']);
    let name = names.find(|name| !name.is_empty());
    sanitize_plugin_id(name.unwrap_or("plugin"))
}

/// The folder that a source on this machine names.
fn folder_of(source: &str) -> Result<PathBuf, String> {
    let folder = if source == "~" || source.starts_with("~/") {
        ortres_paths::expand_home_path(source, &host_process::home_directory())
    } else {
        source.to_owned()
    };
    std::path::absolute(folder).map_err(|error| error.to_string())
}

/// Never asks for a password: nobody sees the terminal of this server.
fn clone_command(url: &str, target: &Path) -> tokio::process::Command {
    let environment = host_process::environment();
    let environment = environment
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)));
    let mut command = tokio::process::Command::new("git");
    command
        .args(["clone", "--depth", "1", "--", url])
        .arg(target)
        .env_clear()
        .envs(environment)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    programs::without_window(&mut command);
    command
}

/// Ends with this server, as its task does.
async fn git_clone(url: &str, target: &Path) -> Result<(), String> {
    let output = clone_command(url, target).output().await;
    let output = output.map_err(|error| programs::spawn_failure("git", &error))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = js_trim(&said);
    Err(if said.is_empty() {
        let code = output.status.code().unwrap_or(-1);
        format!("git clone exited with code {code}")
    } else {
        said.to_owned()
    })
}

/// Off the async threads. The error is that of a panic there.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = spawn_blocking(work).await;
    done.unwrap_or_else(|error| Err(error.to_string()))
}

fn already_exists(id: &str, folder: &Path) -> String {
    format!("Plugin \"{id}\" already exists at {}.", folder.display())
}

/// Removes what an install that failed has made.
async fn remove_made(folder: PathBuf) {
    let removed = blocking(move || {
        files::remove(&folder).map_err(|error| files::failure(&error, "rm", &folder))
    });
    if let Err(error) = removed.await {
        tracing::warn!(error, "a plugin that was not installed left its folder");
    }
}

/// What `plugins-state.json` says of one plugin.
fn saved_text(saved: Option<&Value>, name: &str) -> Option<String> {
    let text = saved?.get(name)?.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

pub struct PluginHost {
    plugins_dir: PathBuf,
    state_path: PathBuf,
    pub programs: Programs,
    /// One install at a time, so that two do not make the same plugin.
    installing: Mutex<()>,
    /// Held from the reading to the writing of `state_path`.
    saving: Mutex<()>,
}

impl PluginHost {
    pub fn new(base_dir: &Path) -> reqwest::Result<Self> {
        Ok(Self {
            plugins_dir: base_dir.join("plugins"),
            state_path: base_dir.join("userdata").join("plugins-state.json"),
            programs: Programs::new()?,
            installing: Mutex::default(),
            saving: Mutex::default(),
        })
    }

    /// Changes `plugins` of the saved state.
    async fn save(
        &self,
        change: impl FnOnce(&mut Map<String, Value>) + Send + 'static,
    ) -> Result<(), String> {
        let _saving = self.saving.lock().await;
        let path = self.state_path.clone();
        blocking(move || {
            let mut plugins = files::read_state(&path);
            change(&mut plugins);
            files::write_state(&path, plugins)
                .map_err(|error| files::failure(&error, "open", &path))
        })
        .await
    }

    /// Starts the programs of the plugins that are on, and stops those of the others.
    pub async fn list(&self) -> Plugins {
        let (plugins_dir, state_path) = (self.plugins_dir.clone(), self.state_path.clone());
        let found = spawn_blocking(move || {
            let state = files::read_state(&state_path);
            (state, files::find_plugins(&plugins_dir))
        });
        let (state, found) = found.await.unwrap_or_default();
        let plugins = found.into_iter().map(|found| self.look_at(&state, found));
        let mut plugins = join_all(plugins).await;
        plugins.sort_by(|a, b| {
            let (a, b) = (&a.manifest.name, &b.manifest.name);
            match ortres_fs::browse::COLLATOR.as_ref() {
                Some(collator) => collator.compare(a, b),
                None => a.cmp(b),
            }
        });
        Plugins {
            plugins_dir: self.plugins_dir.to_string_lossy().into_owned(),
            plugins,
        }
    }

    async fn look_at(&self, state: &Map<String, Value>, found: Found) -> Plugin {
        let (manifest, refusal) = match found.manifest {
            Ok(manifest) => (manifest, None),
            Err(error) => (Manifest::of_refused(&found.folder), Some(error)),
        };
        let saved = state.get(&manifest.id).filter(|_| refusal.is_none());
        let mut plugin = Plugin {
            root_dir: found.root.to_string_lossy().into_owned(),
            enabled: false,
            status: "error",
            is_symlink: found.is_symlink,
            entry_url: None,
            sidecar_port: None,
            error_message: refusal,
            installed_at: saved_text(saved, "installedAt"),
            source_url: saved_text(saved, "sourceUrl"),
            manifest,
        };
        if plugin.error_message.is_some() {
            return plugin;
        }
        let manifest = &plugin.manifest;
        if saved.is_some_and(|saved| saved["enabled"] == false) {
            self.programs.stop(&manifest.id);
            plugin.status = "disabled";
            return plugin;
        }
        plugin.enabled = true;
        let id = encode_uri_component(&manifest.id);
        match &manifest.runtime {
            Runtime::Static { entry } => {
                let entry = entry.trim_start_matches('/');
                let url = format!("/api/m3-plugins/static/{id}/{entry}?m3_plugin_id={id}");
                plugin.entry_url = Some(url);
                plugin.status = "active";
            }
            Runtime::Sidecar(program) => {
                let running = self
                    .programs
                    .ensure_running(&manifest.id, program, &found.root);
                let port = running.await;
                let error = self.programs.error(&manifest.id);
                plugin.status = match (&error, port) {
                    (Some(_), _) => "error",
                    (None, Some(_)) => "active",
                    (None, None) => "starting",
                };
                plugin.entry_url =
                    port.map(|_| format!("/api/m3-plugins/sidecar/{id}/?m3_plugin_id={id}"));
                plugin.sidecar_port = port;
                plugin.error_message = error;
            }
        }
        plugin
    }

    /// `id` is the one asked for, `source` a git URL or a folder on this machine.
    pub async fn install(
        &self,
        source: String,
        id: Option<&str>,
        link: bool,
    ) -> Result<Plugin, String> {
        let _installing = self.installing.lock().await;
        let id = id.map_or_else(|| id_of_source(&source), sanitize_plugin_id);
        let target = self.plugins_dir.join(&id);
        let (made, plugins_dir) = (target.clone(), self.plugins_dir.clone());
        let shown = id.clone();
        blocking(move || {
            std::fs::create_dir_all(&plugins_dir)
                .map_err(|error| files::failure(&error, "mkdir", &plugins_dir))?;
            match std::fs::symlink_metadata(&made) {
                Ok(_) => Err(already_exists(&shown, &made)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(files::failure(&error, "lstat", &made)),
            }
        })
        .await?;
        // Listings skip a dot name, so none starts a plugin whose files are not all there.
        let hidden = format!(".installing-{}", uuid::Uuid::new_v4().simple());
        let hidden = self.plugins_dir.join(hidden);
        let moved = self.put(&hidden, &target, &id, &source, link).await;
        let manifest = match moved {
            Ok(manifest) => manifest,
            Err(error) => {
                remove_made(hidden.clone()).await;
                let (hidden, target) = (hidden.to_string_lossy(), target.to_string_lossy());
                return Err(error.replace(&*hidden, &target));
            }
        };
        let installed = self.record(manifest.id.clone(), source).await;
        if installed.is_err() {
            if let Some(program) = self.programs.stop(&manifest.id) {
                program.gone().await;
            }
            remove_made(target).await;
        }
        installed
    }

    /// Makes the plugin in `hidden` and, once it is whole, renames it to `target`.
    async fn put(
        &self,
        hidden: &Path,
        target: &Path,
        id: &str,
        source: &str,
        link: bool,
    ) -> Result<Manifest, String> {
        if is_git_source(source) {
            git_clone(&git_url(source), hidden).await?;
        } else {
            let folder = folder_of(source)?;
            let hidden = hidden.to_owned();
            blocking(move || {
                if link {
                    files::link_folder(&folder, &hidden)
                        .map_err(|error| files::failure(&error, "symlink", &folder))
                } else {
                    files::copy(&folder, &hidden)
                }
            })
            .await?;
        }
        let (hidden, target, id) = (hidden.to_owned(), target.to_owned(), id.to_owned());
        blocking(move || {
            let manifest = files::read_installed(&hidden, &id)?;
            files::rename_new(&hidden, &target).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    already_exists(&id, &target)
                } else {
                    files::failure(&error, "rename", &target)
                }
            })?;
            Ok(manifest)
        })
        .await
    }

    /// Saves that the plugin is installed, and gives it as the list has it.
    async fn record(&self, id: String, source: String) -> Result<Plugin, String> {
        let saved_id = id.clone();
        self.save(move |plugins| {
            let saved = json!({ "enabled": true, "installedAt": now_iso(), "sourceUrl": source });
            plugins.insert(saved_id, saved);
        })
        .await?;
        let installed = self.list().await.take(&id);
        installed.ok_or_else(|| format!("Installed plugin \"{id}\" could not be loaded."))
    }

    /// Whether there was such a plugin.
    pub async fn uninstall(&self, id: &str) -> Result<bool, String> {
        let Some(plugin) = self.list().await.take(id) else {
            return Ok(false);
        };
        if let Some(program) = self.programs.stop(id) {
            // Windows keeps the folder that a program runs in.
            program.gone().await;
        }
        let root = PathBuf::from(plugin.root_dir);
        blocking(move || files::remove(&root).map_err(|error| files::failure(&error, "rm", &root)))
            .await?;
        let id = id.to_owned();
        self.save(move |plugins| {
            plugins.shift_remove(&id);
        })
        .await?;
        Ok(true)
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<Plugin, String> {
        let changed = id.to_owned();
        self.save(move |plugins| {
            let saved = plugins.entry(changed).or_insert(Value::Null);
            if !saved.is_object() {
                *saved = json!({});
            }
            saved["enabled"] = json!(enabled);
        })
        .await?;
        if !enabled {
            self.programs.stop(id);
        }
        let plugin = self.list().await.take(id);
        plugin.ok_or_else(|| format!("Plugin \"{id}\" not found."))
    }

    pub async fn reload(&self) -> Plugins {
        self.programs.stop_all();
        self.programs.forget_errors();
        self.list().await
    }

    /// `path` is as the address has it, still encoded.
    pub async fn asset(&self, id: &str, path: &str) -> Option<Asset> {
        let plugin = self.list().await.take(id).filter(|plugin| plugin.enabled)?;
        let (root, path) = (PathBuf::from(plugin.root_dir), path.to_owned());
        spawn_blocking(move || files::read_asset(&root, &path))
            .await
            .ok()?
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
