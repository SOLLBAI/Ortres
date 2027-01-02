//! The steps of `rust-acp-without-node-golden.ts`, over a registry on this machine.

use std::sync::atomic::AtomicUsize;

use axum::http::{StatusCode, Uri};
use pretty_assertions::{assert_eq, assert_ne};

use super::*;
use crate::provider::drivers::antigravity_driver::driver_tests::soon;

pub(crate) const GOLDEN: &str =
    include_str!("../../../../fixtures/golden/acp_without_node/node.json");

pub(crate) fn golden() -> Value {
    serde_json::from_str(GOLDEN).unwrap()
}

/// A temporary folder under the name that an installed binary gets.
pub(crate) struct Home {
    _folder: tempfile::TempDir,
    pub path: PathBuf,
}

impl Home {
    pub fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(folder.path()).unwrap();
        let path = ortres_fs::metadata::strip_verbatim(path.to_str().unwrap()).into();
        Self {
            _folder: folder,
            path,
        }
    }

    /// Something that can be found on a PATH, and that nothing starts.
    pub fn program(&self, name: &str) -> String {
        let bin = self.path.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let program = bin.join(name);
        fs::write(&program, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        program.to_str().unwrap().to_owned()
    }

    fn environment(&self) -> Environment {
        let bin = self.path.join("bin").to_str().unwrap().to_owned();
        HashMap::from([
            ("PATH".to_owned(), bin),
            ("MADE_UP".to_owned(), "given".to_owned()),
        ])
    }

    /// A catalog that reaches nothing and knows the made-up agents from an earlier run.
    pub fn offline_catalog(&self) -> Catalog {
        let golden = golden();
        let steps = golden["steps"].as_array().unwrap();
        let mut served = steps.iter().filter_map(|step| step["serve"].as_str());
        let index = served.find(|index| index.len() > 100).unwrap();
        let cached = self.path.join("caches/acp-registry");
        fs::create_dir_all(&cached).unwrap();
        fs::write(cached.join("registry.json"), index).unwrap();
        let nothing: OpenArchive = Arc::new(|_| std::future::ready(Err(())).boxed());
        Catalog::with_downloads(&self.path, "http://127.0.0.1:1/", None, nothing).unwrap()
    }
}

impl Catalog {
    /// `variables` as an agent that unpacks itself is resolved with them.
    pub(crate) fn unpacking_environment(&self, mut variables: Environment) -> Environment {
        self.set_temp_folder(&mut variables, &self.runtime_temp_dir)
            .unwrap();
        variables
    }
}

/// An agent that unpacks itself, started from a program of the user.
pub(crate) fn unpacking_agent(command: &str) -> Value {
    json!({ "agentId": "antigravity-acp", "commandPath": command, "authMethodId": "login" })
}

