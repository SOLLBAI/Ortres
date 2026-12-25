#![allow(dead_code)]

//! What the machine has, and the state of each engine on it.

use std::collections::HashSet;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::command::{Command, CommandOutput, HttpRequest, find_binary};
use super::rpc::read_launch_config;
use super::settings::{EngineSettings, RegisteredServer};
use super::{CMD_TIMEOUT, LocalEngineManager, PROBE_TIMEOUT, locked, server_at};
use crate::inference::inference_server_registry::read_model_list;
use crate::local_engine_adapters::{
    LocalEngineAdapter, engine_base_url, parse_ollama_list, parse_ollama_ps, parse_version_output,
};
use crate::provider::unavailable_provider_snapshot::now_iso;
use crate::usage_opencode::node_join;

const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_millis(2500);
const VERSION_TIMEOUT: Duration = Duration::from_millis(3500);
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// The variables Node repaired, for the commands of one request.
pub(super) type Env = [(String, String)];

/// What `/models` answered.
struct Probe {
    ok: bool,
    models: Vec<String>,
}

/// `Number(text)` of a count of MiB, when it is finite.
fn mebibytes(part: Option<&&str>) -> Option<f64> {
    let part = *part?;
    let number = if part.is_empty() {
        Ok(0.0)
    } else {
        part.parse()
    };
    number.ok().filter(|number: &f64| number.is_finite())
}

fn bytes(mebibytes: f64) -> u64 {
    (mebibytes * BYTES_PER_MIB + 0.5).floor() as u64
}

fn chip_name(cpu: &sysinfo::System) -> Option<String> {
    cpu.cpus().first().map(|cpu| cpu.brand().to_owned())
}

fn is_set(text: &Option<String>) -> bool {
    text.as_ref().is_some_and(|text| !text.is_empty())
}

/// `decodeLmStudioList` and the models of its items; `None` when one field has another type.
fn lm_studio_models(output: &str, active: &[String]) -> Option<Vec<Value>> {
    let items = ortres_shared::js_json::parse(output)?;
    let string = |item: &Value, key: &str| match item.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_owned())),
    };
    let mut models = Vec::new();
    for item in items.as_array()? {
        item.as_object()?;
        let (model_key, path) = (string(item, "modelKey")?, string(item, "path")?);
        let size_bytes = item.get("sizeBytes");
        if size_bytes.is_some_and(|size| !size.is_number()) {
            return None;
        }
        let quantization = match item.get("quantization") {
            None => None,
            Some(quantization) => {
                quantization.as_object()?;
                string(quantization, "name")?
            }
        };
        // Node fails every status over an empty id, which its contract refuses.
        let Some(id) = model_key.or(path).filter(|id| !id.is_empty()) else {
            continue;
        };
        let mut model = Map::from_iter([("id".to_owned(), Value::from(id.as_str()))]);
        if let Some(size_bytes) = size_bytes {
            model.insert("sizeBytes".to_owned(), size_bytes.clone());
        }
        if let Some(quantization) = quantization.filter(|name| !name.is_empty()) {
            model.insert("quantization".to_owned(), quantization.into());
        }
        model.insert("loaded".to_owned(), active.contains(&id).into());
        models.push(Value::Object(model));
    }
    Some(models)
}

fn with_loaded(mut model: Value, active: &[String]) -> Value {
    let loaded = active.iter().any(|id| model["id"] == id.as_str());
    model["loaded"] = loaded.into();
    model
}

impl LocalEngineManager {
    pub(super) async fn run(
        &self,
        command: &str,
        args: &[&str],
        timeout: Duration,
        env: &Env,
    ) -> CommandOutput {
        (self.run_command)(Command {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout,
            env: env.to_vec(),
        })
        .await
    }

    pub(super) fn binary_path(&self, adapter: &LocalEngineAdapter, env: &Env) -> Option<String> {
        find_binary(&adapter.binaries, env, &self.host.extra_search_dirs)
    }

