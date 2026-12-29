//! The cases of `apps/server/src/process/agentScope.test.ts`, apart from the two on what an
//! earlier server left behind: Node ends that.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::provider::codex_app_server_client_factory::{
    CodexAppServerSpawnCommandInput, make_codex_app_server_spawn_command,
};
use crate::test_program::write_program;

#[derive(Clone, Default)]
struct FakeUnit {
    active_state: &'static str,
    result: &'static str,
    control_group: String,
}

#[derive(Default)]
struct Manager {
    /// A user manager older than systemd 253 rejects OOMPolicy on scopes.
    no_oom_policy: bool,
    units: HashMap<String, FakeUnit>,
    calls: Vec<Vec<String>>,
    failing_verbs: HashSet<&'static str>,
}

impl Manager {
    fn run(&mut self, args: Vec<String>) -> Ran {
        self.calls.push(args.clone());
        let refused = Ran {
            code: 1,
            ..Ran::default()
        };
        let asks_policy = args
            .iter()
            .any(|it| it.starts_with("--property=OOMPolicy="));
        let (verb, unit) = (&*args[1], args.get(2).cloned().unwrap_or_default());
        if (self.no_oom_policy && asks_policy) || self.failing_verbs.contains(verb) {
            return refused;
        }
        if verb == "reset-failed" {
            self.units.remove(&unit);
        }
        let stdout = match (verb, self.units.get(&unit)) {
            ("show", Some(state)) => format!(
                "LoadState=loaded\nActiveState={}\nResult={}\nControlGroup={}\n",
                state.active_state, state.result, state.control_group
            ),
            ("show", None) => {
                "LoadState=not-found\nActiveState=inactive\nResult=success\n".to_owned()
            }
            _ => String::new(),
        };
        Ran {
            stdout,
            ..Ran::default()
        }
    }
}

struct Fixture {
    scope: AgentScopes,
    manager: Arc<Mutex<Manager>>,
    memory: Arc<AtomicU64>,
    root: tempfile::TempDir,
}

fn fixture(oom_policy: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    for name in ["systemd-run", "systemctl", "agent"] {
        write_program(root.path().join(name), "");
    }
    let manager = Arc::new(Mutex::new(Manager {
        no_oom_policy: !oom_policy,
        ..Manager::default()
    }));
    let memory = Arc::new(AtomicU64::new(16 * GIB));
    let (runner, total) = (Arc::clone(&manager), Arc::clone(&memory));
    let host = Host {
        run: Arc::new(move |_, args| {
            let ran = runner.lock().unwrap().run(args);
            std::future::ready(Some(ran)).boxed()
        }),
        environment: HashMap::from([
            ("PATH".to_owned(), root.path().display().to_string()),
            ("XDG_RUNTIME_DIR".to_owned(), "/run/user/1".to_owned()),
        ]),
        cgroup_root: root.path().join("cgroup"),
        meminfo: root.path().join("meminfo"),
        total_memory: Arc::new(move || total.load(Ordering::SeqCst)),
    };
    let fixture = Fixture {
        scope: AgentScopes(Arc::new(Scopes::new(host, "/state"))),
        manager,
        memory,
        root,
    };
    fixture.swap(2 * 1024 * 1024);
    fixture
}

impl Fixture {
    fn swap(&self, kilobytes: u64) {
        let text = format!("MemTotal:       16384 kB\nSwapTotal:      {kilobytes} kB\n");
        std::fs::write(self.root.path().join("meminfo"), text).unwrap();
    }

    async fn launch(&self, thread_id: &str) -> AgentScopeCommand {
        self.launch_program("agent", thread_id).await
    }

    async fn launch_program(&self, command: &str, thread_id: &str) -> AgentScopeCommand {
        let thread_id = Some(thread_id.to_owned());
        let (command, name) = (command.to_owned(), "t".to_owned());
        self.scope
            .wrap(command, Vec::new(), name, thread_id, None, None, None)
            .await
    }

    async fn launch_terminal(&self) -> AgentScopeCommand {
        let (command, name) = ("agent".to_owned(), "terminal".to_owned());
        self.scope
            .wrap(command, Vec::new(), name, None, None, Some(true), None)
            .await
    }