pub(crate) async fn until_gone(folder: &str) {
    soon(async {
        // Windows denies access to a folder that is being removed.
        while fs::exists(folder).unwrap_or(true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

struct Registry {
    index: Arc<Mutex<Option<String>>>,
    downloads: Arc<AtomicUsize>,
    catalog: Catalog,
}

impl Registry {
    async fn new(home: &Home, archive: &str) -> Self {
        let index = Arc::new(Mutex::new(None::<String>));
        let (served, archive) = (Arc::clone(&index), archive.to_owned());
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let body = match uri.path() {
                "/registry.json" => lock(&served).clone(),
                "/agent.bin" => Some(archive.clone()),
                _ => None,
            };
            async move {
                match body {
                    Some(body) => (StatusCode::OK, body),
                    None => (StatusCode::NOT_FOUND, String::new()),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        // The archives of an index have to come over HTTPS, which the server here does not speak.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (open, here) = (archives(Some(client.clone())), url.clone());
        let downloads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&downloads);
        let open_here: OpenArchive = Arc::new(move |archive| {
            counted.fetch_add(1, Ordering::SeqCst);
            open(archive.replace("https://registry.test", &here))
        });
        let registry_url = format!("{url}/registry.json");
        let catalog =
            Catalog::with_downloads(&home.path, &registry_url, Some(client), open_here).unwrap();
        Self {
            index,
            downloads,
            catalog,
        }
    }
}

/// `neutral` of the recorder.
fn neutral(value: Value, home: &str, catalog: &Catalog) -> Value {
    match value {
        Value::String(text) => {
            let slashes = if text.contains(home) {
                text.replace('\\', "/")
            } else {
                text
            };
            let platform = format!("{}-{}", catalog.platform, catalog.architecture);
            let target = format!("/{}/", catalog.platform_target.unwrap());
            let text = slashes
                .replace(&home.replace('\\', "/"), "{{home}}")
                .replace(&platform, "{{platform}}")
                .replace(&catalog.registry_url, "{{registry}}")
                .replace(&target, "/{{target}}/");
            match text.rsplit_once("/run-") {
                Some((root, _)) => json!(format!("{root}/{{{{run}}}}")),
                None => json!(text),
            }
        }
        Value::Array(items) => items
            .into_iter()
            .map(|item| neutral(item, home, catalog))
            .collect(),
        Value::Object(fields) => {
            let fields = fields.into_iter().map(|(name, item)| {
                let is_temp = matches!(name.as_str(), "TEMP" | "TMP" | "TMPDIR");
                let name = if is_temp { "{{temp}}".into() } else { name };
                (name, neutral(item, home, catalog))
            });
            Value::Object(fields.collect())
        }
        other => other,
    }
}

fn wire(answer: Outcome<Value>, home: &str, catalog: &Catalog) -> Value {
    let answer = answer.unwrap_or_else(
        |error| json!({ "error": { "reason": error.reason, "detail": error.detail } }),
    );
    neutral(answer, home, catalog)
}

#[tokio::test]
async fn makes_of_the_agents_what_node_does() {
    let golden = golden();
    let home = Home::new();
    for name in ["npm", "npm.exe", "tool.exe"] {
        home.program(name);
    }
    let environment = home.environment();
    let folder = home.path.to_str().unwrap();
    let registry = Registry::new(&home, golden["archive"].as_str().unwrap()).await;
    let catalog = &registry.catalog;
    for step in golden["steps"].as_array().unwrap() {
        if let Some(index) = step.get("serve") {
            *lock(&registry.index) = index.as_str().map(str::to_owned);
            continue;
        }
        let name = format!("{} {}", step["op"], step["step"]);
        if step["op"] == "uninstallable" {
            let settings = json!({ "providerInstances": step["providerInstances"] });
            let agent_id = step["agentId"].as_str().unwrap();
            let answer = catalog.may_uninstall(agent_id, &settings);
            assert_eq!(json!(answer), step["answer"], "{name}");
            continue;
        }
        let settings: AcpRegistrySettings =
            serde_json::from_value(step["settings"].clone()).unwrap();
        let answer = if step["op"] == "inspect" {
            let inspected = soon(catalog.inspect(&settings, &environment)).await;
            inspected.map(|inspected| json!(inspected))
        } else {
            let resolved = catalog.resolve_with_folder(&settings, "/work", &environment);
            soon(resolved).await.map(
                |(agent, _)| json!({ "distribution": agent.distribution, "spawn": agent.spawn }),
            )
        };
        assert_eq!(wire(answer, folder, catalog), step["answer"], "{name}");
    }
}

#[tokio::test]
async fn installs_once_for_all_that_start_an_agent_together() {
    let home = Home::new();
    let golden = golden();
    let registry = Registry::new(&home, golden["archive"].as_str().unwrap()).await;
    // Leaves the index in the cache, where the catalog of the registry finds it.
    drop(home.offline_catalog());
    let settings: AcpRegistrySettings =
        serde_json::from_value(json!({ "agentId": "alpha" })).unwrap();
    let environment = home.environment();
    let start = || {
        registry
            .catalog
            .resolve_with_folder(&settings, "/work", &environment)
    };
    let (one, other) = soon(async { tokio::join!(start(), start()) }).await;
    assert_eq!(one.unwrap().0, other.unwrap().0);
    assert_eq!(registry.downloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn keeps_a_prepared_binary_until_an_instance_uses_it() {
    let home = Home::new();
    let catalog = home.offline_catalog();
    let none = json!({});
    catalog.reserve_prepared_binary("alpha");
    assert!(!catalog.may_uninstall("alpha", &none));
    assert!(catalog.may_uninstall("cline", &none));
    let used = json!({ "providerInstances": {
        "lab": { "driver": "acpRegistry", "config": { "agentId": "alpha" } },
    } });
    assert!(!catalog.may_uninstall("alpha", &used));
    assert!(catalog.may_uninstall("alpha", &none));
}

#[tokio::test]
async fn resolves_a_local_command_under_the_home_directory() {
    let home = Home::new();
    let catalog = home.offline_catalog();
    let name = if cfg!(windows) { "dsh.exe" } else { "dsh" };
    let program = home.path.join(name);
    fs::write(&program, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut environment = home.environment();
    environment.insert("HOME".to_owned(), home.path.to_str().unwrap().to_owned());
    let settings: AcpRegistrySettings =
        serde_json::from_value(json!({ "source": "local", "commandPath": format!("~/{name}") }))
            .unwrap();
    let resolved = AcpRegistryCatalog::resolve(&catalog, &settings, "/work", &environment)
        .await
        .unwrap();
    assert_eq!(resolved.spawn.command, program.to_str().unwrap().to_owned());
}

#[tokio::test]
async fn removes_the_folder_of_an_agent_that_unpacks_itself() {
    let home = Home::new();
    let catalog = home.offline_catalog();
    let settings = unpacking_agent(&home.program("tool.exe"));
    let settings: AcpRegistrySettings = serde_json::from_value(settings).unwrap();
    let environment = home.environment();
    let agent = AcpRegistryCatalog::resolve(&catalog, &settings, "/work", &environment)
        .await
        .unwrap();
    let mut started = agent.spawn.env.clone().unwrap();
    let folder = catalog.own_temp_folder(&mut started).unwrap().unwrap();
    let name = if cfg!(windows) { "TEMP" } else { "TMPDIR" };
    let path = started[name].clone();
    assert_eq!(folder.path.to_str(), Some(path.as_str()));
    // Each start gets one of its own.
    let mut again = agent.spawn.env.unwrap();
    let other = catalog.own_temp_folder(&mut again).unwrap();
    assert_ne!(again[name], path);
    assert!(fs::exists(&path).unwrap());
    drop(folder);
    until_gone(&path).await;
    assert!(fs::exists(&again[name]).unwrap());
    // From a thread of a terminal, which is none of the runtime's.
    std::thread::spawn(move || drop(other)).join().unwrap();
    until_gone(&again[name]).await;
    let mut plain = home.environment();
    assert!(catalog.own_temp_folder(&mut plain).unwrap().is_none());
    assert_eq!(plain, home.environment());
}

#[tokio::test]
async fn sweeps_what_a_killed_server_left() {
    let home = Home::new();
    let catalog = home.offline_catalog();
    let left = catalog.runtime_temp_dir.join("run-old");
    fs::create_dir_all(&left).unwrap();
    catalog.sweep_temp_folders().await;
    assert!(!fs::exists(&catalog.runtime_temp_dir).unwrap());
    let parent = catalog.runtime_temp_dir.parent().unwrap();
    soon(async {
        while fs::read_dir(parent).unwrap().next().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}
