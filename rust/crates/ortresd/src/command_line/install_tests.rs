//! Port of `apps/server/src/cli/install.test.ts`, in temporary homes with an environment of their
//! own: no test reads or writes the PATH, a profile or the registry of the machine.

use std::cell::Cell;
use std::collections::HashMap;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::super::tests::refuses_as_node_does;
use super::*;

const VERSION: &str = "0.2.5";
const PLATFORM: &str = if cfg!(windows) { "win32" } else { "linux" };
const EXECUTABLE: &str = if cfg!(windows) { "t3.exe" } else { "t3" };
const SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };

/// A standalone runtime in a temporary home, started by the npm launcher from an npx cache.
struct Machine {
    _folder: TempDir,
    root: PathBuf,
    process: HostProcess,
}

impl Machine {
    fn new() -> Self {
        Self::on(PLATFORM)
    }

    fn on(platform: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = PathBuf::from(node_realpath(&text(folder.path())).unwrap());
        let versions = root.join(".t3").join("runtime").join("versions");
        let executable = versions.join(VERSION).join(EXECUTABLE);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&executable, "").unwrap();
        let package = root.join(".npm/_npx/abc/node_modules/ortres");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        let manifest = json!({ "name": "ortres", "version": VERSION }).to_string();
        std::fs::write(package.join("package.json"), manifest).unwrap();
        let environment = [
            (
                "ORTRES_NPM_LAUNCHER_PATH",
                text(&package.join("bin").join("t3.mjs")),
            ),
            ("ORTRES_INSTALL_BIN_DIR", text(&root.join("bin"))),
            ("SHELL", "/bin/bash".to_owned()),
        ];
        let process = HostProcess {
            environment: environment
                .map(|(name, value)| (name.to_owned(), value))
                .into(),
            platform: platform.to_owned(),
            executable_path: text(&executable),
            arguments: Vec::new(),
            is_executable: true,
            invoked_as: "t3".to_owned(),
            working_directory: text(&root),
            home_directory: text(&root),
            version: VERSION.to_owned(),
        };
        Self {
            _folder: folder,
            root,
            process,
        }
    }

    fn set(&mut self, name: &str, value: &str) {
        let variables: &mut HashMap<_, _> = &mut self.process.environment;
        variables.insert(name.to_owned(), value.to_owned());
    }

    fn set_path(&mut self, folders: &[&Path]) {
        let folders: Vec<_> = folders.iter().map(|folder| text(folder)).collect();
        self.set("PATH", &folders.join(SEPARATOR));
    }

    fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    fn link(&self) -> PathBuf {
        self.bin()
            .join(launcher_name(self.process.platform == "win32"))
    }

    fn runtime(&self) -> PathBuf {
        self.root.join(".t3").join("runtime")
    }

    fn declined(&self) -> Option<String> {
        std::fs::read_to_string(self.runtime().join("install-prompt-declined")).ok()
    }

    /// What this install writes.
    fn launcher(&self) -> String {
        self.launcher_of(&self.process.executable_path)
    }

    fn launcher_of(&self, executable: &str) -> String {
        if self.process.platform == "win32" {
            format!("@echo off\r\n\"{executable}\" %*")
        } else {
            posix_launcher_script(executable)
        }
    }

    fn read_link(&self) -> String {
        std::fs::read_to_string(self.link()).unwrap()
    }

    /// Another program named `t3` in a folder of its own.
    fn other(&self, folder: &str) -> PathBuf {
        let folder = self.root.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join(launcher_name(cfg!(windows)));
        std::fs::write(&program, "").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        folder
    }

    fn refused(&self) -> String {
        install(&self.process).unwrap_err().0
    }

    /// Whether the command runs after it, and how often it asked.
    fn offer(&self, args: &[&str], answer: Answer) -> (bool, usize) {
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            answer
        };
        let terminal = Terminal {
            is_interactive: true,
            is_in_foreground: &|| true,
            ask: &ask,
        };
        let command = args.iter().copied().find(|arg| !arg.starts_with('-'));
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let goes_on = offer_with(&args, command, &self.process, &terminal);
        (goes_on, asked.get())
    }
}