    async fn launch_codex(&self, thread_id: &str, path: Option<String>) -> Vec<String> {
        let input = CodexAppServerSpawnCommandInput {
            command: "agent".to_owned(),
            args: vec!["app-server".to_owned()],
            thread_id: Some(thread_id.to_owned()),
            env: path.map(|path| HashMap::from([("PATH".to_owned(), path)])),
            ..CodexAppServerSpawnCommandInput::default()
        };
        make_codex_app_server_spawn_command(&self.scope, input)
            .await
            .args
    }

    fn set(&self, unit: &str, active_state: &'static str, result: &'static str) {
        let unit_state = FakeUnit {
            active_state,
            result,
            control_group: String::new(),
        };
        let mut manager = self.manager.lock().unwrap();
        manager.units.insert(unit.to_owned(), unit_state);
    }

    fn forget_unit(&self, unit: &str) {
        self.manager.lock().unwrap().units.remove(unit);
    }

    fn cgroup(&self, unit: &str) -> PathBuf {
        self.root.path().join("cgroup").join(unit)
    }

    /// An active scope as systemd and the kernel report it, with the agent itself gone. Without a
    /// count of OOM kills memory.events cannot be read.
    fn exited_agent(&self, unit: &str, populated: bool, oom_kills: Option<u64>) {
        let folder = self.cgroup(unit);
        std::fs::create_dir_all(&folder).unwrap();
        let events = format!("populated {}\nfrozen 0\n", u8::from(populated));
        std::fs::write(folder.join("cgroup.events"), events).unwrap();
        if let Some(kills) = oom_kills {
            let events =
                format!("low 0\nhigh 0\nmax 0\noom {kills}\noom_kill {kills}\noom_group_kill 0\n");
            std::fs::write(folder.join("memory.events"), events).unwrap();
        }
        let unit_state = FakeUnit {
            active_state: "active",
            result: "success",
            control_group: format!("/{unit}"),
        };
        let mut manager = self.manager.lock().unwrap();
        manager.units.insert(unit.to_owned(), unit_state);
    }

    fn calls_of(&self, verb: &str) -> Vec<Vec<String>> {
        let manager = self.manager.lock().unwrap();
        let calls = manager.calls.iter().filter(|args| args[1] == verb);
        calls.cloned().collect()
    }

    async fn oom_killed(&self, thread_id: &str) -> bool {
        self.scope.oom_killed(thread_id.to_owned()).await
    }
}

fn option<'a>(args: &'a [String], name: &str) -> &'a str {
    let mut found = args.iter().filter_map(|arg| arg.strip_prefix(name));
    found.next().unwrap()
}

fn unit_of(args: &[String]) -> &str {
    option(args, "--unit=")
}

fn has(args: &[String], wanted: &str) -> bool {
    args.iter().any(|arg| arg == wanted)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|&value| value.to_owned()).collect()
}

/// `path` from the working directory, with a ".." for each folder of it.
fn relative(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap();
    let up = "../".repeat(cwd.components().count() - 1);
    format!("{up}{}", path.strip_prefix("/").unwrap().display())
}

#[test]
fn reports_an_oom_kill_only_once_systemd_records_it() {
    let running = ScopeState {
        load_state: "loaded".to_owned(),
        active_state: "active".to_owned(),
        result: "success".to_owned(),
        oom_kills: Some(0),
        populated: Some(true),
    };
    assert_eq!(classify_scope(&running), ScopeStatus::Running);
    let failed = ScopeState {
        active_state: "failed".to_owned(),
        result: "oom-kill".to_owned(),
        ..running.clone()
    };
    assert_eq!(classify_scope(&failed), ScopeStatus::OomKilled);
    for pending in [
        ScopeState {
            oom_kills: Some(1),
            ..running.clone()
        },
        ScopeState {
            populated: Some(false),
            ..running.clone()
        },
        ScopeState {
            active_state: "deactivating".to_owned(),
            ..running
        },
    ] {
        assert_eq!(classify_scope(&pending), ScopeStatus::Stopping);
    }
}

#[tokio::test]
async fn labels_a_thread_from_its_newest_scope_until_its_next_session_clears_it() {
    let fixture = fixture(true);
    let first = fixture.launch("a").await;
    fixture.set(unit_of(&first.args), "failed", "oom-kill");
    let second = fixture.launch("a").await;
    let unit = unit_of(&second.args);
    fixture.set(unit, "active", "success");
    assert!(!fixture.oom_killed("a").await);

    fixture.set(unit, "failed", "oom-kill");
    assert!(fixture.oom_killed("a").await);
    fixture.forget_unit(unit);
    assert!(fixture.oom_killed("a").await);

    fixture.scope.clear("a".to_owned()).await;
    assert!(!fixture.oom_killed("a").await);
}

