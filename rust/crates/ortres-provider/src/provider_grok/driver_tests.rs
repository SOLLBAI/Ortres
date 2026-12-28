use std::sync::{Mutex, PoisonError};

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireScript, answer, outbound, run_whole_turn, whole_turn_frames,
};
use crate::provider_core::server_driver_snapshot_test_support::{
    acp_services, create_input, recorded, recording_spawner, snapshot_services,
};
use crate::provider_core::server_maintenance::{
    ProviderMaintenanceCapabilities, ProviderMaintenanceCommandAction,
};
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::testing::FakeServices;
use crate::provider_core::server_snapshot::ManagedServerProvider;

fn driver_env(maintenance: FakeServices) -> GrokDriverEnv {
    let (spawn, _) = recording_spawner(|launch| panic!("unexpected {launch:?}"));
    let mut snapshot = snapshot_services(spawn);
    snapshot.maintenance = Arc::new(maintenance);
    GrokDriverEnv {
        adapter: acp_services("/test-home"),
        snapshot,
        continuation_requests: Arc::new(|_| std::future::ready(()).boxed()),
        log_warning: Arc::new(|message, _| panic!("{message}")),
    }
}

/// `GrokDriver.create` of a disabled instance, then `snapshot.resolveMaintenance()`.
async fn maintenance_of(
    binary_path: &str,
    environment: Vec<Value>,
    services: FakeServices,
) -> ProviderMaintenanceCapabilities {
    let input = ProviderDriverCreateInput {
        enabled: false,
        environment,
        ..create_input(
            "grok",
            GrokSettings {
                binary_path: binary_path.to_owned(),
                ..GrokSettings::default()
            },
        )
    };
    let (_, snapshot) = create_grok_provider_instance(input, driver_env(services))
        .await
        .unwrap();
    snapshot.resolve_maintenance(false).await
}

/// A machine with `executables`, on which `binary_path` can be run.
fn machine(binary_path: &str, executables: &[&str]) -> FakeServices {
    let mut services = FakeServices::new("linux");
    services
        .commands
        .insert(binary_path.to_owned(), binary_path.to_owned());
    for executable in executables {
        services
            .files
            .insert((*executable).to_owned(), "#!/bin/sh\n".to_owned());
    }
    services
}

struct HomebrewCase {
    binary: &'static str,
    reported_prefix: &'static str,
    brew_args: Vec<Vec<String>>,
}

type Spawned = Arc<Mutex<Vec<Vec<String>>>>;