#[test]
fn refuses_what_node_refuses() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/command_line/install.json"
    ))
    .unwrap();
    refuses_as_node_does(&golden["parsed"]);
}

#[test]
fn installs_records_and_replaces_its_own_launcher() {
    let machine = Machine::new();
    let installed = install(&machine.process).unwrap();
    assert_eq!(machine.read_link(), machine.launcher());
    assert_eq!(installed.found, Found::Nothing);
    let launchers = machine.runtime().join("launchers");
    let recorded = format!("\n{}\n", text(&machine.link()));
    assert_eq!(std::fs::read_to_string(&launchers).unwrap(), recorded);

    let older = machine.runtime().join("versions").join("0.0.1");
    let older = machine.launcher_of(&text(&older.join(EXECUTABLE)));
    std::fs::write(machine.link(), older).unwrap();
    install(&machine.process).unwrap();
    assert_eq!(machine.read_link(), machine.launcher());
    assert_eq!(std::fs::read_to_string(&launchers).unwrap(), recorded);
}

#[test]
fn keeps_every_other_t3() {
    let machine = Machine::new();
    std::fs::create_dir(machine.bin()).unwrap();
    // Only `<version>/t3` is ours, not another program inside a version.
    let sibling = machine.runtime().join("versions/0.0.1/node");
    for other in [
        "#!/bin/sh\n".to_owned(),
        machine.launcher_of(&text(&sibling)),
    ] {
        std::fs::write(machine.link(), &other).unwrap();
        let refused = machine.refused();
        assert!(refused.starts_with("Another t3 is already at"), "{refused}");
        assert_eq!(machine.read_link(), other);
    }
    assert!(!machine.runtime().join("launchers").exists());
}