#[tokio::test]
async fn keeps_shared_codex_scopes_running_without_blaming_the_launch_thread() {
    let fixture = fixture(true);
    let agent = fixture.launch("a").await;
    assert!(has(&agent.args, "--property=OOMPolicy=stop"));
    fixture.set(unit_of(&agent.args), "failed", "oom-kill");
    assert!(fixture.oom_killed("a").await);

    let path = relative(fixture.root.path());
    let codex = fixture.launch_codex("a", Some(path)).await;
    let anchored = Path::new(&codex[codex.len() - 2]);
    assert!(anchored.is_absolute());
    let executable = Path::new(agent.args.last().unwrap());
    assert_eq!(
        anchored.canonicalize().unwrap(),
        executable.canonicalize().unwrap()
    );
    assert!(has(&codex, "--property=OOMPolicy=continue"));
    assert!(!has(&codex, "--property=OOMPolicy=stop"));
    assert!(has(&codex, "--property=TimeoutStopSec=10s"));
    assert!(has(&codex, "--collect"));
    let unit = unit_of(&codex);
    for (active_state, result) in [("active", "success"), ("failed", "oom-kill")] {
        fixture.set(unit, active_state, result);
        assert!(!fixture.oom_killed("a").await);
    }
    assert!(!fixture.calls_of("show").iter().any(|args| args[2] == unit));
}

#[tokio::test]
async fn keeps_a_symlinked_parent_in_absolute_and_relative_paths() {
    let fixture = fixture(true);
    let bin = fixture.root.path();
    std::fs::create_dir_all(bin.join("real/sub")).unwrap();
    write_program(bin.join("real/agent"), "");
    std::os::unix::fs::symlink(bin.join("real/sub"), bin.join("link")).unwrap();
    // The kernel follows the link before "..", so this names real/agent, not agent.
    let command = format!("{}/../agent", bin.join("link").display());
    let wrapped = fixture.launch_program(&command, "s").await;
    assert_eq!(wrapped.args.last(), Some(&command));
    let command = format!("{}/../agent", relative(&bin.join("link")));
    let anchored = fixture.launch_program(&command, "s").await;
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        anchored.args.last(),
        Some(&format!("{}/{command}", cwd.display()))
    );
}

#[tokio::test]
async fn force_stop_kills_a_threads_own_scope_but_never_a_shared_one() {
    for oom_policy in [true, false] {
        let fixture = fixture(oom_policy);
        let agent = fixture.launch("a").await;
        fixture.exited_agent(unit_of(&agent.args), true, Some(0));
        let codex = fixture.launch_codex("b", None).await;
        fixture.exited_agent(unit_of(&codex), true, Some(0));

        assert!(fixture.scope.kill("a".to_owned()).await);
        let killed = fixture.cgroup(unit_of(&agent.args)).join("cgroup.kill");
        assert_eq!(std::fs::read_to_string(killed).unwrap(), "1");
        assert!(!fixture.scope.kill("b".to_owned()).await);
        let shared = fixture.cgroup(unit_of(&codex)).join("cgroup.kill");
        assert!(!shared.exists());
        assert!(fixture.calls_of("kill").is_empty());
    }
}

#[tokio::test]
async fn keeps_a_running_scope_while_hundreds_of_other_threads_launch() {
    let fixture = fixture(true);
    let live = fixture.launch("live").await;
    fixture.set(unit_of(&live.args), "active", "success");
    for index in 0..600 {
        fixture.launch(&format!("other-{index}")).await;
    }
    fixture.set(unit_of(&live.args), "failed", "oom-kill");
    assert!(fixture.oom_killed("live").await);
}

#[tokio::test]
async fn delegates_every_scope_and_keeps_terminals_out_of_the_servers_own_slice() {
    let fixture = fixture(true);
    let agent = fixture.launch("a").await.args;
    let codex = fixture.launch_codex("a", None).await;
    let terminal = fixture.launch_terminal().await.args;
    for args in [&agent, &codex, &terminal] {
        assert!(has(args, "--property=Delegate=yes"));
    }
    assert_eq!(option(&agent, "--slice="), owned_agent_slice("/state"));
    assert_eq!(option(&terminal, "--slice="), "app-t3code-agents.slice");
    // What holds Node's agents too is not stopped.
    assert!(fixture.calls_of("stop").is_empty());
}

