//! In folders of its own. Nothing here asks this system for a service or for `sudo`.

use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::process_runner::{ProcessRunError, ProcessRunOutput};

const UNIT_PATH: &str = "/home/theo/.config/systemd/user/ortres.service";
const DEBIAN: &str = "Id=tailscaled.service\nLoadState=loaded\n\nId=ssh.service\nLoadState=loaded\n\nId=ssh.service\nLoadState=loaded\n";
const FEDORA: &str = "Id=tailscaled.service\nLoadState=not-found\n\nId=ssh.service\nLoadState=not-found\n\nId=sshd.service\nLoadState=loaded\n";

/// Every program ends well and prints this.
struct Printing(String);

impl System for Printing {
    fn run(
        &self,
        _: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        let output = ProcessRunOutput {
            stdout: self.0.clone(),
            stderr: String::new(),
            code: Some(0),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        };
        Box::pin(std::future::ready(Ok(output)))
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        panic!("asked {origin}");
    }

    fn remove_later(&self, folder: &Path) -> Result<(), String> {
        panic!("removed {}", folder.display());
    }
}

struct Machine {
    folder: tempfile::TempDir,
    protector: Protector,
}

impl Machine {
    fn new(printed: &str, as_root: AsRoot) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path();
        let protector = Protector {
            system: Arc::new(Printing(printed.to_owned())),
            as_root,
            cgroups: path.join("cgroup"),
            processes: path.join("proc"),
            system_unit_dir: with_slashes(&path.join("system")),
            restart_command: "t3 service restart".to_owned(),
        };
        Self { folder, protector }
    }

    fn unit_path(&self) -> String {
        let config = self.folder.path().join("config");
        format!("{}/systemd/user/ortres.service", with_slashes(&config))
    }

    fn plan(&self) -> Plan {
        let unit_path = self.unit_path();
        let system = &self.protector.system_unit_dir;
        plan(1000, folder_of(&unit_path), &[], system)
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.folder.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
}

fn with_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Whether the manager's default is there, and how many drop-ins of the user.
fn present(plan: &Plan) -> (bool, usize) {
    let user = plan.user.iter().filter(|drop_in| exists(drop_in));
    (exists(&plan.manager_defaults), user.count())
}

#[test]
fn finds_remote_access_services() {
    assert_eq!(
        loaded_remote_access_units(DEBIAN),
        ["tailscaled.service", "ssh.service"]
    );
    assert_eq!(loaded_remote_access_units(FEDORA), ["sshd.service"]);
}

#[test]
fn plans_what_every_cgroup_above_the_server_needs() {
    let plan = plan(
        1000,
        folder_of(UNIT_PATH),
        &["ssh.service"],
        SYSTEM_UNIT_DIR,
    );
    let system: Vec<_> = plan.system.iter().collect();
    assert_eq!(
        listed(&system),
        "  /etc/systemd/system/user.slice.d/90-ortres-protect.conf: MemoryLow=2G
  /etc/systemd/system/user-1000.slice.d/90-ortres-protect.conf: MemoryLow=2G
  /etc/systemd/system/user@1000.service.d/90-ortres-protect.conf: MemoryLow=2G OOMScoreAdjust=-900
  /etc/systemd/system/system.slice.d/90-ortres-protect.conf: MemoryLow=512M
  /etc/systemd/system/ssh.service.d/90-ortres-protect.conf: MemoryLow=256M OOMScoreAdjust=-900"
    );
    assert_eq!(
        plan.manager_defaults.path,
        "/home/theo/.config/systemd/user.conf.d/90-ortres-protect.conf"
    );
    assert_eq!(plan.oom_units, ["user@1000.service", "ssh.service"]);
    assert_eq!(
        plan.system[2].contents,
        "[Service]\nMemoryLow=2G\nOOMScoreAdjust=-900\n"
    );
}

