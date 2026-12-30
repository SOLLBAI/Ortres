//! In homes of its own, with the made-up service manager of `plan_for_unit::harness`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::cloud::boot_service::plan_for_unit::harness::{Harness, exists};
use crate::cloud::boot_service::takeover::System;
use crate::cloud::published_archive::posix_launcher_script;
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};
use crate::server_ownership::hold_server_ownership_lock;

#[derive(Default)]
struct Kept(Mutex<Vec<PathBuf>>);

impl System for Kept {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        panic!("ran {}", input.command);
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        panic!("asked {origin}");
    }

    fn remove_later(&self, folder: &Path) -> Result<(), String> {
        self.0.lock().unwrap().push(folder.to_owned());
        Ok(())
    }
}

/// The platform of the made-up machine is the one that the launchers are looked for on.
const PLATFORM: &str = if cfg!(windows) { "win32" } else { "linux" };
const LAUNCHER: &str = if cfg!(windows) { "t3.cmd" } else { "t3" };

struct Install {
    harness: Harness,
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows removes a folder later")
    )]
    system: Arc<Kept>,
    machine: Machine,
    host: Host,
    home: Home,
    launcher: String,
}

fn launcher_text(program: &str) -> String {
    if cfg!(windows) {
        format!("@echo off\r\n\"{program}\" %*")
    } else {
        posix_launcher_script(program)
    }
}

impl Install {
    /// With a service, a launcher that is recorded, and a thread to keep.
    async fn new() -> Self {
        let harness = Harness::on(PLATFORM);
        let service = harness.service().await;
        service.installed().await;
        harness.clear_commands();
        let user = Path::new(&harness.home).join("user");
        std::fs::create_dir(&user).unwrap();
        let launcher = user.join(LAUNCHER).to_string_lossy().into_owned();
        std::fs::write(&launcher, launcher_text(&harness.runtime.entry_path)).unwrap();
        let home = Home::at(Path::new(&harness.base_dir));
        let recorded = home.base_dir.join("runtime").join("launchers");
        std::fs::write(recorded, format!("{launcher}\n")).unwrap();
        std::fs::create_dir_all(&home.state_dir).unwrap();
        std::fs::write(home.state_dir.join("kept"), "").unwrap();
        let system = Arc::new(Kept::default());
        Self {
            machine: Machine {
                service,
                system: system.clone(),
                program: user.join("ortresd"),
                signs_in: true,
            },
            host: Host::new(Vec::new(), harness.home.clone(), user),
            system,
            harness,
            home,
            launcher,
        }
    }

    async fn plan(&self) -> Result<Plan, Failure> {
        plan(&self.host, &self.home, &self.machine, None).await
    }

    /// With `--all`, on a platform whose places are all in the user's folder.
    async fn plan_all(&self) -> Result<Plan, Failure> {
        plan(&self.host, &self.home, &self.machine, Some(PLATFORM)).await
    }

    /// Makes a file in the user's folder, and says where.
    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = Path::new(&self.host.home_directory).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    async fn remove(&self, plan: &Plan) -> (Result<(), Failure>, Vec<String>) {
        let mut said = Vec::new();
        let removed = remove(plan, &self.home, &self.machine, &mut |line| said.push(line)).await;
        (removed, said)
    }

    fn runtime(&self) -> PathBuf {
        self.home.base_dir.join("runtime")
    }
}

#[tokio::test]
async fn removes_what_it_named_and_keeps_the_rest() {
    let install = Install::new().await;
    let plan = install.plan().await.unwrap();
    let runtime = install.runtime();
    assert_eq!(
        plan,
        Plan {
            service: true,
            other_home: None,
            launchers: vec![install.launcher.clone()],
            runtime: Some(runtime.clone()),
            complete: None,
        }
    );
    let (launcher, shown) = (&install.launcher, runtime.display());
    assert_eq!(
        plan.text(&install.home),
        format!(
            "This will remove:\n  the background service (stopping it first)\n  the launcher at {launcher}\n  every downloaded version under {shown}\nYour projects, threads, and settings under {} are kept. Pass --all to remove Ortres completely, including user data, caches, preferences, and the desktop app.",
            install.home.state_dir.display()
        )
    );
    let (removed, said) = install.remove(&plan).await;
    assert_eq!(removed, Ok(()));
    let expected = [
        "Removed the background service.".to_owned(),
        format!("Removed {launcher}."),
        format!("Removed {shown}."),
    ];
    assert_eq!(said, expected);
    assert!(!exists(launcher) && !runtime.exists());
    assert!(install.home.state_dir.join("kept").exists());
    assert!(install.plan().await.unwrap().is_empty());
}