fn spawned(calls: &Spawned) -> Vec<Vec<String>> {
    calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// `path.join` of the keg's prefix, as the host writes it.
const BREW: &str = if cfg!(windows) {
    r"\prefix\bin\brew"
} else {
    "/prefix/bin/brew"
};

fn brew(args: &[&str]) -> Vec<String> {
    std::iter::once(BREW)
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

async fn homebrew_maintenance(case: &HomebrewCase) -> (ProviderMaintenanceCapabilities, Spawned) {
    let mut services = machine(case.binary, &[case.binary, "/prefix/bin/brew"]);
    let reported_prefix = case.reported_prefix;
    services.on_spawn = Box::new(move |_, args| {
        let stdout = if args[0] == "--prefix" {
            format!("{reported_prefix}\n")
        } else {
            json!({ "casks": [{ "version": "1.2.4,789" }] }).to_string()
        };
        (stdout, 0)
    });
    let calls = Arc::clone(&services.spawned);
    let capabilities = maintenance_of(case.binary, Vec::new(), services).await;
    assert_eq!(spawned(&calls), case.brew_args);
    (capabilities, calls)
}

fn update_env(update: &ProviderMaintenanceCommandAction) -> &HashMap<String, String> {
    update.env.as_ref().unwrap()
}

// driver.test.ts:84 "upgrades a Homebrew grok-build cask through brew"
#[tokio::test]
async fn upgrades_a_homebrew_grok_build_cask_through_brew() {
    let (capabilities, calls) = homebrew_maintenance(&HomebrewCase {
        binary: "/prefix/Caskroom/grok-build/1.2.3,456/grok",
        reported_prefix: "/prefix",
        brew_args: vec![brew(&["--prefix"])],
    })
    .await;
    let update = capabilities.update.unwrap();
    assert_eq!(update.command, "brew upgrade --cask grok-build");
    assert_eq!(update.executable, BREW);
    assert_eq!(update.args, ["upgrade", "--cask", "grok-build"]);
    assert_eq!(update.lock_key, "homebrew");
    let lookup = capabilities.lookup_latest_version.unwrap();
    assert_eq!(lookup().await.as_deref(), Some("1.2.4"));
    assert_eq!(
        spawned(&calls),
        [
            brew(&["--prefix"]),
            brew(&["info", "--json=v2", "grok-build"])
        ]
    );
}

// driver.test.ts:98 "stays manual-only for a cask another brew prefix owns"
#[tokio::test]
async fn stays_manual_only_for_a_cask_another_brew_prefix_owns() {
    let (capabilities, _) = homebrew_maintenance(&HomebrewCase {
        binary: "/prefix/Caskroom/grok-build/1.2.3/grok",
        reported_prefix: "/opt/homebrew",
        brew_args: vec![brew(&["--prefix"])],
    })
    .await;
    assert!(capabilities.update.is_none());
}

// driver.test.ts:107 "keeps grok update for an npm global inside a Homebrew node keg"
#[tokio::test]
async fn keeps_grok_update_for_an_npm_global_inside_a_homebrew_node_keg() {
    let binary = "/prefix/Cellar/node/22/lib/node_modules/@xai-official/grok/bin/grok";
    let (capabilities, _) = homebrew_maintenance(&HomebrewCase {
        binary,
        reported_prefix: "/prefix",
        brew_args: Vec::new(),
    })
    .await;
    let update = capabilities.update.unwrap();
    assert_eq!(update.executable, binary);
    assert_eq!(update.args, ["update"]);
    assert_eq!(update.lock_key, "grok");
    let env = update_env(&update);
    assert_eq!(env["npm_config_allow_scripts"], "@xai-official/grok");
    assert_eq!(env.get("GROK_HOME"), None);
}

/// `target` is where `bin/grok` links; `None` is a copied binary.
async fn script_install(target: Option<&str>, downloads: bool, owner: &str) {
    let binary = "/home/me/.grok/bin/grok";
    let real = target.unwrap_or(binary);
    let mut executables = vec![real];
    if downloads {
        executables.push("/home/me/.grok/downloads");
    }
    let mut services = machine(binary, &executables);
    services.links.insert(binary.to_owned(), real.to_owned());
    let environment =
        vec![json!({ "name": "GROK_HOME", "value": "/home/me/.grok-hub", "sensitive": false })];
    let capabilities = maintenance_of(binary, environment, services).await;
    let update = capabilities.update.unwrap();
    assert_eq!(update.executable, binary);
    assert_eq!(update.args, ["update"]);
    assert_eq!(
        update_env(&update)["GROK_HOME"],
        format!("/home/me/{owner}")
    );
}

// driver.test.ts:208, the five `scriptInstallCases`
#[tokio::test]
async fn runs_grok_update_with_the_home_of_a_versioned_binary() {
    script_install(Some("/home/me/.grok/bin/grok-1.0.77"), false, ".grok").await;
}

#[tokio::test]
async fn runs_grok_update_with_the_home_of_a_downloaded_binary() {
    let target = "/home/me/.grok/downloads/grok-linux-x86_64";
    script_install(Some(target), true, ".grok").await;
}

#[tokio::test]
async fn runs_grok_update_with_the_home_of_a_versioned_download() {
    let target = "/home/me/.grok/downloads/grok-1.0.88-linux-x86_64";
    script_install(Some(target), true, ".grok").await;
}

#[tokio::test]
async fn runs_grok_update_with_the_home_of_a_copy_beside_downloads() {
    script_install(None, true, ".grok").await;
}

#[tokio::test]
async fn keeps_the_instance_grok_home_for_a_bare_copy() {
    script_install(None, false, ".grok-hub").await;
}

// driver.test.ts:258 "keeps a script install off the npm updater under npx"
#[tokio::test]
async fn keeps_a_script_install_off_the_npm_updater_under_npx() {
    let binary = "/home/me/.grok/bin/grok";
    let downloaded = "/home/me/.grok/downloads/grok-linux-x86_64";
    let mut services = machine(binary, &[downloaded]);
    services
        .links
        .insert(binary.to_owned(), downloaded.to_owned());
    let environment = vec![json!({
        "name": "npm_config_user_agent",
        "value": "npm/11.6.2 node/v24.11.0 linux x64 workspaces/false",
        "sensitive": false,
    })];
    let update = maintenance_of(binary, environment, services)
        .await
        .update
        .unwrap();
    assert_eq!(update_env(&update).get("npm_config_user_agent"), None);
    assert_eq!(update.unset_env, ["npm_config_user_agent"]);
}

// driver.test.ts:307 "stays manual-only when the configured executable does not exist"
#[tokio::test]
async fn stays_manual_only_when_the_configured_executable_does_not_exist() {
    let services = FakeServices::new("linux");
    let capabilities = maintenance_of("/tmp/t3-grok-missing/grok", Vec::new(), services).await;
    assert!(capabilities.update.is_none());
    assert_eq!(capabilities.package_name.as_deref(), Some(GROK_NPM_PACKAGE));
}

#[tokio::test]
async fn keeps_nix_store_installs_manual() {
    let binary = "/nix/store/abc-grok/bin/grok";
    let capabilities = maintenance_of(binary, Vec::new(), machine(binary, &[binary])).await;
    assert!(capabilities.update.is_none());
}

#[tokio::test]
async fn keeps_the_machine_snapshot_for_every_folder_while_disabled() {
    let driver = grok_driver(driver_env(FakeServices::new("linux")), Box::new(()));
    assert_eq!(driver.metadata.display_name, "Grok");
    let input = ProviderDriverCreateInput {
        enabled: false,
        ..create_input("grok", GrokSettings::default())
    };
    let instance = (driver.create)(input).await.unwrap();
    assert_eq!(instance.snapshot["status"], "disabled");
    assert_eq!(instance.snapshot["displayName"], "Grok");
    assert_eq!(instance.orchestration_adapter.driver(), DRIVER_KIND);
    let workspace = (instance.snapshot_for_cwd.unwrap())("/work").await.unwrap();
    assert_eq!(workspace, instance.snapshot);
}

#[tokio::test]
async fn adds_the_skills_of_a_folder_to_the_machine_snapshot() {
    let (spawn, launches) = recording_spawner(|_| {
        let skills = json!([{ "name": "review", "source": { "path": "/work/.grok/review" } }]);
        (json!({ "skills": skills }).to_string(), 0)
    });
    let mut env = driver_env(FakeServices::new("linux"));
    env.snapshot.commands.spawn_and_collect = spawn;
    let (instance, _) =
        create_grok_provider_instance(create_input("grok", GrokSettings::default()), env)
            .await
            .unwrap();
    let workspace = (instance.snapshot_for_cwd.unwrap())("/work").await.unwrap();
    assert_eq!(workspace["skills"][0]["name"], "review");
    assert_eq!(recorded(&launches)[0].cwd.as_deref(), Some("/work"));
}

#[tokio::test]
async fn reports_a_failed_skill_probe_with_its_folder() {
    let (spawn, _) = recording_spawner(|_| (String::new(), 3));
    let mut env = driver_env(FakeServices::new("linux"));
    env.snapshot.commands.spawn_and_collect = spawn;
    let (instance, _) =
        create_grok_provider_instance(create_input("grok", GrokSettings::default()), env)
            .await
            .unwrap();
    let error = (instance.snapshot_for_cwd.unwrap())("/work")
        .await
        .unwrap_err();
    assert_eq!(error.detail, "Failed to discover Grok skills for '/work'");
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_the_instance() {
    let mut frames = vec![
        outbound("initialize", json!("<any>")),
        answer(
            "initialize",
            json!({ "protocolVersion": 1, "agentCapabilities": { "loadSession": true } }),
        ),
        outbound("session/new", json!("<any>")),
        answer(
            "session/new",
            json!({
                "sessionId": "session-1",
                "models": {
                    "currentModelId": "grok-build",
                    "availableModels": [{ "modelId": "grok-build", "name": "Grok Build" }],
                },
            }),
        ),
    ];
    let limited =
        json!({ "code": -32003, "message": "Grok usage limit reached. Try again later." });
    frames.extend(whole_turn_frames("session-1", &limited));
    let script = WireScript::new(frames);
    let launches = Arc::new(Mutex::new(Vec::new()));
    let mut env = driver_env(FakeServices::new("linux"));
    env.adapter.session_runtime = {
        let (launches, layer) = (Arc::clone(&launches), script.layer());
        Arc::new(move |options| {
            launches.lock().unwrap().push(options.spawn.clone());
            layer(options)
        })
    };
    let input = ProviderDriverCreateInput {
        enabled: false,
        environment: vec![json!({ "name": "GROK_HOME", "value": "/own", "sensitive": false })],
        ..create_input(
            "instance",
            GrokSettings {
                binary_path: "/opt/grok".to_owned(),
                ..GrokSettings::default()
            },
        )
    };
    let (instance, _snapshot) = create_grok_provider_instance(input, env).await.unwrap();
    let adapter = &*instance.orchestration_adapter;
    let failure = run_whole_turn(adapter, &script, "grok-build").await;
    assert_eq!(failure["class"], "usage_limit");
    assert_eq!(
        failure["message"],
        "Grok usage limit reached. Try again later."
    );
    let launches = launches.lock().unwrap();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].command, "/opt/grok");
    assert_eq!(launches[0].env.as_ref().unwrap()["GROK_HOME"], "/own");
}