#[tokio::test]
async fn lowers_no_score_before_the_default_of_the_manager_is_in_place() {
    let answers = Arc::new(Mutex::new(vec![0, 0, 1, 1]));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let looks_at = Arc::new(Mutex::new(None::<Plan>));
    let as_root: AsRoot = Box::new({
        let (answers, seen) = (Arc::clone(&answers), Arc::clone(&seen));
        let looks_at = Arc::clone(&looks_at);
        move |_: &str| {
            let plan = looks_at.lock().unwrap();
            let plan = plan.as_ref().unwrap();
            let mut answers = answers.lock().unwrap();
            // The second time it fails after it lowered the manager.
            if answers.len() == 3 {
                write_drop_ins(&[&plan.system[2]]).unwrap();
            }
            seen.lock().unwrap().push(present(plan));
            Ok(answers.pop())
        }
    });
    let machine = Machine::new("", as_root);
    let plan = machine.plan();
    *looks_at.lock().unwrap() = Some(plan.clone());
    let protector = &machine.protector;

    let refused = protector.apply(&plan).await;
    let text = "Could not change the system's service settings (exit code 1).";
    assert_eq!(refused, Err(Failure(text.to_owned())));
    assert_eq!(present(&plan), (false, 0));

    protector.apply(&plan).await.unwrap_err();
    assert_eq!(present(&plan), (true, 0));
    remove_drop_ins(&[&plan.manager_defaults, &plan.system[2]]).unwrap();

    protector.apply(&plan).await.unwrap();
    assert_eq!(present(&plan), (true, 3));

    protector.remove(&plan).await.unwrap();
    assert_eq!(present(&plan), (false, 0));
    assert_eq!(*seen.lock().unwrap(), vec![(true, 0); 4]);
}

#[tokio::test]
async fn protect_and_undo_name_the_restart_hint_for_the_same_home() {
    let machine = Machine::new(DEBIAN, Box::new(|_| Ok(Some(0))));
    let unit_path = machine.unit_path();
    let protector = machine
        .protector
        .with_restart("t3 service restart --base-dir /tmp/other".to_owned());
    let mut said = Vec::new();
    let mut confirm = |_: &str| Ok(true);
    let mut say = |line: &str| said.push(line.to_owned());
    protector
        .protect(1000, &unit_path, false, &mut say, &mut confirm)
        .await
        .unwrap();
    assert!(
        said.last()
            .unwrap()
            .contains("`t3 service restart --base-dir /tmp/other`"),
        "{said:?}"
    );
    assert!(
        said.last()
            .unwrap()
            .contains("Undo with `t3 service protect --undo`"),
        "{said:?}"
    );
    said.clear();
    let mut say = |line: &str| said.push(line.to_owned());
    protector
        .protect(1000, &unit_path, true, &mut say, &mut confirm)
        .await
        .unwrap();
    assert!(
        said.last()
            .unwrap()
            .contains("`t3 service restart --base-dir /tmp/other`"),
        "{said:?}"
    );
}

#[tokio::test]
async fn asks_before_it_changes_anything() {
    let scripts = Arc::new(Mutex::new(Vec::new()));
    let as_root: AsRoot = Box::new({
        let scripts = Arc::clone(&scripts);
        move |script: &str| {
            scripts.lock().unwrap().push(script.to_owned());
            Ok(Some(0))
        }
    });
    let machine = Machine::new(DEBIAN, as_root);
    let unit_path = machine.unit_path();
    let cases: [(bool, &[bool], &str); 5] = [
        (true, &[], "Ortres service protection is not set up."),
        (false, &[true, false], "Drop-ins it writes, as root"),
        (false, &[false, true], "Protected Ortres. Memory"),
        (true, &[false], "Removes:\n"),
        (true, &[true], "Removed Ortres service protection."),
    ];
    for (undoes, answers, last) in cases {
        let mut answers = answers.iter();
        let mut said = Vec::new();
        let mut say = |line: &str| said.push(line.to_owned());
        let mut confirm = |_: &str| Ok(*answers.next().unwrap());
        let protector = &machine.protector;
        let done = protector.protect(1000, &unit_path, undoes, &mut say, &mut confirm);
        done.await.unwrap();
        assert!(said.last().unwrap().starts_with(last), "{said:?}");
        assert_eq!(answers.next(), None);
    }
    // The made-up root wrote nothing, so there was nothing for it to undo.
    let scripts = scripts.lock().unwrap();
    assert_eq!(scripts.len(), 1);
    assert!(!scripts[0].contains("ssh.service"));
    assert_eq!(present(&machine.plan()), (false, 0));
}

#[test]
fn refuses_where_it_cannot_help() {
    assert_eq!(refusal("darwin", Some(501)), Some(UNSUPPORTED));
    assert_eq!(refusal("win32", None), Some(UNSUPPORTED));
    assert_eq!(refusal("linux", Some(0)), Some(NOT_AS_ROOT));
    assert_eq!(refusal("linux", Some(1000)), None);
}