#[tokio::test]
async fn deletes_nothing_while_a_server_owns_the_home() {
    let install = Install::new().await;
    let plan = install.plan().await.unwrap();
    let state = serde_json::json!({
        "version": 1,
        "pid": std::process::id(),
        "port": 3773,
        "origin": "http://127.0.0.1:3773",
        "startedAt": "2026-01-01T00:00:00.000Z",
    });
    std::fs::write(install.home.runtime_state(), state.to_string()).unwrap();
    let _held = hold_server_ownership_lock(&install.home.runtime_state()).unwrap();
    let (removed, said) = install.remove(&plan).await;
    let Failure(error) = removed.unwrap_err();
    let named = format!(
        "The Ortres server at http://127.0.0.1:3773 (pid {}) uses ",
        std::process::id()
    );
    assert!(error.starts_with(&named), "{error}");
    assert!(error.ends_with(" Nothing was removed."), "{error}");
    assert_eq!(said, Vec::<String>::new());
    assert!(exists(&install.launcher) && install.runtime().exists());
    assert_eq!(install.plan().await.unwrap(), plan);
}

#[tokio::test]
async fn leaves_a_launcher_that_changed_hands() {
    let install = Install::new().await;
    let plan = install.plan().await.unwrap();
    let other = Path::new(&install.harness.home).join("elsewhere");
    std::fs::write(&install.launcher, launcher_text(&other.to_string_lossy())).unwrap();
    let (removed, said) = install.remove(&plan).await;
    assert_eq!(removed, Ok(()));
    let left = format!(
        "Left {}: it no longer runs this installation.",
        install.launcher
    );
    assert_eq!(said[1], left);
    assert!(exists(&install.launcher));
}

