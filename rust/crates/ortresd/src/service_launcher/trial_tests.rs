//! Every step of an update against a server and a clock that are made up: nothing here starts a
//! program or waits. The files are real, in a temporary home.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::Value;
use tempfile::TempDir;

use super::super::restore_marker_path::write_service_state;
use super::super::service_log_path::{database_backup_dir, database_backup_file};
use super::super::{ServiceUnit, executable_name, version_dir};
use super::*;

const OLD: &str = "1.1.0";
const NEW: &str = "1.2.0";
const ID: &str = "0b7f4a52-0000-4000-8000-000000000001";

struct Home {
    _folder: TempDir,
    base_dir: String,
    database: PathBuf,
}

/// The bytes of the database and what is beside it.
#[derive(Debug, PartialEq, Eq)]
struct Bytes {
    main: Option<Vec<u8>>,
    wal: Option<Vec<u8>>,
    shm: Option<Vec<u8>>,
}

fn before() -> Bytes {
    Bytes {
        main: Some(b"main from before\0\xff".to_vec()),
        wal: Some(b"wal from before".to_vec()),
        shm: None,
    }
}

impl Home {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let base_dir = folder.path().join("home").to_string_lossy().into_owned();
        for version in [OLD, NEW] {
            let runtime = PathBuf::from(version_dir(&base_dir, version));
            std::fs::create_dir_all(&runtime).unwrap();
            std::fs::write(runtime.join(executable_name()), "").unwrap();
            std::fs::write(runtime.join(".install-complete"), format!("{version}\n")).unwrap();
        }
        let database = Path::new(&base_dir).join("userdata").join("statev2.sqlite");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let home = Self {
            _folder: folder,
            base_dir,
            database,
        };
        home.put(&before());
        home
    }

    fn beside(&self, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}{suffix}", self.database.display()))
    }

    fn put(&self, bytes: &Bytes) {
        for (suffix, bytes) in [
            ("", &bytes.main),
            ("-wal", &bytes.wal),
            ("-shm", &bytes.shm),
        ] {
            match bytes {
                Some(bytes) => std::fs::write(self.beside(suffix), bytes).unwrap(),
                None => drop(std::fs::remove_file(self.beside(suffix))),
            }
        }
    }

    fn bytes(&self) -> Bytes {
        let read = |suffix| std::fs::read(self.beside(suffix)).ok();
        Bytes {
            main: read(""),
            wal: read("-wal"),
            shm: read("-shm"),
        }
    }

    fn pending(&self) -> PendingServiceUpdate {
        PendingServiceUpdate {
            id: ID.to_owned(),
            from_version: OLD.to_owned(),
            target_version: NEW.to_owned(),
            db_path: self.database.to_string_lossy().into_owned(),
            status: "pending".to_owned(),
        }
    }

    fn state_path(&self) -> String {
        service_state_path(&self.base_dir)
    }

    async fn select(&self, active_version: &str, update: ServiceUpdateRecord) -> ServiceState {
        let state = ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: active_version.to_owned(),
            update: Some(update),
        };
        write_service_state(&self.state_path(), &state)
            .await
            .unwrap();
        state
    }

    fn backup_dir(&self) -> PathBuf {
        PathBuf::from(database_backup_dir(&self.base_dir, ID))
    }

    /// As a launcher leaves it that made the whole copy.
    async fn back_up(&self) {
        backup_database_once(&self.base_dir, &self.pending(), &AtomicBool::new(false))
            .await
            .unwrap();
    }

    fn server_state(&self) -> PathBuf {
        let userdata = self.database.parent().unwrap();
        userdata.join("server-runtime.json")
    }

    /// The active version and how the update ended.
    async fn ended(&self) -> (String, String, Option<String>) {
        let state = read_service_state(&self.state_path()).await.unwrap();
        let (status, reason) = match state.update.unwrap() {
            ServiceUpdateRecord::Pending(update) => (update.status, None),
            ServiceUpdateRecord::Committed { status, reason, .. }
            | ServiceUpdateRecord::RolledBack { status, reason, .. }
            | ServiceUpdateRecord::Failed { status, reason, .. } => (status, reason),
        };
        (state.active_version, status, reason)
    }

    async fn assert_went_back(&self, status: &str, reason: &str) {
        let expected = (OLD.to_owned(), status.to_owned(), Some(reason.to_owned()));
        assert_eq!(self.ended().await, expected);
        assert_eq!(self.bytes(), before());
        assert!(!self.backup_dir().exists());
        assert!(!Path::new(&prepared_path(&self.base_dir)).exists());
    }
}