#[test]
fn takes_only_a_yes_for_one() {
    for (typed, expected) in [("y\n", true), ("YES\r\n", true), ("\n", false), ("", false)] {
        let mut output = Vec::new();
        assert_eq!(
            ask("Apply?", &mut typed.as_bytes(), &mut output).unwrap(),
            expected
        );
        assert_eq!(output, b"Apply? [y/N] ");
    }
}

#[tokio::test]
async fn names_the_first_cgroup_that_grants_no_memory() {
    let shown = "ControlGroup=/user.slice/app.slice/ortres.service\nMainPID=7\n";
    let machine = Machine::new(shown, Box::new(|_: &str| Ok(None)));
    machine.write("proc/7/oom_score_adj", "-900\n");
    machine.write("cgroup/user.slice/memory.low", "0\n");
    machine.write("cgroup/user.slice/memory.min", "805306368\n");
    machine.write("cgroup/user.slice/app.slice/memory.low", "0\n");
    machine.write(
        "cgroup/user.slice/app.slice/ortres.service/memory.low",
        "1610612736\n",
    );
    let unit_path = machine.unit_path();
    let lines = async || machine.protector.read(&unit_path).await.unwrap().lines();
    assert_eq!(
        lines().await,
        [
            "  Memory protection: off, app.slice grants none. Run `t3 service protect`.",
            "  OOM score: -900",
        ]
    );
    machine.write("cgroup/user.slice/app.slice/memory.low", "1610612736\n");
    assert_eq!(lines().await[0], "  Memory protection: on");
    write_drop_ins(&[&machine.plan().user[2]]).unwrap();
    assert_eq!(
        lines().await[0],
        "  Memory protection: on (t3 service protect)"
    );
    machine.write("cgroup/cgroup.controllers", "cpuset cpu io pids\n");
    let unavailable = format!("  Memory protection: unavailable, {MEMORY_CONTROLLER_DISABLED}");
    assert_eq!(lines().await[0], unavailable);
}

#[tokio::test]
async fn a_service_that_does_not_run_has_no_protection_to_show() {
    let machine = Machine::new("ControlGroup=\nMainPID=0\n", Box::new(|_: &str| Ok(None)));
    assert_eq!(machine.protector.read(UNIT_PATH).await, None);
}

#[cfg(target_os = "linux")]
#[test]
fn writes_and_removes_only_its_own_drop_ins() {
    use std::process::Command;

    let root = tempfile::tempdir().unwrap();
    let system = root.path().join("system");
    let system = system.to_str().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // Raising a score needs no privilege, so a child stands in for a main process.
    let mut target = Command::new("sleep").arg("60").spawn().unwrap();
    let pid = target.id();
    let systemctl = format!(
        "#!/bin/sh\ncase \"$*\" in\n  *MainPID*) echo {pid} ;;\n  *OOMScoreAdjust*) echo 900 ;;\nesac\n"
    );
    crate::test_program::write_program(bin.join("systemctl"), systemctl);
    let run = |plan: &Plan, mode: Mode| {
        let output = Command::new("/bin/sh")
            .args(["-c", &script_for_root(plan, mode)])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert!(output.status.success());
    };
    let plan_of = |uid: u32, remote: &[&str]| plan(uid, "/home/theo/user", remote, system);
    let admin = format!("{system}/ssh.service.d/50-admin.conf");
    std::fs::create_dir_all(folder_of(&admin)).unwrap();
    std::fs::write(&admin, "[Service]\nNice=1\n").unwrap();

    let theo = plan_of(1000, &["ssh.service"]);
    run(&theo, Mode::Apply);
    run(&plan_of(1001, &[]), Mode::Apply);
    let score = std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj")).unwrap();
    assert_eq!(score.trim(), "900");
    for drop_in in &theo.system {
        let written = std::fs::read_to_string(&drop_in.path).unwrap();
        assert_eq!(written, drop_in.contents);
    }

    // Undo keeps what is shared while another user is protected.
    run(&plan_of(1000, &REMOTE_ACCESS_UNITS), Mode::Undo);
    for drop_in in &theo.system {
        assert_eq!(exists(drop_in), drop_in.is_shared, "{}", drop_in.path);
    }
    let last = plan_of(1001, &REMOTE_ACCESS_UNITS);
    run(&last, Mode::Undo);
    assert!(!last.system.iter().any(exists));
    assert!(Path::new(&admin).exists());

    // Also where nothing shared was there to begin with.
    let own = Plan {
        system: vec![theo.system[1].clone()],
        ..theo
    };
    run(&own, Mode::Undo);
    target.kill().unwrap();
    target.wait().unwrap();
}