#[test]
fn keeps_a_launcher_that_appears_after_the_check() {
    let machine = Machine::new();
    std::fs::create_dir(machine.bin()).unwrap();
    std::fs::write(machine.link(), "raced").unwrap();
    for is_windows in [false, true] {
        let written = write_launcher(&machine.link(), &machine.bin(), "t3", is_windows, false);
        assert_eq!(written.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(machine.read_link(), "raced");
    }
    assert_eq!(std::fs::read_dir(machine.bin()).unwrap().count(), 1);
}

#[test]
fn says_which_t3_runs() {
    let mut machine = Machine::new();
    let other = machine.other("other-bin");
    let bin = machine.bin();
    let shadowed = Found::Other(text(&other.join(launcher_name(cfg!(windows)))));

    machine.set_path(&[&bin.join(""), &other]);
    let installed = install(&machine.process).unwrap();
    assert_eq!(
        (installed.found, installed.path_command),
        (Found::This, None)
    );

    machine.set_path(&[&other, &bin]);
    let installed = install(&machine.process).unwrap();
    assert_eq!(installed.path_command, None);
    let said = report(&installed, &machine.process).join("\n");
    assert!(said.contains("runs first, so run"), "{said}");
    assert_eq!(installed.found, shadowed);

    // The folder of a runner is no install.
    let cached = machine.other(".npm/_npx/abc/node_modules/.bin");
    machine.set_path(&[&cached, &bin]);
    assert_eq!(install(&machine.process).unwrap().found, Found::This);
    machine.set_path(&[&cached]);
    assert_eq!(install(&machine.process).unwrap().found, Found::Nothing);
}

#[test]
fn only_a_standalone_t3_installs_itself() {
    let mut machine = Machine::new();
    let beside_node = machine
        .runtime()
        .join("versions")
        .join(VERSION)
        .join("ortresd");
    for path in [beside_node, machine.root.join("target/debug/t3")] {
        machine.process.executable_path = text(&path);
        let refused = machine.refused();
        assert!(refused.starts_with("Only the standalone t3"), "{refused}");
    }
    assert!(!machine.bin().exists());
}

#[test]
fn on_windows_it_writes_a_shim_and_only_shows_the_path_command() {
    let mut machine = Machine::on("win32");
    let bin = machine.bin();
    let installed = install(&machine.process).unwrap();
    assert_eq!(machine.read_link(), machine.launcher());
    let command = format!("$env:Path += ';{}'", text(&bin));
    assert_eq!(installed.path_command.as_ref(), Some(&command));
    assert_eq!(
        report(&installed, &machine.process),
        [
            format!("Installed t3 {VERSION} at {}.", text(&machine.link())),
            format!(
                "{} is not on your PATH yet. In this PowerShell window, run:",
                text(&bin)
            ),
            format!("  {command}"),
            "Then run `t3`. For new windows, add the folder to your PATH.".to_owned(),
        ]
    );

    // A wrapper of the user that also runs a managed t3 is still theirs.
    let wrapper = machine
        .launcher()
        .replace("off\r\n", "off\r\nset FOO=1\r\n");
    std::fs::write(machine.link(), &wrapper).unwrap();
    assert!(machine.refused().starts_with("Another t3 is already at"));
    assert_eq!(machine.read_link(), wrapper);

    let odd = machine
        .runtime()
        .join("versions")
        .join("100%")
        .join(EXECUTABLE);
    machine.process.executable_path = text(&odd);
    assert!(machine.refused().contains("has % or non-ASCII characters"));
}

#[cfg(unix)]
mod on_unix {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_link_into_the_home_is_ours() {
        let machine = Machine::new();
        let versions = machine.runtime().join("versions");
        let alias = machine.root.join("alias");
        symlink(machine.root.join(".t3"), &alias).unwrap();
        std::fs::create_dir(machine.bin()).unwrap();
        for target in [
            versions.join("0.0.1/t3"),
            alias.join("runtime/versions").join(VERSION).join("t3"),
            machine.root.join(".t3/bin/t3"),
        ] {
            symlink(target, machine.link()).unwrap();
            install(&machine.process).unwrap();
            assert_eq!(machine.read_link(), machine.launcher());
            let metadata = std::fs::symlink_metadata(machine.link()).unwrap();
            assert!(metadata.is_file());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
            std::fs::remove_file(machine.link()).unwrap();
        }

        let elsewhere = machine.root.join("elsewhere");
        symlink(&elsewhere, machine.link()).unwrap();
        assert!(machine.refused().starts_with("Another t3 is already at"));
        assert!(!elsewhere.exists());
    }

    #[test]
    fn relative_entries_count_from_the_working_directory() {
        let mut machine = Machine::new();
        let other = machine.other("other-bin");
        let bin = text(&machine.bin());
        let shadowed = Found::Other(text(&other.join("t3")));
        machine.set("PATH", &format!("other-bin:{bin}"));
        assert_eq!(install(&machine.process).unwrap().found, shadowed);
        machine.set("PATH", &format!("bin:other-bin:{bin}"));
        assert_eq!(install(&machine.process).unwrap().found, Found::This);

        machine.process.working_directory = text(&other);
        machine.set("PATH", &format!(":{bin}"));
        assert_eq!(install(&machine.process).unwrap().found, shadowed);
        // An empty PATH is not the working directory.
        machine.set("PATH", "");
        let installed = install(&machine.process).unwrap();
        assert_eq!(installed.found, Found::Nothing);
        assert!(installed.path_command.unwrap().contains("$HOME/bin"));
    }

    #[test]
    fn only_a_program_is_an_installed_t3() {
        let mut machine = Machine::new();
        let folder = machine.root.join("folder");
        std::fs::create_dir_all(folder.join("t3")).unwrap();
        let no_program = machine.root.join("no-program");
        std::fs::create_dir(&no_program).unwrap();
        std::fs::write(no_program.join("t3"), "").unwrap();
        machine.set_path(&[&folder, &no_program]);
        assert_eq!(machine.offer(&["serve"], Answer::Quit), (false, 1));
    }
}

#[test]
fn never_asks_scripts() {
    for (name, value) in [
        ("CI", "true"),
        ("SUDO_USER", "someone"),
        ("TERM", "dumb"),
        ("npm_config_yes", "true"),
    ] {
        let mut machine = Machine::new();
        machine.set(name, value);
        assert_eq!(machine.offer(&["serve"], Answer::No), (true, 0), "{name}");
    }
    let machine = Machine::new();
    for args in [
        &["install"] as &[_],
        &["uninstall"],
        &["__ssh-helper", "home-owned", "x"],
        &["status", "--json"],
        &["status", "--json=true"],
        &["up", "--yes"],
        &["up", "-y"],
    ] {
        assert_eq!(machine.offer(args, Answer::No), (true, 0), "{args:?}");
    }
    let panics = || -> Answer { panic!("asked") };
    for (is_interactive, is_in_foreground) in [(false, true), (true, false)] {
        let terminal = Terminal {
            is_interactive,
            is_in_foreground: &|| is_in_foreground,
            ask: &panics,
        };
        assert!(offer_with(&[], None, &machine.process, &terminal));
    }
    assert_eq!(machine.declined(), None);
}

#[test]
fn asks_only_who_uses_a_runner_and_has_no_t3() {
    let mut machine = Machine::new();
    let other = machine.other("other-bin");
    machine.set_path(&[&other]);
    assert_eq!(machine.offer(&["serve"], Answer::No), (true, 0));

    let mut machine = Machine::new();
    let cached = machine.other(".npm/_npx/abc/node_modules/.bin");
    machine.set_path(&[&cached]);
    std::fs::write(machine.runtime().join("launchers"), "t3\n").unwrap();
    assert_eq!(machine.offer(&["serve"], Answer::Quit), (false, 1));
    assert_eq!(machine.declined(), None);

    machine
        .process
        .environment
        .remove("ORTRES_NPM_LAUNCHER_PATH");
    assert_eq!(machine.offer(&["serve"], Answer::No), (true, 0));
}

#[test]
fn a_no_lasts_until_the_next_minor_release() {
    for answer in [Answer::No, Answer::Missing] {
        let machine = Machine::new();
        // `service install` is not `t3 install`.
        assert_eq!(machine.offer(&["service", "install"], answer), (true, 1));
        assert_eq!(machine.declined().as_deref(), Some("0.2\n"));
        assert_eq!(machine.offer(&["serve"], answer), (true, 0));
        assert!(!machine.link().exists());

        std::fs::write(machine.runtime().join("install-prompt-declined"), "0.1\n").unwrap();
        assert_eq!(machine.offer(&["serve"], Answer::Yes), (true, 1));
        assert_eq!(machine.read_link(), machine.launcher());
        // Off the PATH, but recorded.
        assert_eq!(machine.offer(&["serve"], Answer::Yes), (true, 0));
    }
    assert_eq!(minor_release("0.2.6-nightly.20261102.1"), "0.2");
}

#[test]
fn a_yes_that_cannot_install_counts_as_no() {
    let machine = Machine::new();
    std::fs::create_dir(machine.bin()).unwrap();
    std::fs::write(machine.link(), "mine").unwrap();
    assert_eq!(machine.offer(&["serve"], Answer::Yes), (true, 1));
    assert_eq!(machine.read_link(), "mine");
    assert_eq!(machine.offer(&["serve"], Answer::Yes), (true, 0));
}

#[test]
fn reads_the_answer() {
    for (line, answer) in [
        ("\n", Answer::Yes),
        ("\r\n", Answer::Yes),
        ("Y\n", Answer::Yes),
        ("yes\n", Answer::Yes),
        ("n\n", Answer::No),
        ("what\n", Answer::No),
        ("", Answer::Quit),
    ] {
        assert_eq!(answer_of(line), answer, "{line:?}");
    }
}

#[test]
fn reads_the_foreground_group_of_the_terminal() {
    // The command name can hold spaces and parentheses.
    let stat = |group: i32, foreground: i32| {
        format!("4242 (t3 (serve) x) S 100 {group} 100 34816 {foreground} 4194560 0 0")
    };
    assert!(is_foreground_proc_stat(&stat(4242, 4242)));
    assert!(!is_foreground_proc_stat(&stat(4242, 4300)));
    assert!(!is_foreground_proc_stat(&stat(4242, -1)));
    assert!(!is_foreground_proc_stat(""));
    assert!(is_foreground_ps("  4242  4242\n"));
    assert!(!is_foreground_ps(" 4300  4242\n"));
    assert!(!is_foreground_ps("   -1  4242\n"));
    assert!(!is_foreground_ps(""));
}
