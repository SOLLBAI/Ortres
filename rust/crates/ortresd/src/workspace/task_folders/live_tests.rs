#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;

use ortres_protocol::{CauseReason, Exit};
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;
use crate::owned_tables::testing::HEAD;
use crate::server_git_workflow::testkit::vcs_state;
use crate::workspace::task_folders::testkit::{World, answer_as_node, write};
#[cfg(unix)]
use crate::workspace::task_folders::testkit::{exists, record_project, record_thread};

/// A project that tracks a repository, in a database file as ortresd opens it.
struct Product {
    world: World,
    shop: String,
    library: String,
    vcs: Arc<VcsState>,
    tables: Arc<OwnedTables>,
    context: Arc<std::sync::Mutex<Option<Value>>>,
    database: PathBuf,
    _folder: tempfile::TempDir,
}

impl Product {
    /// `head` is the migration ortresd's build expects.
    async fn new(head: i64) -> Self {
        let world = World::new();
        let shop = world.repository("shop");
        let library = world.repository("library");
        world.set_project(&shop, &[&library]).await;
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("statev2.sqlite");
        let copy = database.to_str().unwrap().to_owned();
        (world.sql)
            .run(|connection| connection.execute("VACUUM INTO ?1", [copy]))
            .await
            .unwrap();
        (Connection::open(&database).unwrap())
            .execute_batch("PRAGMA journal_mode = WAL;")
            .unwrap();
        let tables = Arc::new(OwnedTables::default());
        tables.set_location(database.clone(), head);
        let vcs = vcs_state();
        let context = Arc::default();
        let answers: Arc<std::sync::Mutex<Option<Value>>> = Arc::clone(&context);
        // `None` fails; every lock is given.
        answer_as_node(&vcs, move |tag, _| match tag {
            TASK_FOLDER_CONTEXT => match answers.lock().unwrap().clone() {
                Some(context) => Exit::Success(context),
                None => Exit::Failure(vec![CauseReason::Die(json!("unreadable"))]),
            },
            _ => Exit::Success(Value::Null),
        });
        let product = Self {
            world,
            shop,
            library,
            vcs,
            tables,
            context,
            database,
            _folder: folder,
        };
        product.answer(false);
        product
    }

    fn answer(&self, fast_checkout: bool) {
        *self.context.lock().unwrap() = Some(json!({
            "settings": {
                "fastWorktreeCheckout": fast_checkout,
                "newWorktreesStartFromOrigin": false,
            },
            "worktreesDir": self.world.worktrees_dir,
            "home": "/nonexistent",
            "layoutCommandsOffBy": null,
            "fullAccessOff": null,
        }));
    }

    async fn open(&self) -> Result<LiveTaskFolders, Failure> {
        let mut live = LiveTaskFolders::open(&self.vcs, &self.tables, "git").await?;
        live.clones_checkouts = true;
        Ok(live)
    }

    fn input(&self) -> ProjectFolderWorktree {
        ProjectFolderWorktree {
            cwd: self.shop.clone(),
            ref_name: "main".to_owned(),
            new_ref_name: Some("topic".to_owned()),
            base_ref_name: None,
            path: None,
        }
    }

    fn addition(&self) -> AddRepository {
        AddRepository {
            thread_id: "thread:none".to_owned(),
            repository_path: self.library.clone(),
            start_from_origin: None,
        }
    }

    fn removal(&self, path: &str) -> RemoveWorktree {
        RemoveWorktree {
            cwd: self.shop.clone(),
            path: path.to_owned(),
            force: false,
        }
    }

    fn rows(&self) -> i64 {
        let count = "SELECT COUNT(*) FROM task_folders";
        (Connection::open(&self.database).unwrap())
            .query_row(count, [], |row| row.get(0))
            .unwrap()
    }

    fn untouched(&self) {
        assert_eq!(self.rows(), 0);
        assert_eq!(
            self.world.run(&self.shop, &["branch", "--list", "topic"]),
            ""
        );
        let made = std::fs::read_dir(&self.world.worktrees_dir).unwrap();
        assert_eq!(made.count(), 0);
    }
}

const PERMITTED: ProjectCommands = ProjectCommands::Permitted;
const LAYOUT: &str = r#"{ "worktreeLayout": { "create": "true" } }"#;