#[tokio::test]
async fn refuses_inside_the_service_it_would_remove() {
    let mut install = Install::new().await;
    let plan = install.plan().await.unwrap();
    install.machine.service = install.harness.inside("1.2.3").await;
    let (removed, _) = install.remove(&plan).await;
    let Failure(error) = removed.unwrap_err();
    assert!(error.starts_with("This session runs inside"), "{error}");
    assert!(install.runtime().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn follows_no_link_out_of_the_home() {
    use std::os::unix::fs::symlink;

    let install = Install::new().await;
    let outside = Path::new(&install.harness.home).join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("mine"), "").unwrap();
    symlink(&outside, install.runtime().join("versions").join("9.9.9")).unwrap();
    let plan = install.plan().await.unwrap();
    assert_eq!(install.remove(&plan).await.0, Ok(()));
    assert!(!install.runtime().exists());
    assert!(outside.join("mine").exists());

    symlink(&outside, install.runtime()).unwrap();
    assert!(install.plan().await.is_err());
    let (removed, _) = install.remove(&plan).await;
    assert!(removed.is_err());
    assert!(outside.join("mine").exists());
}

/// Windows refuses to delete a program that runs.
#[cfg(windows)]
#[tokio::test]
async fn leaves_its_own_folder_to_be_removed_once_it_has_ended() {
    let mut install = Install::new().await;
    install.machine.program = PathBuf::from(&install.harness.runtime.entry_path);
    let plan = install.plan().await.unwrap();
    let (removed, said) = install.remove(&plan).await;
    assert_eq!(removed, Ok(()));
    let runtime = install.runtime();
    let later = format!("{} will be removed once the CLI exits.", runtime.display());
    assert_eq!(said.last(), Some(&later));
    assert_eq!(*install.system.0.lock().unwrap(), [runtime]);
}

#[test]
fn goes_on_only_after_a_yes() {
    let cases = [
        ("y\n", true),
        (" YES \n", true),
        ("\n", false),
        ("", false),
        ("no\n", false),
        ("yep\n", false),
    ];
    for (answer, expected) in cases {
        let mut shown = Vec::new();
        let question = "Remove Ortres from this machine?";
        let confirmed = is_confirmed(question, &mut answer.as_bytes(), &mut shown).unwrap();
        assert_eq!(confirmed, expected, "{answer:?}");
        assert_eq!(shown, b"Remove Ortres from this machine? [y/N] ");
    }
}

const SHIM: &str = "# Written by Ortres: runs the desktop app's bundled t3 CLI.\n";
const PROFILE: &str = if cfg!(windows) {
    "AppData/Roaming/t3code-v2"
} else {
    ".config/t3code-v2"
};
const CACHE: &str = if cfg!(windows) {
    "AppData/Local/m3code-updater"
} else {
    ".cache/m3code"
};

#[tokio::test]
async fn removes_the_home_and_the_desktop_app_with_all() {
    let install = Install::new().await;
    let shim = install.write(&format!(".local/bin/{LAUNCHER}"), SHIM);
    install.write(&format!("{PROFILE}/Preferences"), "{}");
    install.write(&format!("{CACHE}/cache.bin"), "cache");
    let kept = install.write("keep-me.txt", "mine");
    let plan = install.plan_all().await.unwrap();
    let complete = plan.complete.as_ref().unwrap();
    assert_eq!(complete.base_dir.as_ref(), Some(&install.home.base_dir));
    assert_eq!(complete.desktop_shims, std::slice::from_ref(&shim));
    let user = Path::new(&install.host.home_directory);
    let expected = [PROFILE, CACHE].map(|path| user.join(path));
    // On Windows the folder of the install itself is one of them.
    let own = user.join("AppData").join("Local").join("Ortres");
    let others = complete.others.iter().filter(|other| **other != own);
    assert_eq!(
        others.collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    let text = plan.text(&install.home);
    let data = format!(
        "  all Ortres data, settings, and versions under {}\n",
        install.home.base_dir.display()
    );
    assert!(text.contains(&data), "{text}");
    assert!(!text.contains("are kept"), "{text}");

    let (removed, said) = install.remove(&plan).await;
    assert_eq!(removed, Ok(()));
    let last = format!("Removed {}.", install.home.base_dir.display());
    assert_eq!(said.last(), Some(&last));
    assert!(!install.home.base_dir.exists());
    assert!(!exists(&install.launcher) && !shim.exists());
    assert!(!expected[0].exists() && !expected[1].exists());
    assert!(kept.exists());

    assert!(install.plan_all().await.unwrap().is_empty());
}

#[tokio::test]
async fn keeps_all_data_while_a_server_owns_the_home() {
    let install = Install::new().await;
    let profile = install.write(&format!("{PROFILE}/Preferences"), "{}");
    let plan = install.plan_all().await.unwrap();
    let _held = hold_server_ownership_lock(&install.home.runtime_state()).unwrap();
    let (removed, said) = install.remove(&plan).await;
    let Failure(error) = removed.unwrap_err();
    assert!(error.ends_with(" Nothing was removed."), "{error}");
    assert_eq!(said, Vec::<String>::new());
    assert!(profile.exists() && install.home.state_dir.join("kept").exists());
}

#[tokio::test]
async fn makes_no_home_to_remove_the_rest() {
    let mut install = Install::new().await;
    install.write(&format!("{PROFILE}/Preferences"), "{}");
    install.home = Home::at(&Path::new(&install.harness.home).join("missing"));
    let plan = Plan {
        service: false,
        launchers: Vec::new(),
        ..install.plan_all().await.unwrap()
    };
    assert_eq!(install.remove(&plan).await.0, Ok(()));
    assert!(!install.home.base_dir.exists());
    assert!(
        !Path::new(&install.host.home_directory)
            .join(PROFILE)
            .exists()
    );
}

#[tokio::test]
async fn refuses_to_delete_a_folder_that_is_no_home_of_its_own() {
    let mut install = Install::new().await;
    let kept = install.write("documents/mine", "");
    let user = PathBuf::from(&install.host.home_directory);
    std::fs::create_dir(user.join("userdata")).unwrap();
    for (folder, reason) in [
        (user.clone(), "holds your home folder"),
        (user.join("documents"), "does not look like a T3 home"),
    ] {
        install.home = Home::at(&folder);
        let Failure(error) = install.plan_all().await.unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    assert!(kept.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn deletes_a_link_and_not_what_it_leads_to() {
    use std::os::unix::fs::symlink;

    let install = Install::new().await;
    let mine = install.write("mine/file", "");
    let user = Path::new(&install.host.home_directory);
    std::fs::create_dir_all(user.join(".config")).unwrap();
    symlink(user.join("mine"), user.join(PROFILE)).unwrap();
    let plan = install.plan_all().await.unwrap();
    assert_eq!(install.remove(&plan).await.0, Ok(()));
    assert!(std::fs::symlink_metadata(user.join(PROFILE)).is_err());
    assert!(mine.exists());
}