#[tokio::test]
async fn caps_agent_memory_and_follows_a_live_change_at_the_next_launch() {
    let fixture = fixture(true);
    let property = |slice: &str, values: &[&str]| {
        let mut args = strings(&["--user", "set-property", "--runtime", slice]);
        args.extend(strings(values));
        args
    };
    let limits = |high: &str, max: u64| {
        let (high, max) = (format!("MemoryHigh={high}"), format!("MemoryMax={max}"));
        property("app-t3code-agents.slice", &[&high, &max])
    };
    let gib = |count: u64| (count * GIB).to_string();
    let parent = property(
        "app-t3code.slice",
        &["CPUWeight=10", "IOWeight=10", "TasksMax=25%"],
    );
    fixture.launch("a").await;
    fixture.launch("a").await;
    let mut expected = vec![limits(&gib(10), 12 * GIB), parent];
    assert_eq!(fixture.calls_of("set-property"), expected);

    fixture.memory.store(22 * GIB, Ordering::SeqCst);
    let failing = |fails: bool| {
        let verbs = &mut fixture.manager.lock().unwrap().failing_verbs;
        if fails {
            verbs.insert("set-property");
        } else {
            verbs.clear();
        }
    };
    failing(true);
    fixture.launch("a").await;
    fixture.launch("a").await;
    failing(false);
    fixture.launch("a").await;
    fixture.launch("a").await;
    expected.extend(vec![limits(&gib(16), 18 * GIB); 3]);
    assert_eq!(fixture.calls_of("set-property"), expected);

    // Without swap, MemoryHigh only throttles; MemoryMax must OOM-kill the runaway.
    fixture.swap(0);
    fixture.launch("a").await;
    expected.push(limits("infinity", 18 * GIB));
    assert_eq!(fixture.calls_of("set-property"), expected);
}

#[tokio::test]
async fn stops_leftover_processes_only_in_an_active_agent_scope() {
    let fixture = fixture(true);
    let agent = fixture.launch("a").await;
    let unit = unit_of(&agent.args);
    assert_eq!(agent.unit.as_deref(), Some(unit));
    let stop = |unit: &str| fixture.scope.stop(unit.to_owned());

    stop("session-2.scope").await;
    stop(unit).await;
    fixture.exited_agent(unit, false, Some(0));
    stop(unit).await;
    fixture.exited_agent(unit, true, Some(0));
    let state = |active_state: &'static str| {
        let mut manager = fixture.manager.lock().unwrap();
        manager.units.get_mut(unit).unwrap().active_state = active_state;
    };
    state("deactivating");
    stop(unit).await;
    assert!(fixture.calls_of("stop").is_empty());
    let shown = fixture.calls_of("show");
    assert!(!shown.iter().any(|args| has(args, "session-2.scope")));

    state("active");
    stop(unit).await;
    let stopped = [strings(&["--user", "stop", "--no-block", unit])];
    assert_eq!(fixture.calls_of("stop"), stopped);
    assert!(!fixture.oom_killed("a").await);
}

#[tokio::test]
async fn cleans_up_an_oom_exit_without_losing_its_diagnosis() {
    for oom_policy in [true, false] {
        let fixture = fixture(oom_policy);
        let agent = fixture.launch("a").await;
        let unit = unit_of(&agent.args);
        fixture.exited_agent(unit, true, None);
        fixture.scope.stop(unit.to_owned()).await;
        let stops = |count: usize| if oom_policy { 0 } else { count };
        assert_eq!(fixture.calls_of("stop").len(), stops(1));

        // The kernel records the kill before systemd records the OOM result.
        fixture.exited_agent(unit, true, Some(1));
        fixture.scope.stop(unit.to_owned()).await;
        assert_eq!(fixture.calls_of("stop").len(), stops(2));

        if oom_policy {
            fixture.set(unit, "failed", "oom-kill");
            assert!(fixture.oom_killed("a").await);
            fixture.forget_unit(unit);
            assert!(fixture.oom_killed("a").await);
        }
    }
}

#[tokio::test]
async fn a_scope_that_cannot_be_stopped_does_not_fail_the_teardown() {
    let fixture = fixture(true);
    let agent = fixture.launch("a").await;
    let unit = unit_of(&agent.args);
    fixture.exited_agent(unit, true, Some(0));
    fixture.manager.lock().unwrap().failing_verbs.insert("stop");
    fixture.scope.stop(unit.to_owned()).await;
    assert_eq!(fixture.calls_of("stop").len(), 1);
}