#[tokio::test]
async fn a_database_node_owns_hands_back_and_writes_nothing() {
    let product = Product::new(HEAD - 1).await;
    let opened = product.open().await.map(drop);
    assert_eq!(opened, Err(hand_back_because(HandBack::Db)));
    product.untouched();
}

#[tokio::test]
async fn no_context_from_node_hands_back_and_writes_nothing() {
    let product = Product::new(HEAD).await;
    *product.context.lock().unwrap() = None;
    let live = product.open().await.unwrap();
    let refused = hand_back_because(HandBack::NodeCall);
    let created = live.create(&product.input(), PERMITTED).await;
    assert_eq!(created, Err(refused.clone()));
    let removal = product.removal(&product.world.path("single"));
    let removed = live.remove(&removal, PERMITTED).await;
    assert_eq!(removed, Err(refused.clone()));
    assert_eq!(live.add(product.addition()).await, Err(refused));
    product.untouched();
}

#[tokio::test]
async fn a_project_with_a_layout_is_left_to_node() {
    let product = Product::new(HEAD).await;
    write(&product.world.path("shop/t3.json"), LAYOUT);
    let live = product.open().await.unwrap();
    let created = live.create(&product.input(), PERMITTED).await;
    assert_eq!(created, Err(hand_back_because(HandBack::Unsupported)));
    product.untouched();
}

#[tokio::test]
async fn fast_checkout_leaves_what_checks_out_to_node() {
    let product = Product::new(HEAD).await;
    product.answer(true);
    let live = product.open().await.unwrap();
    let refused = hand_back_because(HandBack::Unsupported);
    let created = live.create(&product.input(), PERMITTED).await;
    assert_eq!(created, Err(refused.clone()));
    assert_eq!(live.add(product.addition()).await, Err(refused));
    product.untouched();
}

#[cfg(unix)]
#[tokio::test]
async fn makes_a_task_folder_and_removes_it_with_fast_checkout_on() {
    let product = Product::new(HEAD).await;
    let live = product.open().await.unwrap();
    let made = live.create(&product.input(), PERMITTED).await;
    let made = made.unwrap().unwrap();
    let path = made["worktree"]["path"].as_str().unwrap().to_owned();
    assert_eq!(product.rows(), 1);
    assert!(exists(&path));

    product.answer(true);
    let removed = live.remove(&product.removal(&path), PERMITTED).await;
    assert_eq!(removed, Ok(true));
    assert_eq!(product.rows(), 0);
    assert!(!exists(&path));
}

#[cfg(unix)]
#[tokio::test]
async fn adds_to_a_task_folder_and_leaves_one_with_a_layout_to_node() {
    let product = Product::new(HEAD).await;
    let live = product.open().await.unwrap();
    let made = live.create(&product.input(), PERMITTED).await;
    let made = made.unwrap().unwrap();
    let path = made["worktree"]["path"].as_str().unwrap().to_owned();
    let late = product.world.repository("late");
    let sql = SqlClient::new(Connection::open(&product.database).unwrap());
    record_project(&sql, &product.shop, &[&product.library, &late]).await;
    record_thread(&sql, "one", Some((&path, "topic"))).await;
    let addition = || AddRepository {
        thread_id: "one".to_owned(),
        repository_path: late.clone(),
        start_from_origin: None,
    };

    let project_file = product.world.path("shop/t3.json");
    write(&project_file, LAYOUT);
    let refused = hand_back_because(HandBack::Unsupported);
    assert_eq!(live.add(addition()).await, Err(refused.clone()));
    let removed = live.remove(&product.removal(&path), PERMITTED).await;
    assert_eq!(removed, Err(refused));
    assert!(exists(&path));
    assert_eq!(product.world.worktree_count(&late), 1);

    std::fs::remove_file(&project_file).unwrap();
    let added = live.add(addition()).await.unwrap();
    assert_eq!(added["repositories"].as_array().unwrap().len(), 2);
    assert_eq!(product.world.worktree_count(&late), 2);
    let removed = live.remove(&product.removal(&path), PERMITTED).await;
    assert_eq!(removed, Ok(true));
    assert_eq!(product.world.worktree_count(&late), 1);
    assert_eq!(product.rows(), 0);
}