type Effect<'a> = Box<dyn FnMut() + 'a>;

/// A server that does what the test says. Without more events it only runs.
struct Fake<'a> {
    prepared: String,
    /// What the server says that it is ready for.
    says: Option<&'a str>,
    refuses_to_start: bool,
    events: VecDeque<Event>,
    on_start: Effect<'a>,
    on_wait: Effect<'a>,
    contexts: Vec<Value>,
    stopped: usize,
    waited: usize,
    lines: std::cell::RefCell<Vec<String>>,
}

impl<'a> Fake<'a> {
    fn new(home: &Home) -> Self {
        Self {
            prepared: prepared_path(&home.base_dir),
            says: None,
            refuses_to_start: false,
            events: VecDeque::new(),
            on_start: Box::new(|| {}),
            on_wait: Box::new(|| {}),
            contexts: Vec::new(),
            stopped: 0,
            waited: 0,
            lines: std::cell::RefCell::default(),
        }
    }

    /// The server changes every file of the database first, as a newer version does.
    fn changing(home: &'a Home) -> Self {
        Self {
            on_start: Box::new(move || {
                home.put(&Bytes {
                    main: Some(b"main of the new version, and longer".to_vec()),
                    wal: None,
                    shm: Some(b"shm of the new version".to_vec()),
                });
            }),
            ..Self::new(home)
        }
    }

    async fn go_on(
        &mut self,
        home: &Home,
        state: &ServiceState,
    ) -> Result<Outcome<&'static str>, String> {
        let options = LauncherSelectionOptions::default();
        self.go_on_with(home, state, options).await
    }

    async fn go_on_with(
        &mut self,
        home: &Home,
        state: &ServiceState,
        options: LauncherSelectionOptions,
    ) -> Result<Outcome<&'static str>, String> {
        let Some(ServiceUpdateRecord::Pending(update)) = &state.update else {
            panic!("no update is selected");
        };
        go_on(self, &home.base_dir, state, update, options).await
    }
}

impl Machine for Fake<'_> {
    type Server = &'static str;

    fn start(&mut self, version: &str, context: &str) -> Result<&'static str, String> {
        assert_eq!(version, NEW);
        self.contexts.push(serde_json::from_str(context).unwrap());
        if self.refuses_to_start {
            return Err("no such program".to_owned());
        }
        assert!(!Path::new(&self.prepared).exists());
        (self.on_start)();
        if let Some(says) = self.says {
            std::fs::write(&self.prepared, says).unwrap();
        }
        Ok("server")
    }

    async fn watch(&mut self, _: &mut &'static str, _: Duration) -> Event {
        self.events.pop_front().unwrap_or(Event::Elapsed)
    }

    async fn stop(&mut self, _: &'static str) {
        self.stopped += 1;
    }

    async fn wait(&mut self, _: Duration) -> bool {
        self.waited += 1;
        (self.on_wait)();
        true
    }

    async fn wait_for_space(&mut self) -> bool {
        true
    }

    fn log(&self, text: &str) {
        self.lines.borrow_mut().push(text.to_owned());
    }
}

#[tokio::test]
async fn commits_what_says_that_it_is_ready() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::changing(&home);
    fake.says = Some(ID);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Committed("server")));
    let expected = (NEW.to_owned(), "committed".to_owned(), None);
    assert_eq!(home.ended().await, expected);
    assert_eq!(fake.stopped, 0);
    assert_eq!(
        fake.contexts,
        [json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL,
            "childVersion": NEW,
            "update": {
                "id": ID,
                "fromVersion": OLD,
                "targetVersion": NEW,
                "dbPath": home.pending().db_path,
                "status": "pending",
            },
        })]
    );
    assert_ne!(home.bytes(), before());
    assert!(!home.backup_dir().exists());
    assert!(!Path::new(&prepared_path(&home.base_dir)).exists());
}

#[tokio::test]
async fn goes_back_when_the_new_server_crashes() {
    for (code, reason) in [
        (Some(1), "candidate-exited:1"),
        (Some(0), "candidate-exited:0"),
        (None, "candidate-exited:signal"),
    ] {
        let home = Home::new();
        let state = home
            .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
            .await;
        let mut fake = Fake::changing(&home);
        fake.events = [Event::Elapsed, Event::Ended(code)].into();
        let outcome = fake.go_on(&home, &state).await.unwrap();
        assert!(matches!(outcome, Outcome::Returned));
        home.assert_went_back("rolled-back", reason).await;
    }
}