    /// `detectHardware`.
    async fn detect_hardware(&self, env: &Env) -> Value {
        let host = &self.host;
        let cpu_model = host.cpu_model.get_or_init(|| {
            let mut system = sysinfo::System::new();
            system.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
            chip_name(&system)
        });
        let cpu_model = (cpu_model.as_deref().map(js_trim)).filter(|model| !model.is_empty());
        let (total, free) = (host.os.totalmem(), host.os.freemem());
        let unified_memory = host.platform == "darwin" && host.arch == "arm64";
        let (mut gpu_name, mut vram_total, mut vram_used) = (None, None, None);
        if unified_memory {
            let chip = cpu_model.unwrap_or("Apple Silicon");
            gpu_name = Some(format!("{chip} (Unified Memory)"));
            vram_total = Some(total);
            vram_used = Some(total.saturating_sub(free));
        } else {
            let query = [
                "--query-gpu=name,memory.total,memory.used",
                "--format=csv,noheader,nounits",
            ];
            let nvidia = self.run("nvidia-smi", &query, NVIDIA_SMI_TIMEOUT, env);
            let nvidia = nvidia.await;
            if nvidia.exit_code == 0 {
                let first_line = js_trim(&nvidia.stdout).lines().next().unwrap_or_default();
                let parts: Vec<_> = first_line.split(',').map(js_trim).collect();
                gpu_name = (parts.first())
                    .filter(|name| !name.is_empty())
                    .map(|name| (*name).to_owned());
                let total = mebibytes(parts.get(1)).filter(|total| *total > 0.0);
                let used = mebibytes(parts.get(2)).filter(|used| *used >= 0.0);
                (vram_total, vram_used) = (total.map(bytes), used.map(bytes));
            }
        }
        let mut hardware = Map::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                hardware.insert(key.to_owned(), value);
            }
        };
        set("platform", Some(host.platform.into()));
        set("arch", Some(host.arch.into()));
        set("cpuModel", cpu_model.map(Value::from));
        set("cpuCores", Some(host.os.cpus().len().into()));
        set("totalMemoryBytes", Some(total.into()));
        set("freeMemoryBytes", Some(free.into()));
        set("gpuName", gpu_name.map(Value::from));
        set("vramTotalBytes", vram_total.map(Value::from));
        set("vramUsedBytes", vram_used.map(Value::from));
        set("unifiedMemory", Some(unified_memory.into()));
        Value::Object(hardware)
    }

    /// `scanHuggingFaceCacheModels`: local MLX repositories, best effort.
    fn scan_hugging_face_cache_models(&self) -> Vec<String> {
        let hub = [".cache", "huggingface", "hub"].iter();
        let hub = hub.fold(self.host.home.clone(), |path, part| node_join(&path, part));
        let entries = std::fs::read_dir(hub).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        // libuv sorts them off Windows, which lists them in the file system's order.
        if !cfg!(windows) {
            names.sort();
        }
        (names.iter())
            .filter_map(|name| Some(name.strip_prefix("models--")?.replace("--", "/")))
            .filter(|repository| repository.to_lowercase().contains("mlx"))
            .take(64)
            .collect()
    }

    /// `probeModelsEndpoint`; `None` when nothing answered in time.
    async fn probe_models_endpoint(&self, base_url: &str) -> Option<Probe> {
        let request = (self.http)(HttpRequest {
            url: format!("{base_url}/models"),
            body: None,
        });
        let reply = tokio::time::timeout(PROBE_TIMEOUT, request).await.ok()??;
        if !(200..300).contains(&reply.status) {
            return Some(Probe {
                ok: matches!(reply.status, 401 | 403),
                models: Vec::new(),
            });
        }
        let list = read_model_list(&reply.body);
        let models = list.map(|list| list.models).unwrap_or_default();
        let ids = (models.iter()).filter_map(|model| Some(model["id"].as_str()?.to_owned()));
        Some(Probe {
            ok: true,
            models: ids.collect(),
        })
    }

    /// `getVersion`.
    pub(super) async fn get_version(
        &self,
        binary_path: &str,
        version_args: &[String],
        fresh: bool,
        env: &Env,
    ) -> Option<String> {
        if !fresh {
            let cached = locked(&self.version_cache).get(binary_path).cloned();
            if let Some(version) = cached {
                return version;
            }
        }
        let args: Vec<_> = version_args.iter().map(String::as_str).collect();
        let answer = self.run(binary_path, &args, VERSION_TIMEOUT, env).await;
        let version = parse_version_output(if answer.stdout.is_empty() {
            &answer.stderr
        } else {
            &answer.stdout
        });
        locked(&self.version_cache).insert(binary_path.to_owned(), version.clone());
        version
    }

    async fn ollama_models(
        &self,
        binary_path: &str,
        running: bool,
        active: &mut Vec<String>,
        env: &Env,
    ) -> Vec<Value> {
        let ps = async {
            if !running {
                return None;
            }
            let ps = self.run(binary_path, &["ps"], CMD_TIMEOUT, env).await;
            (ps.exit_code == 0).then(|| parse_ollama_ps(&ps.stdout))
        };
        let list = self.run(binary_path, &["list"], CMD_TIMEOUT, env);
        let (list, ps) = tokio::join!(list, ps);
        if list.exit_code != 0 {
            return Vec::new();
        }
        if let Some(mut merged) = ps.filter(|ps| !ps.is_empty()) {
            merged.append(active);
            let mut seen = HashSet::new();
            merged.retain(|id| seen.insert(id.clone()));
            *active = merged;
        }
        (parse_ollama_list(&list.stdout).into_iter())
            .map(|model| with_loaded(model, active))
            .collect()
    }

    /// The models the engine's own tools list. For Ollama, puts those it has loaded in `active`.
    async fn local_models(
        &self,
        adapter: &LocalEngineAdapter,
        binary_path: &str,
        running: bool,
        active: &mut Vec<String>,
        env: &Env,
    ) -> Vec<Value> {
        match adapter.kind {
            "ollama" => (self.ollama_models(binary_path, running, active, env)).await,
            "lm-studio" => {
                let list = self.run(binary_path, &["ls", "--json"], CMD_TIMEOUT, env);
                let list = list.await;
                let models = (list.exit_code == 0).then(|| lm_studio_models(&list.stdout, active));
                models.flatten().unwrap_or_default()
            }
            "mlx" => (self.scan_hugging_face_cache_models().into_iter())
                .map(|id| with_loaded(json!({ "id": id }), active))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `inspectEngine`.
    async fn inspect_engine(
        &self,
        adapter: &LocalEngineAdapter,
        fresh: bool,
        registered_servers: &[RegisteredServer],
        env: &Env,
    ) -> Value {
        let launch_config = self.launch_config(adapter);
        let base_url = engine_base_url(adapter, &launch_config);
        let binary_path = self.binary_path(adapter, env);
        let version = match &binary_path {
            Some(binary) => (self.get_version(binary, &adapter.version_args, fresh, env)).await,
            None => None,
        };
        let process = locked(&self.managed).get(adapter.kind).cloned();
        let managed_alive = process.as_ref().is_some_and(|process| process.is_alive());
        let probe = self.probe_models_endpoint(&base_url).await;
        let running = managed_alive || probe.as_ref().is_some_and(|probe| probe.ok);
        let mut active = probe.map(|probe| probe.models).unwrap_or_default();
        let mut local_models = match &binary_path {
            Some(binary) => (self.local_models(adapter, binary, running, &mut active, env)).await,
            None => Vec::new(),
        };
        // Models the server lists that the engine's tools did not.
        for id in &active {
            if !local_models.iter().any(|model| model["id"] == id.as_str()) {
                local_models.push(json!({ "id": id, "loaded": true }));
            }
        }
        let (recent_logs, last_error) = match &process {
            Some(process) => {
                let log = locked(&process.log);
                (log.lines.clone(), log.last_error.clone())
            }
            None => (Vec::new(), None),
        };
        let mut status = Map::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                status.insert(key.to_owned(), value);
            }
        };
        let install_hint = (adapter.install_hint)(self.host.platform);
        let registered = server_at(registered_servers, &base_url).map(|server| server.id.clone());
        let pid = process.filter(|_| managed_alive).map(|process| process.pid);
        set("kind", Some(adapter.kind.into()));
        set("displayName", Some(adapter.display_name.clone().into()));
        set("description", Some(adapter.description.clone().into()));
        set("defaultPort", Some(adapter.default_port.into()));
        set("baseUrl", Some(base_url.into()));
        set("installed", Some(binary_path.is_some().into()));
        set("binaryPath", binary_path.map(Value::from));
        set("version", version.map(Value::from));
        set("installHint", Some(install_hint.into()));
        set("running", Some(running.into()));
        set("managedByServer", Some(managed_alive.into()));
        set("pid", pid.map(Value::from));
        set("activeModels", Some(active.into()));
        set("localModels", Some(local_models.into()));
        set(
            "launchConfig",
            Some(read_launch_config(&launch_config).fields.into()),
        );
        set("capabilities", Some(adapter.capabilities.clone()));
        set("registeredServerId", registered.map(Value::from));
        set("recentLogs", Some(recent_logs.into()));
        set("lastError", last_error.map(Value::from));
        Value::Object(status)
    }

    /// The engine's status once a request changed it.
    pub(super) async fn inspect(&self, adapter: &LocalEngineAdapter) -> Value {
        let settings = self.settings.get_settings().await;
        let EngineSettings {
            environment,
            inference_servers,
        } = settings;
        let servers = inference_servers.unwrap_or_default();
        (self.inspect_engine(adapter, false, &servers, &environment)).await
    }

    pub async fn list(&self, fresh: bool) -> Value {
        let settings = self.settings.get_settings().await;
        let env = &settings.environment;
        let servers = settings.inference_servers.as_deref().unwrap_or_default();
        let hardware = self.detect_hardware(env).await;
        let checked_at = now_iso();
        let engines =
            (self.adapters.iter()).map(|adapter| self.inspect_engine(adapter, fresh, servers, env));
        let engines = futures::future::join_all(engines).await;
        json!({ "hardware": hardware, "engines": engines, "checkedAt": checked_at })
    }

    pub fn get_logs(&self, kind: &str, limit: Option<usize>) -> Value {
        let process = locked(&self.managed).get(kind).cloned();
        let lines = process.map(|process| locked(&process.log).lines.clone());
        let lines = lines.unwrap_or_default();
        // `slice(-0)` keeps every line.
        let limit = limit.filter(|limit| *limit > 0).unwrap_or(lines.len());
        let start = lines.len().saturating_sub(limit);
        json!({ "kind": kind, "lines": lines.get(start..) })
    }
}
