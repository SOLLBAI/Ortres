use std::fs;

use super::*;

const COMMANDS: &str = "/sbin/init\n";

fn install(root: &Path, version: &str, age: u64) -> PathBuf {
    let directory = root.join("tools/agent-device").join(version);
    fs::create_dir_all(&directory).unwrap();
    let marker = directory.join(".install-complete");
    fs::write(&marker, format!("{version}\n")).unwrap();
    let marker = fs::File::options().write(true).open(marker).unwrap();
    let completed = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 - age);
    marker.set_modified(completed).unwrap();
    directory
}

async fn prune(root: &Path, commands: Option<&str>) {
    let commands = commands.map(str::to_owned);
    let root = root.to_string_lossy();
    prune_local_device_tools(&root, "agent", async { commands })
        .await
        .unwrap();
}

fn lock_of(root: &Path) -> PathBuf {
    root.join("tools/.maintenance-lock")
}

#[tokio::test]
async fn keeps_the_needed_the_previous_and_the_running_installs() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let needed = install(root, AGENT_DEVICE_VERSION, 50);
    let previous = install(root, "0.9.0", 10);
    let running = install(root, "0.8.0", 20);
    let old = install(root, "0.7.0", 30);
    let unfinished = install(root, "0.6.0", 40);
    fs::write(unfinished.join(".install-complete"), "").unwrap();
    let other = install(root, "notes", 60);
    let separator = std::path::MAIN_SEPARATOR;
    let commands = format!("node {}{separator}entry.mjs", running.display());

    prune(root, None).await;
    prune(root, Some("")).await;
    assert!(old.exists());
    prune(root, Some(&commands)).await;
    assert!(!old.exists());
    for kept in [&needed, &previous, &running, &unfinished, &other] {
        assert!(kept.exists(), "{}", kept.display());
    }
    let left = fs::read_dir(root.join("tools")).unwrap().count();
    assert_eq!(left, 1, "only the tool's folder");
}

#[tokio::test]
async fn removes_nothing_until_the_needed_install_completed() {
    let directory = tempfile::tempdir().unwrap();
    let installs = ["0.7.0", "0.8.0"].map(|version| install(directory.path(), version, 1));
    prune(directory.path(), Some(COMMANDS)).await;
    assert!(installs.iter().all(|install| install.exists()));
}

#[test]
fn installs_of_one_time_go_by_their_numbers() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    install(root, AGENT_DEVICE_VERSION, 1);
    let old = install(root, "0.9.0", 5);
    install(root, "0.10.0", 5);
    let parent = root.join("tools/agent-device");
    assert_eq!(outdated(&parent, AGENT_DEVICE_VERSION, COMMANDS), [old]);
}

/// The id of a program that has run and was waited for.
fn ended_process() -> u32 {
    let mut program = if cfg!(windows) {
        let mut program = std::process::Command::new("cmd.exe");
        program.args(["/C", "exit"]);
        program
    } else {
        std::process::Command::new("true")
    };
    let mut child = program.spawn().unwrap();
    child.wait().unwrap();
    child.id()
}

#[cfg(windows)]
#[test]
fn a_running_install_counts_however_its_path_is_spelled() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    install(root, AGENT_DEVICE_VERSION, 1);
    install(root, "0.9.0", 5);
    let running = install(root, "0.8.0", 6);
    let parent = root.join("tools/agent-device");
    let spelled = running.display().to_string().replace('\\', "/");
    for path in [spelled.to_uppercase(), spelled] {
        let commands = format!("node {path}/entry.mjs");
        assert!(outdated(&parent, AGENT_DEVICE_VERSION, &commands).is_empty());
    }
}

#[tokio::test]
async fn takes_the_lock_of_a_process_that_ended() {
    let directory = tempfile::tempdir().unwrap();
    let lock = lock_of(directory.path());
    fs::create_dir_all(&lock).unwrap();
    let ended = ended_process();
    fs::write(lock.join("dead.json"), json!({ "pid": ended }).to_string()).unwrap();
    prune(directory.path(), Some(COMMANDS)).await;
    assert!(!lock.exists());
}

#[test]
fn leaves_the_lock_of_a_live_or_unknown_owner() {
    let directory = tempfile::tempdir().unwrap();
    let lock = lock_of(directory.path());
    fs::create_dir_all(&lock).unwrap();
    let owner = lock.join("owner.json");
    for text in [
        json!({ "pid": std::process::id() }).to_string(),
        "{".to_owned(),
    ] {
        fs::write(&owner, text).unwrap();
        remove_dead_owner(&lock).unwrap();
        remove_empty_lock(&lock).unwrap();
        assert!(owner.exists());
    }
}

#[test]
fn reads_only_versions_as_installs() {
    assert_eq!(version_parts("1.20.3"), Some(([1, 20, 3], "")));
    assert_eq!(
        version_parts("1.2.3-beta-1.x"),
        Some(([1, 2, 3], "beta-1.x"))
    );
    for name in [
        "1.2",
        "1.2.3.4",
        "1..3",
        "+1.2.3",
        "1.2.3-",
        "1.2.3-a_b",
        "a.b.c",
    ] {
        assert_eq!(version_parts(name), None, "{name}");
    }
}