#[tokio::test]
async fn goes_back_when_nothing_is_said_in_time() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::changing(&home);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.stopped, 1);
    home.assert_went_back("rolled-back", "prepared-timeout")
        .await;
}

#[tokio::test]
async fn goes_back_when_another_update_is_named() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::changing(&home);
    fake.says = Some("another");
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.stopped, 1);
    home.assert_went_back("rolled-back", "invalid-prepared")
        .await;
}

#[tokio::test]
async fn goes_back_when_the_new_server_cannot_start() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::new(&home);
    fake.refuses_to_start = true;
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    home.assert_went_back("failed", "candidate-start-failed")
        .await;

    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    std::fs::remove_dir_all(version_dir(&home.base_dir, NEW)).unwrap();
    let mut fake = Fake::new(&home);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.contexts, Vec::<Value>::new());
    home.assert_went_back("failed", "target-runtime-missing")
        .await;
}

/// The launcher was killed after it selected the update, and in the middle of its copy.
#[tokio::test]
async fn starts_again_with_what_was_only_begun() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let staging = PathBuf::from(format!("{}.staging", home.backup_dir().display()));
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("database"), "half").unwrap();
    let mut fake = Fake::changing(&home);
    fake.events = [Event::Ended(Some(1))].into();
    fake.go_on(&home, &state).await.unwrap();
    assert_eq!(fake.contexts.len(), 1);
    assert!(!staging.exists());
    home.assert_went_back("rolled-back", "candidate-exited:1")
        .await;
}

/// The launcher was killed while the new server ran, which had changed the database already.
#[tokio::test]
async fn keeps_the_first_copy_for_a_second_trial() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    home.back_up().await;
    std::fs::write(prepared_path(&home.base_dir), ID).unwrap();
    home.put(&Bytes {
        main: Some(b"half of the way".to_vec()),
        wal: Some(b"new wal".to_vec()),
        shm: Some(b"new shm".to_vec()),
    });
    let mut fake = Fake::changing(&home);
    fake.events = [Event::Ended(Some(1))].into();
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    home.assert_went_back("rolled-back", "candidate-exited:1")
        .await;
}

/// The launcher was killed while it put the database back.
#[tokio::test]
async fn finishes_a_way_back_that_was_begun() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    home.back_up().await;
    std::fs::write(home.backup_dir().join(".restore-pending"), "").unwrap();
    home.put(&Bytes {
        main: before().main,
        wal: None,
        shm: Some(b"new shm".to_vec()),
    });
    let mut fake = Fake::new(&home);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.contexts, Vec::<Value>::new());
    home.assert_went_back("failed", "rollback-interrupted")
        .await;
}

/// The launcher was killed after it wrote how the update ended.
#[tokio::test]
async fn removes_a_copy_that_nobody_needs_any_more() {
    for (status, active_version) in [("committed", NEW), ("rolled-back", OLD), ("failed", OLD)] {
        let home = Home::new();
        home.back_up().await;
        let reason = (status != "committed").then_some("why");
        let update = terminal_update(&home.pending(), status, reason);
        let state = home.select(active_version, update).await;
        finish(&home.base_dir, &state, LauncherSelectionOptions::default()).await;
        assert!(!home.backup_dir().exists(), "{status}");
        assert_eq!(home.bytes(), before());
        assert_eq!(home.ended().await.0, active_version);
    }
}

#[tokio::test]
async fn leaves_the_database_alone_when_the_copy_does_not_fit() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    // Cannot be copied, so the copy fails after its first file, as on a full disk.
    let wal = home.beside("-wal");
    std::fs::remove_file(&wal).unwrap();
    std::fs::create_dir(&wal).unwrap();
    let mut fake = Fake::changing(&home);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.contexts, Vec::<Value>::new());
    let expected = Some("db-backup-failed".to_owned());
    assert_eq!(
        home.ended().await,
        (OLD.to_owned(), "failed".to_owned(), expected)
    );
    assert_eq!(home.bytes().main, before().main);
    assert!(wal.is_dir());
    let copies = std::fs::read_dir(home.backup_dir().parent().unwrap()).unwrap();
    assert_eq!(copies.count(), 0);
}

#[tokio::test]
async fn puts_the_database_back_once_there_is_room_for_it() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut waits = 0;
    let mut fake = Fake::new(&home);
    // A folder in the place of the file fails every write to it, as a full disk would.
    fake.on_start = Box::new(|| {
        std::fs::remove_file(&home.database).unwrap();
        std::fs::create_dir(&home.database).unwrap();
    });
    fake.on_wait = Box::new(|| {
        assert!(home.backup_dir().join(".restore-pending").exists());
        waits += 1;
        if waits == 3 {
            std::fs::remove_dir_all(&home.database).unwrap();
        }
    });
    fake.events = [Event::Ended(Some(1))].into();
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.waited, 3);
    drop(fake);
    home.assert_went_back("rolled-back", "candidate-exited:1")
        .await;
}

#[tokio::test]
async fn goes_on_later_when_it_is_asked_to_stop() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::changing(&home);
    fake.events = [Event::Elapsed, Event::Asked].into();
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Asked(Some("server"))));
    drop(fake);
    assert_eq!(home.ended().await.1, "pending");
    let kept = std::fs::read(database_backup_file(
        &home.backup_dir().to_string_lossy(),
        "",
    ));
    assert_eq!(kept.ok(), before().main);
}

#[tokio::test]
async fn throws_the_copy_away_when_another_server_has_the_home() {
    // The new server found the other one.
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let mut fake = Fake::new(&home);
    fake.events = [Event::Ended(Some(STATE_DIR_OWNED_EXIT_CODE))].into();
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Owned));
    assert_eq!(home.ended().await.1, "pending");
    assert!(!home.backup_dir().exists());

    // The launcher itself found it.
    home.back_up().await;
    let _owner = hold_server_ownership_lock(&home.server_state())
        .map_err(|error| error.to_string())
        .unwrap();
    let running = json!({
        "version": 1,
        "pid": std::process::id(),
        "port": 1,
        "origin": "http://127.0.0.1:1",
        "startedAt": "2026-01-01T00:00:00.000Z",
    });
    std::fs::write(home.server_state(), running.to_string()).unwrap();
    let mut fake = Fake::new(&home);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Owned));
    assert_eq!(fake.contexts, Vec::<Value>::new());
    assert_eq!(home.ended().await.1, "pending");
    assert!(!home.backup_dir().exists());
}

/// A trial that outlived its launcher serves nobody, so its changes are not kept.
#[tokio::test]
async fn waits_for_a_trial_that_was_left_behind() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    home.back_up().await;
    let owner = hold_server_ownership_lock(&home.server_state());
    let mut owner = owner.map_err(|error| error.to_string()).map(Some).unwrap();
    let mut fake = Fake::changing(&home);
    fake.on_wait = Box::new(|| drop(owner.take()));
    fake.events = [Event::Ended(Some(1))].into();
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(fake.waited, 1);
    drop(fake);
    home.assert_went_back("rolled-back", "candidate-exited:1")
        .await;
}

#[tokio::test]
async fn takes_over_the_state_of_an_older_launcher() {
    let home = Home::new();
    // As Node writes it.
    let written = format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL,
            "activeVersion": OLD,
            "update": update_record_value(&ServiceUpdateRecord::Pending(home.pending())),
        }))
        .unwrap()
    );
    std::fs::write(home.state_path(), written).unwrap();
    let state = read_service_state(&home.state_path()).await.unwrap();
    let mut fake = Fake::changing(&home);
    fake.says = Some(ID);
    let outcome = fake.go_on(&home, &state).await.unwrap();
    assert!(matches!(outcome, Outcome::Committed("server")));
    assert_eq!(home.ended().await.0, NEW);

    let old = json!({ "protocol": 2, "activeVersion": OLD }).to_string();
    std::fs::write(home.state_path(), old).unwrap();
    let state = read_service_state(&home.state_path()).await.unwrap();
    let options = LauncherSelectionOptions {
        backup_space_probe: super::super::service_log_path::BackupSpaceProbe {
            read_free_bytes: Some(Arc::new(|_| Box::pin(std::future::ready(Ok(u64::MAX))))),
            can_clone: None,
        },
        service_unit: None,
    };
    let mut launcher = Launcher::new(&home.base_dir, state, options);
    let request = super::super::launcher::UpdateRequest {
        target_version: NEW,
        db_path: &home.pending().db_path,
    };
    let pending = launcher.request_update(OLD, request).await.unwrap();
    let state = read_service_state(&home.state_path()).await.unwrap();
    assert_eq!(state.protocol, SERVICE_LAUNCHER_PROTOCOL);
    assert_eq!(state.active_version, OLD);
    assert_eq!(state.update, Some(ServiceUpdateRecord::Pending(pending)));
}

/// A launcher from before protocol 4 wrote it. This one goes on with it, as Node's does.
#[tokio::test]
async fn goes_on_with_a_state_of_protocol_3() {
    for (says, active_version, status) in [(Some(ID), NEW, "committed"), (None, OLD, "rolled-back")]
    {
        let home = Home::new();
        let written = json!({
            "protocol": 3,
            "activeVersion": OLD,
            "update": update_record_value(&ServiceUpdateRecord::Pending(home.pending())),
        });
        std::fs::write(home.state_path(), written.to_string()).unwrap();
        let state = read_service_state(&home.state_path()).await.unwrap();
        let mut fake = Fake::changing(&home);
        fake.says = says;
        if says.is_none() {
            fake.events = [Event::Ended(Some(1))].into();
        }
        fake.go_on(&home, &state).await.unwrap();
        // The server on trial is of the version that speaks as this launcher does.
        assert_eq!(fake.contexts[0]["protocol"], SERVICE_LAUNCHER_PROTOCOL);
        drop(fake);
        let ended = home.ended().await;
        assert_eq!(
            (ended.0.as_str(), ended.1.as_str()),
            (active_version, status)
        );
        let state = std::fs::read_to_string(home.state_path()).unwrap();
        let state: Value = serde_json::from_str(&state).unwrap();
        // Node writes its own protocol too when it saves a state of the older one.
        assert_eq!(state["protocol"], SERVICE_LAUNCHER_PROTOCOL);
    }
}

/// A made-up unit of `home` for `version`, and what counts its reloads.
fn unit(home: &Home, version: &str) -> (LauncherSelectionOptions, Arc<AtomicUsize>, String) {
    let base_dir = home.base_dir.replace('\\', "/");
    let contents = format!(
        "[Service]\nExecStart=\"{base_dir}/runtime/versions/{version}/t3\" __service-launcher\nEnvironment=ORTRES_HOME={base_dir}\n"
    );
    let path = Path::new(&home.base_dir).join("ortres.service");
    std::fs::write(&path, &contents).unwrap();
    let reloads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reloads);
    let unit = ServiceUnit {
        path: path.to_string_lossy().into_owned(),
        reload: Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }),
    };
    let options = LauncherSelectionOptions {
        service_unit: Some(unit),
        ..LauncherSelectionOptions::default()
    };
    (options, reloads, contents)
}

fn unit_now(home: &Home) -> String {
    std::fs::read_to_string(Path::new(&home.base_dir).join("ortres.service")).unwrap()
}

/// Otherwise the service manager starts the launcher of the old version after the next login.
#[tokio::test]
async fn points_the_unit_at_what_it_committed() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let (options, reloads, before) = unit(&home, OLD);
    let mut fake = Fake::changing(&home);
    fake.says = Some(ID);
    let outcome = fake.go_on_with(&home, &state, options).await.unwrap();
    assert!(matches!(outcome, Outcome::Committed("server")));
    assert_eq!(unit_now(&home), before.replace(OLD, NEW));
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn leaves_the_unit_when_it_goes_back() {
    let home = Home::new();
    let state = home
        .select(OLD, ServiceUpdateRecord::Pending(home.pending()))
        .await;
    let (options, reloads, before) = unit(&home, OLD);
    let mut fake = Fake::changing(&home);
    fake.events = [Event::Ended(Some(1))].into();
    let outcome = fake.go_on_with(&home, &state, options).await.unwrap();
    assert!(matches!(outcome, Outcome::Returned));
    assert_eq!(unit_now(&home), before);
    assert_eq!(reloads.load(Ordering::SeqCst), 0);
}

/// The launcher was killed between the commit and the unit.
#[tokio::test]
async fn points_the_unit_later_when_it_was_killed_before() {
    let home = Home::new();
    let update = terminal_update(&home.pending(), "committed", None);
    let state = home.select(NEW, update).await;
    let (options, reloads, before) = unit(&home, OLD);
    finish(&home.base_dir, &state, options).await;
    assert_eq!(unit_now(&home), before.replace(OLD, NEW));
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
}
